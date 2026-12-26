//! Cross-platform one-time setup & on-demand model downloader for ZenPilot
//! (Dexter-1 local VLA + Whisper local ASR).
//!
//! Keeps installers lightweight (~12 MB Windows / ~25 MB macOS) by never
//! bundling multi-GB weights. On first visit to ZenPilot, the frontend queries
//! `GET /infra/zenpilot/setup`; when models are not yet installed and the user
//! has not dismissed the banner, a one-time setup card is displayed with
//! hardware-matched recommendations:
//! - macOS Apple Silicon (`Metal`) → MLX (`mlx-vlm` + `mlx-whisper`)
//! - Windows / Linux NVIDIA GPU (`Cuda`) → PyTorch CUDA + `faster-whisper`
//! - CPU-only hosts → recommends Cloud Vision Mode (optional Whisper download)
//!
//! Installed environments and completion markers live under the unified user
//! directory (`~/.zenforge-rs/workers/` on macOS/Linux,
//! `%USERPROFILE%\.zenforge-rs\workers\` on Windows) so app upgrades never
//! require re-downloading models.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use zf_infra::ComputeBackend;

use crate::AppState;

const INSTALLED_MARKER: &str = ".installed-v1";
const DISMISSED_MARKER: &str = ".zenpilot-setup-dismissed";
const MAX_INSTALL_LOGS: usize = 80;

