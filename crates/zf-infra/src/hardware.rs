//! Cross-platform hardware probe and abstraction.
//!
//! [`probe_local_hardware`] snapshots the machine ZenForge runs on into a
//! [`HardwareProfile`]:
//!
//! * **macOS** — CPU brand and total RAM come from `sysctl`; Apple Silicon
//!   (arm64, or a brand containing `Apple`) reports one `Metal` accelerator
//!   with *unified* memory, budgeting 70% of total RAM for model weights.
//! * **Linux / Windows** — an optional `nvidia-smi` query detects NVIDIA
//!   GPUs (`Cuda`, budgeting 85% of their VRAM); `/proc/meminfo` supplies
//!   total RAM on Linux. Without a GPU the profile falls back to `Cpu`.
//!
//! Probing never fails: every external command is best-effort with a timeout
//! and the profile degrades gracefully to conservative defaults. The pure
//! decision logic ([`profile_from_facts`]) and parsers ([`parse_nvidia_smi_csv`],
//! [`parse_mem_total_mb`]) are separated so they can be unit-tested on every
//! host.

use std::process::Command;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Upper bound on how long a hardware probe command may take before the
/// probe falls back to defaults, so startup is never blocked by a hung driver.
const PROBE_TIMEOUT: Duration = Duration::from_millis(1500);

/// Fraction of unified memory budgeted for models on Apple Silicon Metal.
const UNIFIED_MEMORY_BUDGET_PERCENT: u64 = 70;
/// Fraction of VRAM budgeted for models on an NVIDIA CUDA device.
const CUDA_VRAM_BUDGET_PERCENT: u64 = 85;

/// The compute backend a model or worker executes on.
///
/// `Metal` is Apple Silicon unified memory, `Cuda` is an NVIDIA GPU,
/// `Cpu` is pure host compute, `CloudApi` is a remote hosted model API and
/// `RemoteNode` is a user-managed remote inference server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputeBackend {
    Metal,
    Cuda,
    Cpu,
    CloudApi,
    RemoteNode,
}

impl ComputeBackend {
    /// Reports whether the backend runs on local machine hardware.
    pub fn is_local(self) -> bool {
        matches!(self, Self::Metal | Self::Cuda | Self::Cpu)
    }

    /// Stable snake_case label used in wire payloads and logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Metal => "metal",
            Self::Cuda => "cuda",
            Self::Cpu => "cpu",
            Self::CloudApi => "cloud_api",
            Self::RemoteNode => "remote_node",
        }
    }
}

/// One local accelerator discovered by the hardware probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceleratorInfo {
    /// Which compute backend drives this accelerator.
    pub backend: ComputeBackend,
    /// Human-readable device name (CPU brand for Apple Silicon, GPU name for
    /// NVIDIA, or the host CPU brand for the CPU fallback).
    pub name: String,
    /// Total addressable memory in MiB (unified RAM on Apple Silicon, VRAM on
    /// NVIDIA, or the host RAM for the CPU fallback).
    pub vram_total_mb: u64,
    /// Memory budgeted for model weights in MiB.
    pub vram_budget_mb: u64,
    /// True when this accelerator shares system RAM with the CPU (Apple
    /// Silicon unified memory).
    pub unified_memory: bool,
}

/// Snapshot of the local machine's compute resources.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareProfile {
    /// `std::env::consts::OS` value at probe time (e.g. `"macos"`, `"linux"`).
    pub os: String,
    /// `std::env::consts::ARCH` value at probe time (e.g. `"aarch64"`).
    pub arch: String,
    /// CPU brand string, or a conservative `"unknown"` placeholder.
    pub cpu_brand: String,
    /// Number of logical CPU cores available to the process.
    pub cpu_cores: usize,
    /// Total system RAM in MiB.
    pub ram_total_mb: u64,
    /// Accelerators discovered on this host; always non-empty.
    pub accelerators: Vec<AcceleratorInfo>,
    /// The backend preferred for local inference on this host.
    pub primary_local_backend: ComputeBackend,
    /// When the probe ran.
    pub probed_at: DateTime<Utc>,
}

impl HardwareProfile {
    /// Total budgeted model memory in MiB across all accelerators.
    pub fn total_vram_budget_mb(&self) -> u64 {
        self.accelerators.iter().map(|a| a.vram_budget_mb).sum()
    }

    /// Returns the accelerator matching `backend`, if any.
    pub fn accelerator(&self, backend: ComputeBackend) -> Option<&AcceleratorInfo> {
        self.accelerators.iter().find(|a| a.backend == backend)
    }
}