const VLA_MODEL_REF: &str = "SteelmanLabs/Dexter-1-0.8B";
const ASR_MODEL_MLX: &str = "mlx-community/whisper-large-v3-turbo";
const ASR_MODEL_FASTER_WHISPER: &str = "Systran/faster-whisper-large-v3-turbo";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallJobState {
    Idle,
    Running,
    Completed,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallJobSnapshot {
    pub state: InstallJobState,
    pub target: Option<String>,
    pub stage: String,
    pub progress_pct: u8,
    pub logs: Vec<String>,
    pub error: Option<String>,
}

impl Default for InstallJobSnapshot {
    fn default() -> Self {
        Self {
            state: InstallJobState::Idle,
            target: None,
            stage: "idle".to_string(),
            progress_pct: 0,
            logs: Vec::new(),
            error: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZenPilotSetupStatus {
    pub should_show_banner: bool,
    pub dismissed: bool,
    pub vla_installed: bool,
    pub asr_installed: bool,
    pub all_installed: bool,
    pub os: String,
    pub backend: String,
    pub recommended_profile: String,
    pub recommendation_reason: String,
    pub estimated_download_gb: f32,
    pub vla_model_ref: String,
    pub asr_model_ref: String,
    pub install_dir: String,
    pub job: InstallJobSnapshot,
}

#[derive(Debug, Deserialize)]
pub struct InstallRequest {
    /// `"all"`, `"vla"`, or `"asr"`. Defaults to `"all"`.
    #[serde(default = "default_install_target")]
    pub target: String,
}

fn default_install_target() -> String {
    "all".to_string()
}

struct SharedInstallJob {
    state: InstallJobState,
    target: Option<String>,
    stage: String,
    progress_pct: u8,
    logs: VecDeque<String>,
    error: Option<String>,
}

impl Default for SharedInstallJob {
    fn default() -> Self {
        Self {
            state: InstallJobState::Idle,
            target: None,
            stage: "idle".to_string(),
            progress_pct: 0,
            logs: VecDeque::new(),
            error: None,
        }
    }
}

impl SharedInstallJob {
    fn snapshot(&self) -> InstallJobSnapshot {
        InstallJobSnapshot {
            state: self.state,
            target: self.target.clone(),
            stage: self.stage.clone(),
            progress_pct: self.progress_pct,
            logs: self.logs.iter().cloned().collect(),
            error: self.error.clone(),
        }
    }

    fn push_log(&mut self, line: impl Into<String>) {
        if self.logs.len() >= MAX_INSTALL_LOGS {
            self.logs.pop_front();
        }
        self.logs.push_back(line.into());
    }
}

fn global_install_job() -> &'static Arc<Mutex<SharedInstallJob>> {
    static JOB: OnceLock<Arc<Mutex<SharedInstallJob>>> = OnceLock::new();
    JOB.get_or_init(|| Arc::new(Mutex::new(SharedInstallJob::default())))
}

/// Root directory where ZenPilot local worker venvs and markers persist across
/// app upgrades: `~/.zenforge-rs/workers` (or `%USERPROFILE%\.zenforge-rs\workers`).
pub fn workers_install_root() -> PathBuf {
    zf_core::user_home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".zenforge-rs")
        .join("workers")
}

/// Legacy worker root (`~/.zenforge/workers`) checked for backwards compatibility
/// with existing macOS installs.
fn legacy_workers_root() -> Option<PathBuf> {
    zf_core::user_home_dir().map(|home| home.join(".zenforge").join("workers"))
}

pub fn is_worker_installed_in(root: &Path, kind: &str) -> bool {
    let dir = root.join(kind);
    dir.join(INSTALLED_MARKER).is_file() || dir.join(".venv").is_dir()
}

/// Returns `true` when HuggingFace's local hub cache already contains a
/// downloaded snapshot for `repo_id` (e.g. `"SteelmanLabs/Dexter-1-0.8B"`).
fn hf_cache_has_model(repo_id: &str) -> bool {
    let dir_name = format!("models--{}", repo_id.replace('/', "--"));
    let Some(home) = zf_core::user_home_dir() else {
        return false;
    };
    let hub_dir = std::env::var_os("HF_HOME")
        .map(PathBuf::from)
        .map(|p| p.join("hub"))
        .unwrap_or_else(|| home.join(".cache").join("huggingface").join("hub"));
    let snapshots = hub_dir.join(dir_name).join("snapshots");
    std::fs::read_dir(&snapshots)
        .ok()
        .and_then(|mut it| it.next())
        .is_some()
}

fn is_vla_installed(root: &Path, state: &AppState) -> bool {
    if is_worker_installed_in(root, "vla") || is_worker_installed_in(root, "dexter") {
        return true;
    }
    if let Some(legacy) = legacy_workers_root()
        && (is_worker_installed_in(&legacy, "vla")
            || is_worker_installed_in(&legacy, "dexter")
            || legacy.join("dexter").is_dir())
    {
        return true;
    }
    if hf_cache_has_model(VLA_MODEL_REF) {
        return true;
    }
    // Also treat as installed if the managed local-vla worker is already Ready.
    state
        .infra
        .as_ref()
        .and_then(|infra| infra.workers().get("local-vla"))
        .is_some_and(|w| w.state == zf_infra::WorkerState::Ready)
}

fn is_asr_installed(root: &Path, state: &AppState) -> bool {
    if is_worker_installed_in(root, "asr") {
        return true;
    }
    if let Some(legacy) = legacy_workers_root()
        && is_worker_installed_in(&legacy, "asr")
    {
        return true;
    }
    if hf_cache_has_model(ASR_MODEL_MLX) || hf_cache_has_model(ASR_MODEL_FASTER_WHISPER) {
        return true;
    }
    state
        .infra
        .as_ref()
        .and_then(|infra| infra.workers().get("local-asr"))
        .is_some_and(|w| w.state == zf_infra::WorkerState::Ready)
}

fn recommendation_for(backend: ComputeBackend) -> (&'static str, String, f32, &'static str) {
    match backend {
        ComputeBackend::Metal => (
            "local_mlx",
            "Apple Silicon (Metal) detected — MLX runs Dexter-1 desktop control and Whisper voice locally at high speed.".to_string(),
            2.8,
            ASR_MODEL_MLX,
        ),
        ComputeBackend::Cuda => (
            "local_cuda",
            "NVIDIA CUDA GPU detected — PyTorch CUDA + faster-whisper run Dexter-1 desktop control and Whisper voice locally on your GPU.".to_string(),
            3.5,
            ASR_MODEL_FASTER_WHISPER,
        ),
        _ => (
            "cloud_recommended",
            "No dedicated GPU detected — Cloud Vision Mode is recommended for desktop control (no download needed). You can still download lightweight local Whisper voice if desired.".to_string(),
            1.5,
            ASR_MODEL_FASTER_WHISPER,
        ),
    }
}

pub fn build_setup_status(root: &Path, state: &AppState) -> ZenPilotSetupStatus {
    let (os, backend) = match state.infra.as_ref() {
        Some(infra) => {
            let hw = infra.hardware();
            (hw.os.clone(), hw.primary_local_backend)
        }
        None => (std::env::consts::OS.to_string(), ComputeBackend::Cpu),
    };

    let vla_installed = is_vla_installed(root, state);
    let asr_installed = is_asr_installed(root, state);
    let all_installed = vla_installed && asr_installed;
    let dismissed = root.join(DISMISSED_MARKER).is_file();

    let (recommended_profile, recommendation_reason, estimated_download_gb, asr_model_ref) =
        recommendation_for(backend);

    // One-time banner: disappears forever once installed (or explicitly dismissed).
    // On CPU-only hosts where Cloud Vision is recommended, hide once ASR is installed
    // or dismissed; on GPU hosts (Metal/CUDA), hide once VLA (or both) is installed.
    let primary_ready = match backend {
        ComputeBackend::Metal | ComputeBackend::Cuda => vla_installed,
        _ => asr_installed || vla_installed,
    };
    let should_show_banner = !primary_ready && !dismissed;

    let job = global_install_job()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .snapshot();

    ZenPilotSetupStatus {
        should_show_banner,
        dismissed,
        vla_installed,
        asr_installed,
        all_installed,
        os,
        backend: backend.as_str().to_string(),
        recommended_profile: recommended_profile.to_string(),
        recommendation_reason,
        estimated_download_gb,
        vla_model_ref: VLA_MODEL_REF.to_string(),
        asr_model_ref: asr_model_ref.to_string(),
        install_dir: root.display().to_string(),
        job,
    }
}

/// `GET /infra/zenpilot/setup` — reports installation state, hardware-matched
/// recommendation, and any active download job progress.
pub(crate) async fn status(State(state): State<AppState>) -> Response {
    let root = workers_install_root();
    Json(build_setup_status(&root, &state)).into_response()
}

/// `POST /infra/zenpilot/dismiss` — hides the one-time setup banner permanently
/// for users who prefer pure Cloud mode.
pub(crate) async fn dismiss() -> Response {
    let root = workers_install_root();
    if let Err(error) = std::fs::create_dir_all(&root)
        .and_then(|()| std::fs::write(root.join(DISMISSED_MARKER), "dismissed\n"))
    {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("failed to persist dismissal: {error}") })),
        )
            .into_response();
    }
    Json(json!({ "dismissed": true })).into_response()
}

/// `POST /infra/zenpilot/install` — kicks off the one-time cross-platform
/// environment & model download in the background.
pub(crate) async fn install(
    State(state): State<AppState>,
    Json(body): Json<InstallRequest>,
) -> Response {
    let target = body.target.trim().to_ascii_lowercase();
    if !matches!(target.as_str(), "all" | "vla" | "asr") {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "target must be one of `all`, `vla`, or `asr`" })),
        )
            .into_response();
    }

    let backend = state
        .infra
        .as_ref()
        .map(|infra| infra.hardware().primary_local_backend)
        .unwrap_or(ComputeBackend::Cpu);

    let job_arc = Arc::clone(global_install_job());
    {
        let mut job = job_arc.lock().unwrap_or_else(PoisonError::into_inner);
        if job.state == InstallJobState::Running {
            return (StatusCode::CONFLICT, Json(job.snapshot())).into_response();
        }
        job.state = InstallJobState::Running;
        job.target = Some(target.clone());
        job.stage = "Preparing isolated Python runtime...".to_string();
        job.progress_pct = 5;
        job.logs.clear();
        job.error = None;
        job.push_log(format!(
            "Starting one-time ZenPilot setup (target={target}, backend={})",
            backend.as_str()
        ));
    }

    let root = workers_install_root();
    let job_for_task = Arc::clone(&job_arc);
    tokio::spawn(async move {
        if let Err(err) = run_install_pipeline(&root, &target, backend, &job_for_task).await {
            let mut job = job_for_task.lock().unwrap_or_else(PoisonError::into_inner);
            job.state = InstallJobState::Failed;
            job.stage = "Setup failed".to_string();
            job.push_log(format!("ERROR: {err}"));
            job.error = Some(err);
        } else {
            let mut job = job_for_task.lock().unwrap_or_else(PoisonError::into_inner);
            job.state = InstallJobState::Completed;
            job.stage = "Ready — models installed".to_string();
            job.progress_pct = 100;
            job.push_log("ZenPilot local models are installed and ready.");
        }
    });

    let snap = job_arc
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .snapshot();
    (StatusCode::ACCEPTED, Json(snap)).into_response()
}