/// A GPU row parsed from `nvidia-smi` output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NvidiaGpu {
    /// Adapter name as reported by the driver.
    pub name: String,
    /// Total VRAM in MiB.
    pub memory_mb: u64,
}

/// Raw facts gathered from the host before backend selection.
struct ProbeFacts {
    os: String,
    arch: String,
    cpu_brand: String,
    cpu_cores: usize,
    ram_total_mb: u64,
    gpus: Vec<NvidiaGpu>,
}

/// Probes the local machine and returns its [`HardwareProfile`].
///
/// Never panics and never propagates command failures: missing tools or
/// unreadable files fall back to conservative defaults.
pub fn probe_local_hardware() -> HardwareProfile {
    let os = std::env::consts::OS.to_string();
    let arch = std::env::consts::ARCH.to_string();
    let cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);

    #[cfg(target_os = "macos")]
    {
        let cpu_brand =
            sysctl_string("machdep.cpu.brand_string").unwrap_or_else(|| fallback_cpu_brand(&arch));
        let ram_total_mb = sysctl_u64("hw.memsize").map(bytes_to_mb).unwrap_or(0);
        profile_from_facts(ProbeFacts {
            os,
            arch,
            cpu_brand,
            cpu_cores,
            ram_total_mb,
            gpus: Vec::new(),
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let ram_total_mb = read_total_ram_mb().unwrap_or(0);
        let cpu_brand = detect_cpu_brand().unwrap_or_else(|| fallback_cpu_brand(&arch));
        let gpus = run_with_timeout(
            "nvidia-smi",
            &[
                "--query-gpu=name,memory.total",
                "--format=csv,noheader,nounits",
            ],
        )
        .as_deref()
        .map(parse_nvidia_smi_csv)
        .unwrap_or_default();
        profile_from_facts(ProbeFacts {
            os,
            arch,
            cpu_brand,
            cpu_cores,
            ram_total_mb,
            gpus,
        })
    }
}

/// Selects the primary local backend and builds the profile from raw facts.
///
/// On macOS, Apple Silicon (arm64 or an `Apple` CPU brand) selects `Metal`
/// with unified memory budgeted at 70% of RAM. On other platforms an NVIDIA
/// GPU selects `Cuda` with VRAM budgeted at 85%; otherwise every branch falls
/// back to `Cpu`.
fn profile_from_facts(facts: ProbeFacts) -> HardwareProfile {
    let is_macos = facts.os == "macos";
    let is_apple_silicon =
        is_macos && (facts.arch == "aarch64" || facts.cpu_brand.contains("Apple"));

    let (accelerators, primary_local_backend) = if is_apple_silicon {
        (
            vec![AcceleratorInfo {
                backend: ComputeBackend::Metal,
                name: facts.cpu_brand.clone(),
                vram_total_mb: facts.ram_total_mb,
                vram_budget_mb: (facts.ram_total_mb * UNIFIED_MEMORY_BUDGET_PERCENT) / 100,
                unified_memory: true,
            }],
            ComputeBackend::Metal,
        )
    } else if !is_macos && !facts.gpus.is_empty() {
        let accelerators = facts
            .gpus
            .iter()
            .map(|gpu| AcceleratorInfo {
                backend: ComputeBackend::Cuda,
                name: gpu.name.clone(),
                vram_total_mb: gpu.memory_mb,
                vram_budget_mb: (gpu.memory_mb * CUDA_VRAM_BUDGET_PERCENT) / 100,
                unified_memory: false,
            })
            .collect();
        (accelerators, ComputeBackend::Cuda)
    } else {
        (
            vec![AcceleratorInfo {
                backend: ComputeBackend::Cpu,
                name: facts.cpu_brand.clone(),
                vram_total_mb: facts.ram_total_mb,
                vram_budget_mb: 0,
                unified_memory: false,
            }],
            ComputeBackend::Cpu,
        )
    };

    HardwareProfile {
        os: facts.os,
        arch: facts.arch,
        cpu_brand: facts.cpu_brand,
        cpu_cores: facts.cpu_cores,
        ram_total_mb: facts.ram_total_mb,
        accelerators,
        primary_local_backend,
        probed_at: Utc::now(),
    }
}

/// Parses `nvidia-smi --query-gpu=name,memory.total --format=csv,noheader,nounits`
/// output into GPU rows.
///
/// Malformed lines (missing the comma, non-numeric memory, blank lines) are
/// skipped rather than failing the whole probe.
pub fn parse_nvidia_smi_csv(output: &str) -> Vec<NvidiaGpu> {
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.split(',');
            let name = parts.next()?.trim();
            let memory = parts.next()?.trim().parse::<u64>().ok()?;
            if name.is_empty() {
                return None;
            }
            Some(NvidiaGpu {
                name: name.to_string(),
                memory_mb: memory,
            })
        })
        .collect()
}