fn update_job(job: &Arc<Mutex<SharedInstallJob>>, stage: &str, pct: u8, log: Option<String>) {
    let mut guard = job.lock().unwrap_or_else(PoisonError::into_inner);
    guard.stage = stage.to_string();
    guard.progress_pct = pct;
    if let Some(line) = log {
        guard.push_log(line);
    }
}

async fn run_cmd_logged(
    program: &str,
    args: &[&str],
    job: &Arc<Mutex<SharedInstallJob>>,
) -> Result<(), String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to launch `{program}`: {e}"))?;

    if let Some(stderr) = child.stderr.take() {
        let job_err = Arc::clone(job);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if !line.trim().is_empty() {
                    job_err
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push_log(line);
                }
            }
        });
    }
    if let Some(stdout) = child.stdout.take() {
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if !line.trim().is_empty() {
                job.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push_log(line);
            }
        }
    }

    let status = child
        .wait()
        .await
        .map_err(|e| format!("failed waiting for `{program}`: {e}"))?;
    if !status.success() {
        return Err(format!("`{program}` exited with status {status}"));
    }
    Ok(())
}

fn find_uv_binary() -> Option<String> {
    if std::process::Command::new("uv")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
    {
        return Some("uv".to_string());
    }
    if let Some(home) = zf_core::user_home_dir() {
        let candidates = if cfg!(windows) {
            vec![
                home.join(".local").join("bin").join("uv.exe"),
                home.join(".cargo").join("bin").join("uv.exe"),
            ]
        } else {
            vec![
                home.join(".local").join("bin").join("uv"),
                home.join(".cargo").join("bin").join("uv"),
            ]
        };
        for path in candidates {
            if path.is_file() {
                return Some(path.display().to_string());
            }
        }
    }
    None
}

async fn ensure_uv(job: &Arc<Mutex<SharedInstallJob>>) -> Result<String, String> {
    if let Some(uv) = find_uv_binary() {
        return Ok(uv);
    }
    update_job(
        job,
        "Installing portable Python manager (uv)...",
        12,
        Some("`uv` not found — bootstrapping standalone uv installer...".to_string()),
    );
    if cfg!(windows) {
        run_cmd_logged(
            "powershell",
            &[
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                "irm https://astral.sh/uv/install.ps1 | iex",
            ],
            job,
        )
        .await?;
    } else {
        run_cmd_logged(
            "sh",
            &["-c", "curl -LsSf https://astral.sh/uv/install.sh | sh"],
            job,
        )
        .await?;
    }
    find_uv_binary().ok_or_else(|| {
        "installed `uv` but could not locate the binary; restart ZenForge and retry".to_string()
    })
}

fn venv_python_path(venv_dir: &Path) -> PathBuf {
    if cfg!(windows) {
        venv_dir.join("Scripts").join("python.exe")
    } else {
        venv_dir.join("bin").join("python")
    }
}

async fn install_one_worker(
    uv: &str,
    root: &Path,
    kind: &str,
    packages: &[&str],
    extra_index_url: Option<&str>,
    model_repo: &str,
    base_pct: u8,
    job: &Arc<Mutex<SharedInstallJob>>,
) -> Result<(), String> {
    let worker_dir = root.join(kind);
    let venv_dir = worker_dir.join(".venv");
    std::fs::create_dir_all(&worker_dir)
        .map_err(|e| format!("failed to create {}: {e}", worker_dir.display()))?;

    let venv_str = venv_dir.display().to_string();
    update_job(
        job,
        &format!("Creating isolated {kind} Python environment..."),
        base_pct,
        Some(format!("Creating venv at {venv_str}")),
    );
    run_cmd_logged(uv, &["venv", "--python", "3.11", &venv_str], job).await?;

    let py = venv_python_path(&venv_dir);
    let py_str = py.display().to_string();

    update_job(
        job,
        &format!("Installing {kind} inference runtime packages..."),
        base_pct + 12,
        Some(format!("Installing packages: {}", packages.join(", "))),
    );
    let mut pip_args: Vec<&str> = vec!["pip", "install", "--python", &py_str];
    if let Some(index) = extra_index_url {
        pip_args.push("--extra-index-url");
        pip_args.push(index);
    }
    pip_args.extend_from_slice(packages);
    run_cmd_logged(uv, &pip_args, job).await?;

    update_job(
        job,
        &format!("Downloading {model_repo} weights (one-time)..."),
        base_pct + 28,
        Some(format!("Downloading HuggingFace snapshot: {model_repo}")),
    );
    let py_script = format!(
        "from huggingface_hub import snapshot_download; p = snapshot_download('{model_repo}'); print('Downloaded to', p)"
    );
    run_cmd_logged(&py_str, &["-c", &py_script], job).await?;

    std::fs::write(
        worker_dir.join(INSTALLED_MARKER),
        format!("model={model_repo}\n"),
    )
    .map_err(|e| format!("failed to write install marker: {e}"))?;

    // Clear any prior dismissal so status reflects installed cleanly.
    let _ = std::fs::remove_file(root.join(DISMISSED_MARKER));
    Ok(())
}

async fn run_install_pipeline(
    root: &Path,
    target: &str,
    backend: ComputeBackend,
    job: &Arc<Mutex<SharedInstallJob>>,
) -> Result<(), String> {
    std::fs::create_dir_all(root)
        .map_err(|e| format!("failed to create {}: {e}", root.display()))?;
    let uv = ensure_uv(job).await?;

    let do_vla = target == "all" || target == "vla";
    let do_asr = target == "all" || target == "asr";

    if do_vla {
        match backend {
            ComputeBackend::Metal => {
                install_one_worker(
                    &uv,
                    root,
                    "vla",
                    &["fastapi", "uvicorn", "pillow", "huggingface_hub", "mlx-vlm"],
                    None,
                    VLA_MODEL_REF,
                    20,
                    job,
                )
                .await?;
            }
            ComputeBackend::Cuda => {
                install_one_worker(
                    &uv,
                    root,
                    "vla",
                    &[
                        "fastapi",
                        "uvicorn",
                        "pillow",
                        "huggingface_hub",
                        "transformers",
                        "accelerate",
                        "torch",
                        "torchvision",
                    ],
                    Some("https://download.pytorch.org/whl/cu124"),
                    VLA_MODEL_REF,
                    20,
                    job,
                )
                .await?;
            }
            _ => {
                install_one_worker(
                    &uv,
                    root,
                    "vla",
                    &[
                        "fastapi",
                        "uvicorn",
                        "pillow",
                        "huggingface_hub",
                        "transformers",
                        "torch",
                    ],
                    None,
                    VLA_MODEL_REF,
                    20,
                    job,
                )
                .await?;
            }
        }
    }

    if do_asr {
        match backend {
            ComputeBackend::Metal => {
                install_one_worker(
                    &uv,
                    root,
                    "asr",
                    &[
                        "fastapi",
                        "uvicorn",
                        "python-multipart",
                        "huggingface_hub",
                        "mlx-whisper",
                    ],
                    None,
                    ASR_MODEL_MLX,
                    60,
                    job,
                )
                .await?;
            }
            _ => {
                install_one_worker(
                    &uv,
                    root,
                    "asr",
                    &[
                        "fastapi",
                        "uvicorn",
                        "python-multipart",
                        "huggingface_hub",
                        "faster-whisper",
                    ],
                    None,
                    ASR_MODEL_FASTER_WHISPER,
                    60,
                    job,
                )
                .await?;
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_and_dismissal_control_one_time_banner() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!is_worker_installed_in(dir.path(), "vla"));
        assert!(!is_worker_installed_in(dir.path(), "asr"));

        std::fs::create_dir_all(dir.path().join("vla")).unwrap();
        std::fs::write(dir.path().join("vla").join(INSTALLED_MARKER), "ok").unwrap();
        assert!(is_worker_installed_in(dir.path(), "vla"));
        assert!(!is_worker_installed_in(dir.path(), "asr"));
    }

    #[test]
    fn hardware_recommendations_match_platform_accelerator() {
        let (metal_prof, _, _, metal_asr) = recommendation_for(ComputeBackend::Metal);
        assert_eq!(metal_prof, "local_mlx");
        assert_eq!(metal_asr, ASR_MODEL_MLX);

        let (cuda_prof, _, _, cuda_asr) = recommendation_for(ComputeBackend::Cuda);
        assert_eq!(cuda_prof, "local_cuda");
        assert_eq!(cuda_asr, ASR_MODEL_FASTER_WHISPER);

        let (cpu_prof, _, _, _) = recommendation_for(ComputeBackend::Cpu);
        assert_eq!(cpu_prof, "cloud_recommended");
    }
}