/// Parses the first `MemTotal:<N> kB` line from Linux `/proc/meminfo` and
/// returns MiB.
pub fn parse_mem_total_mb(meminfo: &str) -> Option<u64> {
    let line = meminfo.lines().find(|line| line.starts_with("MemTotal:"))?;
    let rest = line.trim_start_matches("MemTotal:").trim();
    let numeric = rest.split_whitespace().next()?;
    let kib = numeric.parse::<u64>().ok()?;
    Some(kib / 1024)
}

/// Converts a byte count to whole MiB.
#[allow(dead_code)]
fn bytes_to_mb(bytes: u64) -> u64 {
    bytes / (1024 * 1024)
}

fn fallback_cpu_brand(arch: &str) -> String {
    if arch.is_empty() {
        "unknown".to_string()
    } else {
        format!("unknown ({arch})")
    }
}

/// Reads Linux `/proc/meminfo` for total RAM in MiB.
#[cfg(target_os = "linux")]
fn read_total_ram_mb() -> Option<u64> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    parse_mem_total_mb(&meminfo)
}

#[cfg(not(target_os = "linux"))]
#[allow(dead_code)]
fn read_total_ram_mb() -> Option<u64> {
    None
}

/// Detects a CPU brand from `/proc/cpuinfo` on Linux.
#[cfg(target_os = "linux")]
fn detect_cpu_brand() -> Option<String> {
    let cpuinfo = std::fs::read_to_string("/proc/cpuinfo").ok()?;
    cpuinfo.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        if key.trim() == "model name" {
            let value = value.trim();
            (!value.is_empty()).then(|| value.to_string())
        } else {
            None
        }
    })
}

#[cfg(not(target_os = "linux"))]
#[allow(dead_code)]
fn detect_cpu_brand() -> Option<String> {
    None
}

#[cfg(not(target_os = "macos"))]
fn run_with_timeout(program: &str, args: &[&str]) -> Option<String> {
    run_command_captured(program, args, PROBE_TIMEOUT)
}

fn run_command_captured(program: &str, args: &[&str], timeout: Duration) -> Option<String> {
    use std::io::Read;
    use std::process::Stdio;
    use std::thread;

    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;

    // Drain stdout on a helper thread so a verbose command can never fill the
    // pipe buffer and deadlock while the parent waits on the deadline.
    let reader = thread::spawn(move || {
        let mut buffer = String::new();
        let _ = stdout.read_to_string(&mut buffer);
        buffer
    });

    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_status)) => break,
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    reader.join().ok().filter(|text| !text.trim().is_empty())
}

#[cfg(target_os = "macos")]
fn sysctl_string(key: &str) -> Option<String> {
    let output = run_command_captured("sysctl", &["-n", key], PROBE_TIMEOUT)?;
    let value = output.trim();
    (!value.is_empty()).then(|| value.to_string())
}

#[cfg(target_os = "macos")]
fn sysctl_u64(key: &str) -> Option<u64> {
    let output = run_command_captured("sysctl", &["-n", key], PROBE_TIMEOUT)?;
    output.trim().parse::<u64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(os: &str, arch: &str, cpu_brand: &str, ram_mb: u64) -> ProbeFacts {
        ProbeFacts {
            os: os.to_string(),
            arch: arch.to_string(),
            cpu_brand: cpu_brand.to_string(),
            cpu_cores: 10,
            ram_total_mb: ram_mb,
            gpus: Vec::new(),
        }
    }

    #[test]
    fn compute_backend_serializes_snake_case() {
        for (backend, expected) in [
            (ComputeBackend::Metal, "\"metal\""),
            (ComputeBackend::Cuda, "\"cuda\""),
            (ComputeBackend::Cpu, "\"cpu\""),
            (ComputeBackend::CloudApi, "\"cloud_api\""),
            (ComputeBackend::RemoteNode, "\"remote_node\""),
        ] {
            assert_eq!(serde_json::to_string(&backend).unwrap(), expected);
            assert_eq!(backend.as_str(), expected.trim_matches('"'));
        }
        assert!(ComputeBackend::Metal.is_local());
        assert!(!ComputeBackend::CloudApi.is_local());
    }

    #[test]
    fn apple_silicon_gets_metal_with_unified_memory_budget() {
        let profile = profile_from_facts(facts("macos", "aarch64", "Apple M3 Pro", 36_864));
        assert_eq!(profile.primary_local_backend, ComputeBackend::Metal);
        let accel = profile.accelerator(ComputeBackend::Metal).unwrap();
        assert!(accel.unified_memory);
        assert_eq!(accel.vram_total_mb, 36_864);
        assert_eq!(accel.vram_budget_mb, (36_864 * 70) / 100);
        assert_eq!(profile.total_vram_budget_mb(), accel.vram_budget_mb);
    }

    #[test]
    fn intel_mac_falls_back_to_cpu() {
        let profile = profile_from_facts(facts("macos", "x86_64", "Intel Core i9", 16_384));
        assert_eq!(profile.primary_local_backend, ComputeBackend::Cpu);
        assert!(
            !profile
                .accelerator(ComputeBackend::Cpu)
                .unwrap()
                .unified_memory
        );
    }

    #[test]
    fn linux_with_nvidia_gpu_selects_cuda_with_vram_budget() {
        let mut f = facts("linux", "x86_64", "AMD EPYC", 128_000);
        f.gpus = vec![NvidiaGpu {
            name: "NVIDIA RTX 4090".to_string(),
            memory_mb: 24_000,
        }];
        let profile = profile_from_facts(f);
        assert_eq!(profile.primary_local_backend, ComputeBackend::Cuda);
        let accel = profile.accelerator(ComputeBackend::Cuda).unwrap();
        assert!(!accel.unified_memory);
        assert_eq!(accel.vram_budget_mb, (24_000 * 85) / 100);
    }

    #[test]
    fn linux_without_gpu_falls_back_to_cpu() {
        let profile = profile_from_facts(facts("linux", "x86_64", "AMD EPYC", 128_000));
        assert_eq!(profile.primary_local_backend, ComputeBackend::Cpu);
        assert_eq!(profile.accelerators.len(), 1);
    }

    #[test]
    fn parse_nvidia_smi_csv_reads_gpu_rows() {
        let csv = "NVIDIA GeForce RTX 4090, 24564\nNVIDIA L4, 23034\n";
        let gpus = parse_nvidia_smi_csv(csv);
        assert_eq!(gpus.len(), 2);
        assert_eq!(gpus[0].name, "NVIDIA GeForce RTX 4090");
        assert_eq!(gpus[0].memory_mb, 24564);
        assert_eq!(gpus[1].name, "NVIDIA L4");
        assert_eq!(gpus[1].memory_mb, 23034);
    }

    #[test]
    fn parse_nvidia_smi_csv_skips_malformed_lines() {
        let csv = "\nnot a row\nGPU, notanumber\n , 4096\nGPU Zero, 0\n";
        let gpus = parse_nvidia_smi_csv(csv);
        assert_eq!(gpus.len(), 1);
        assert_eq!(gpus[0].name, "GPU Zero");
        assert_eq!(gpus[0].memory_mb, 0);
    }

    #[test]
    fn parse_mem_total_mb_reads_linux_meminfo() {
        let meminfo = "MemTotal:       65536000 kB\nMemFree:        1000000 kB\n";
        assert_eq!(parse_mem_total_mb(meminfo), Some(64000));
    }

    #[test]
    fn parse_mem_total_mb_handles_missing_or_bad_values() {
        assert_eq!(parse_mem_total_mb("MemFree: 100 kB\n"), None);
        assert_eq!(parse_mem_total_mb("MemTotal: abc kB\n"), None);
        assert_eq!(parse_mem_total_mb(""), None);
    }

    #[test]
    fn probe_returns_a_well_formed_profile() {
        let profile = probe_local_hardware();
        assert!(!profile.os.is_empty());
        assert!(!profile.arch.is_empty());
        assert!(profile.cpu_cores >= 1);
        assert!(profile.probed_at <= Utc::now());
        assert!(!profile.accelerators.is_empty());
        assert!(
            profile
                .accelerators
                .iter()
                .any(|a| a.backend == profile.primary_local_backend)
        );
        assert!(profile.total_vram_budget_mb() >= profile.accelerators[0].vram_budget_mb);
    }
}
