//! Capability router and resource scheduler.
//!
//! [`InfraManager`] is the single facade the runtime talks to: it bundles the
//! probed [`HardwareProfile`], the [`ModelRegistry`] and the [`WorkerManager`],
//! and answers the two questions an agent harness asks on every task —
//! *which model should run this capability request?* ([`InfraManager::route`])
//! and *how wide can a subagent swarm safely fan out?*
//! ([`InfraManager::recommended_swarm_concurrency`]).
//!
//! Routing is deterministic and explainable: every [`RoutingDecision`] carries
//! the chosen model, its backend and endpoint, whether a fallback was taken,
//! and a human-readable reason. Local models are only selected when their
//! managed worker is currently [`WorkerState::Ready`], so an unstarted or
//! crashed worker degrades cleanly to `cloud-primary` instead of issuing
//! requests against a dead endpoint.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::capabilities::BackendCapabilities;
use crate::hardware::{ComputeBackend, HardwareProfile, probe_local_hardware};
use crate::registry::{CLOUD_PRIMARY_ID, ModelCapability, ModelDescriptor, ModelRegistry};
use crate::worker::{
    ManagedWorkerSpec, WorkerManager, WorkerSnapshot, WorkerStartOverrides, WorkerState,
};

/// Identifier of the default managed local VLA worker.
const DEFAULT_VLA_WORKER_ID: &str = "local-vla";
/// Endpoint the default local VLA worker listens on.
const DEFAULT_VLA_ENDPOINT: &str = "http://127.0.0.1:8765";
/// Default model reference passed to the local VLA worker.
const DEFAULT_VLA_MODEL_REF: &str = "SteelmanLabs/Dexter-1-0.8B";
/// Memory budget (MiB) reserved for the default Dexter-1 VLA worker.
const DEFAULT_VLA_MEMORY_MB: u64 = 4_800;
/// Port passed to the default local VLA worker.
const DEFAULT_VLA_PORT: &str = "8765";
/// Identifier of the default managed local VLM worker.
const DEFAULT_VLM_WORKER_ID: &str = "local-vlm";
/// Endpoint the default local VLM worker listens on.
const DEFAULT_VLM_ENDPOINT: &str = "http://127.0.0.1:8766";
/// Default model reference passed to the local VLM worker.
const DEFAULT_VLM_MODEL_REF: &str = "mlx-community/Qwen2.5-VL-7B-Instruct-4bit";
/// Memory budget (MiB) reserved for the default Qwen2.5-VL VLM worker.
const DEFAULT_VLM_MEMORY_MB: u64 = 5_200;
/// Port passed to the default local VLM worker.
const DEFAULT_VLM_PORT: &str = "8766";
/// Identifier of the default managed local ASR worker.
const DEFAULT_ASR_WORKER_ID: &str = "local-asr";
/// Endpoint the default local ASR worker listens on.
const DEFAULT_ASR_ENDPOINT: &str = "http://127.0.0.1:8767";
/// Default model reference passed to the local ASR worker.
const DEFAULT_ASR_MODEL_REF: &str = "mlx-community/whisper-large-v3-turbo";
/// Memory budget (MiB) reserved for the default Whisper ASR worker.
const DEFAULT_ASR_MEMORY_MB: u64 = 1_200;
/// Port passed to the default local ASR worker.
const DEFAULT_ASR_PORT: &str = "8767";
/// Free memory (MiB) below which only the minimum swarm concurrency is safe.
const MIN_FREE_MEMORY_MB: u64 = 4_096;
/// Free memory (MiB) that buys each additional concurrent swarm slot.
const MEMORY_PER_CONCURRENCY_SLOT_MB: u64 = 4_096;
/// Lower bound of the recommended swarm concurrency.
const MIN_SWARM_CONCURRENCY: usize = 2;
/// Upper bound of the recommended swarm concurrency.
const MAX_SWARM_CONCURRENCY: usize = 12;

/// Scheduling priority of a capability request.
///
/// Real-time computer use outranks an interactive turn, a speculative
/// subagent and a background bot. Serialized as `snake_case`, e.g.
/// `"computer_use_realtime"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskPriority {
    /// Time-critical GUI action prediction from the computer-use loop.
    ComputerUseRealtime,
    /// A foreground user turn that the UI is waiting on.
    Interactive,
    /// A speculative or parallel subagent task.
    Subagent,
    /// An always-on background bot with relaxed latency expectations.
    BackgroundBot,
}

/// A request for capacity to serve one [`ModelCapability`].
///
/// `prefer_local` asks the router to keep the work on local hardware when a
/// ready worker can satisfy it; `latency_sensitive` marks requests for which
/// added latency is unwelcome; `min_context_window` filters out models whose
/// context window is too small.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CapabilityRequest {
    /// The capability the task requires.
    pub capability: ModelCapability,
    /// Scheduling priority of the task.
    pub priority: TaskPriority,
    /// Bias routing towards local hardware when a ready worker matches.
    #[serde(default)]
    pub prefer_local: bool,
    /// Mark the request as sensitive to added latency.
    #[serde(default)]
    pub latency_sensitive: bool,
    /// Minimum acceptable context window in tokens, when set.
    #[serde(default)]
    pub min_context_window: Option<u64>,
}

/// The routing outcome for one [`CapabilityRequest`].
///
/// Every decision names the model, its backend and endpoint (when reachable
/// over HTTP), the managed worker hosting it (when local), whether the
/// preferred path had to fall back, and a short human-readable reason.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutingDecision {
    /// Identifier of the chosen [`ModelDescriptor`].
    pub model_id: String,
    /// Human-readable display name of the chosen model.
    pub model_name: String,
    /// Compute backend the chosen model runs on.
    pub backend: ComputeBackend,
    /// Endpoint URL, when the model is reached over HTTP.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Identifier of the managed worker hosting the model, when local.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_id: Option<String>,
    /// Whether the decision had to fall back from the preferred path.
    pub fallback_used: bool,
    /// Human-readable explanation of the decision.
    pub reason: String,
}

/// A unified, serializable snapshot of the infrastructure state.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InfraStatus {
    /// Probed hardware profile of the host.
    pub hardware: HardwareProfile,
    /// Every model descriptor in the registry, ordered by id.
    pub models: Vec<ModelDescriptor>,
    /// Every registered managed worker, ordered by id.
    pub workers: Vec<WorkerSnapshot>,
    /// Memory currently reserved by starting or ready workers, in MiB.
    pub allocated_memory_mb: u64,
    /// Total memory budgeted for model weights, in MiB.
    pub vram_budget_mb: u64,
    /// Hardware-aware recommended swarm concurrency.
    pub recommended_swarm_concurrency: usize,
}

/// The ZenForge AI infrastructure facade.
///
/// Clones share the same [`ModelRegistry`] table and [`WorkerManager`] state
/// behind `Arc`s, so worker registrations and model changes are visible to
/// every holder. The facade bundles hardware probing, the model registry and
/// managed worker lifecycle behind one routing and scheduling surface.
#[derive(Clone, Debug)]
pub struct InfraManager {
    hardware: HardwareProfile,
    registry: ModelRegistry,
    workers: WorkerManager,
}

impl InfraManager {
    /// Opens the infrastructure rooted at `data_dir`.
    ///
    /// Probes local hardware, opens (creating if needed) the persistent
    /// registry at `<data_dir>/infra-registry.json`, creates a worker manager
    /// and registers the default `local-vla` worker pointing at
    /// `<worker_root>/workers/vla-worker/server.py` plus the default
    /// `local-vlm` worker pointing at `<worker_root>/workers/vlm-worker/server.py`.
    /// Plus the default `local-asr` worker pointing at
    /// `<worker_root>/workers/asr-worker/server.py`.
    ///
    /// `repo_or_resource_root` locates the repository or resource root that
    /// contains `workers/`; when `None` the current working directory is used.
    pub fn open(
        data_dir: impl Into<PathBuf>,
        repo_or_resource_root: Option<PathBuf>,
    ) -> std::io::Result<Self> {
        let data_dir = data_dir.into();
        let hardware = probe_local_hardware();
        let registry = ModelRegistry::open(&data_dir, hardware.primary_local_backend)
            .map_err(|error| std::io::Error::other(error.to_string()))?;
        let workers = WorkerManager::new();
        let root = repo_or_resource_root
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        workers.register(default_vla_worker_spec(&root, &hardware)?);
        workers.register(default_vlm_worker_spec(&root, &hardware)?);
        workers.register(default_asr_worker_spec(&root, &hardware)?);
        Ok(Self {
            hardware,
            registry,
            workers,
        })
    }

    /// Creates an in-memory manager for the local machine.
    pub fn in_memory() -> Self {
        let hardware = probe_local_hardware();
        let registry = ModelRegistry::in_memory(hardware.primary_local_backend);
        let workers = WorkerManager::new();
        Self {
            hardware,
            registry,
            workers,
        }
    }

    /// Builds a manager from explicit components.
    ///
    /// Intended for deterministic tests that supply a fixed hardware profile,
    /// registry and worker manager.
    pub fn with_hardware(
        hardware: HardwareProfile,
        registry: ModelRegistry,
        workers: WorkerManager,
    ) -> Self {
        Self {
            hardware,
            registry,
            workers,
        }
    }

    /// The probed hardware profile of the host.
    pub fn hardware(&self) -> &HardwareProfile {
        &self.hardware
    }

    /// The model & capability registry.
    pub fn registry(&self) -> &ModelRegistry {
        &self.registry
    }

    /// The managed worker lifecycle manager.
    pub fn workers(&self) -> &WorkerManager {
        &self.workers
    }

    /// Total memory budgeted for model weights across accelerators, in MiB.
    pub fn vram_budget_mb(&self) -> u64 {
        self.hardware.total_vram_budget_mb()
    }

    /// Starts the registered worker `id` within the memory budget.
    pub async fn start_worker(
        &self,
        id: &str,
        overrides: Option<WorkerStartOverrides>,
    ) -> Result<WorkerSnapshot, String> {
        self.workers
            .start(id, self.vram_budget_mb(), overrides)
            .await
    }

    /// Stops the registered worker `id`.
    pub async fn stop_worker(&self, id: &str) -> Result<WorkerSnapshot, String> {
        self.workers.stop(id).await
    }

    /// Stops every running managed worker.
    pub async fn stop_all_workers(&self) {
        self.workers.stop_all().await;
    }

    /// Chooses a model for `req` given the current registry and worker state.
    ///
    /// GuiVla requests pick a ready local VLA model when one exists and fall
    /// back to `cloud-primary` otherwise. Requests with `prefer_local` set, or
    /// issued at `BackgroundBot` / `Subagent` priority, prefer a ready matching
    /// local or remote worker and otherwise fall back to `cloud-primary`.
    /// `Interactive` and `Reasoning` requests default to `cloud-primary` unless
    /// `prefer_local` is set.
    pub fn route(&self, req: &CapabilityRequest) -> RoutingDecision {
        let models = self.registry.list();
        let workers = self.workers.list();
        let ready: BTreeMap<&str, &WorkerSnapshot> = workers
            .iter()
            .filter(|worker| worker.state == WorkerState::Ready)
            .map(|worker| (worker.id.as_str(), worker))
            .collect();
        let fallback = fallback_decision(&models);

        let prefer_local_priority = matches!(
            req.priority,
            TaskPriority::BackgroundBot | TaskPriority::Subagent
        );
        let wants_local = req.prefer_local || prefer_local_priority;

        if req.capability == ModelCapability::GuiVla {
            if let Some(model) =
                self.pick_ready(&models, req, &ready, &workers, |model| model.is_local())
            {
                return self.decision_for(
                    model,
                    &ready,
                    false,
                    "ready local VLA worker selected for GuiVla",
                );
            }
            return fallback_with_reason(
                fallback,
                "no local VLA worker ready; falling back to Freefall AX + cloud",
            );
        }

        if wants_local {
            if let Some(model) = self.pick_ready(&models, req, &ready, &workers, |_| true) {
                return self.decision_for(
                    model,
                    &ready,
                    false,
                    &format!("ready local worker selected for {:?} request", req.priority),
                );
            }
            return fallback_with_reason(
                fallback,
                &format!(
                    "no ready local worker matches {:?}; falling back to cloud-primary",
                    req.capability
                ),
            );
        }

        let mut decision = fallback;
        decision.fallback_used = false;
        decision.reason = format!(
            "cloud default for {:?} {:?} request",
            req.priority, req.capability
        );
        decision
    }

    /// Hardware-aware recommendation for how many subagents may run in parallel.
    ///
    /// Derived from the host CPU core count and the remaining free model memory
    /// budget (`vram_budget_mb - allocated_memory_mb`), clamped to `2..=12` so a
    /// swarm never thrashes a small host or starves a large one.
    pub fn recommended_swarm_concurrency(&self) -> usize {
        let budget_mb = self.vram_budget_mb();
        let allocated_mb = self.workers.allocated_memory_mb();
        let free_mb = budget_mb.saturating_sub(allocated_mb);
        let cpu_based = (self.hardware.cpu_cores / 2).max(1);
        let memory_based = if free_mb < MIN_FREE_MEMORY_MB {
            1
        } else {
            (free_mb / MEMORY_PER_CONCURRENCY_SLOT_MB) as usize
        };
        cpu_based
            .min(memory_based)
            .clamp(MIN_SWARM_CONCURRENCY, MAX_SWARM_CONCURRENCY)
    }

    /// Captures a unified status snapshot for the HTTP surface and logs.
    pub fn status_snapshot(&self) -> InfraStatus {
        InfraStatus {
            hardware: self.hardware.clone(),
            models: self.registry.list(),
            workers: self.workers.list(),
            allocated_memory_mb: self.workers.allocated_memory_mb(),
            vram_budget_mb: self.vram_budget_mb(),
            recommended_swarm_concurrency: self.recommended_swarm_concurrency(),
        }
    }

    fn pick_ready<'a>(
        &self,
        models: &'a [ModelDescriptor],
        req: &CapabilityRequest,
        ready: &BTreeMap<&str, &WorkerSnapshot>,
        workers: &[WorkerSnapshot],
        extra: impl Fn(&ModelDescriptor) -> bool,
    ) -> Option<&'a ModelDescriptor> {
        let mut candidates: Vec<&ModelDescriptor> = models
            .iter()
            .filter(|model| self.model_is_eligible(model, req))
            .filter(|model| extra(model))
            .filter(|model| self.model_is_ready(model, ready, workers))
            .collect();
        let running_ref = candidates.iter().find_map(|model| {
            model
                .worker_id
                .as_deref()
                .and_then(|id| ready.get(id))
                .map(|worker| worker.model_ref.as_str())
        });
        candidates.sort_by_key(|model| {
            let (locality, _memory) = self.model_priority(model);
            let running_match = running_ref
                .map(|reference| model.model_ref == reference)
                .unwrap_or(false);
            let primary_default = model.model_ref == DEFAULT_VLA_MODEL_REF;
            (locality, running_match, primary_default)
        });
        candidates.pop()
    }

    fn model_is_eligible(&self, model: &ModelDescriptor, req: &CapabilityRequest) -> bool {
        if !model.enabled || !model.has_capability(req.capability) {
            return false;
        }
        match req.min_context_window {
            Some(minimum) => model.context_window >= minimum,
            None => true,
        }
    }

    /// Whether `model` is served by a ready managed worker.
    ///
    /// Only local descriptors need a worker: a descriptor with a `worker_id`
    /// requires that worker to report [`WorkerState::Ready`], and a local
    /// descriptor without one is matched by a ready worker whose id equals the
    /// model id. Cloud and remote descriptors are never returned as a local
    /// worker match (they are only reached via [`Self::fallback_decision`]).
    fn model_is_ready(
        &self,
        model: &ModelDescriptor,
        ready: &BTreeMap<&str, &WorkerSnapshot>,
        workers: &[WorkerSnapshot],
    ) -> bool {
        if !model.is_local() {
            return false;
        }
        let worker_id = model.worker_id.as_deref().unwrap_or(model.id.as_str());
        ready.contains_key(worker_id)
            || workers
                .iter()
                .any(|worker| worker.id == model.id && worker.state == WorkerState::Ready)
    }

    /// Higher values win when several ready models match: accelerator-backed
    /// local first, then remote nodes, then CPU, then cloud.
    fn model_priority(&self, model: &ModelDescriptor) -> (u8, u64) {
        let locality = match model.backend {
            ComputeBackend::Metal | ComputeBackend::Cuda => 2,
            ComputeBackend::RemoteNode => 1,
            ComputeBackend::Cpu => 1,
            ComputeBackend::CloudApi => 0,
        };
        (locality, model.memory_mb)
    }

    fn decision_for(
        &self,
        model: &ModelDescriptor,
        ready: &BTreeMap<&str, &WorkerSnapshot>,
        fallback_used: bool,
        reason: &str,
    ) -> RoutingDecision {
        let endpoint = model.endpoint.clone().or_else(|| {
            model
                .worker_id
                .as_deref()
                .and_then(|id| ready.get(id))
                .map(|worker| worker.endpoint.clone())
        });
        RoutingDecision {
            model_id: model.id.clone(),
            model_name: model.name.clone(),
            backend: model.backend,
            endpoint,
            worker_id: model.worker_id.clone(),
            fallback_used,
            reason: reason.to_string(),
        }
    }
}

/// Builds the conservative `cloud-primary` fallback decision.
fn fallback_decision(models: &[ModelDescriptor]) -> RoutingDecision {
    let cloud = models
        .iter()
        .find(|model| model.backend == ComputeBackend::CloudApi && model.enabled)
        .or_else(|| models.iter().find(|model| model.id == CLOUD_PRIMARY_ID));
    match cloud {
        Some(model) => RoutingDecision {
            model_id: model.id.clone(),
            model_name: model.name.clone(),
            backend: model.backend,
            endpoint: model.endpoint.clone(),
            worker_id: model.worker_id.clone(),
            fallback_used: true,
            reason: "cloud-primary fallback".to_string(),
        },
        None => RoutingDecision {
            model_id: CLOUD_PRIMARY_ID.to_string(),
            model_name: "Cloud Primary".to_string(),
            backend: ComputeBackend::CloudApi,
            endpoint: None,
            worker_id: None,
            fallback_used: true,
            reason: "cloud-primary fallback (no registry descriptor)".to_string(),
        },
    }
}

fn fallback_with_reason(mut decision: RoutingDecision, reason: &str) -> RoutingDecision {
    decision.fallback_used = true;
    decision.reason = reason.to_string();
    decision
}

fn default_vla_worker_spec(
    root: &Path,
    hardware: &HardwareProfile,
) -> std::io::Result<ManagedWorkerSpec> {
    let script_path = root.join("workers/vla-worker/server.py");
    if !script_path.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!(
                "vla-worker script not found at {}; set a repo/resource root that contains workers/vla-worker/server.py",
                script_path.display()
            ),
        ));
    }
    let cwd = script_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| root.to_path_buf());
    let mut env = BTreeMap::new();
    env.insert(
        "ZF_VLA_MODEL_REF".to_string(),
        DEFAULT_VLA_MODEL_REF.to_string(),
    );

    // When Steelman Labs' Dexter-1 venv is installed, run the worker through
    // it so `dexter_server` + MLX are on `sys.path`; otherwise fall back to
    // the system Python with backend auto-detection.
    let dexter_python = user_home_dir()
        .map(|home| {
            home.join(".zenforge/workers/dexter/src/server/.venv")
                .join(venv_python_relative())
        })
        .filter(|python| python.is_file());
    let (command, mut args) = match dexter_python {
        Some(python) => (
            python.display().to_string(),
            vec![
                "--host".to_string(),
                "127.0.0.1".to_string(),
                "--port".to_string(),
                DEFAULT_VLA_PORT.to_string(),
                "--backend".to_string(),
                "dexter".to_string(),
                "--model".to_string(),
                DEFAULT_VLA_MODEL_REF.to_string(),
            ],
        ),
        None => (
            default_python_command(),
            vec![
                "--port".to_string(),
                DEFAULT_VLA_PORT.to_string(),
                "--backend".to_string(),
                "auto".to_string(),
            ],
        ),
    };
    args.insert(0, script_path.display().to_string());

    Ok(ManagedWorkerSpec {
        id: DEFAULT_VLA_WORKER_ID.to_string(),
        name: "Local VLA Worker".to_string(),
        kind: "vla-worker".to_string(),
        command,
        args,
        cwd: Some(cwd),
        env,
        endpoint: DEFAULT_VLA_ENDPOINT.to_string(),
        health_path: "/health".to_string(),
        memory_mb: DEFAULT_VLA_MEMORY_MB,
        backend: hardware.primary_local_backend,
        model_ref: DEFAULT_VLA_MODEL_REF.to_string(),
        capabilities: BackendCapabilities::mlx_lm(),
    })
}

/// The VLM worker prefers MLX on Apple Silicon, CUDA on NVIDIA hosts and the
/// CPU fallback elsewhere (mirroring what `--backend auto` picks in Python).
fn default_vlm_backend(hardware: &HardwareProfile) -> ComputeBackend {
    match hardware.primary_local_backend {
        ComputeBackend::Metal | ComputeBackend::Cuda => hardware.primary_local_backend,
        _ => ComputeBackend::Cpu,
    }
}

fn default_vlm_worker_spec(
    root: &Path,
    hardware: &HardwareProfile,
) -> std::io::Result<ManagedWorkerSpec> {
    let script_path = root.join("workers/vlm-worker/server.py");
    if !script_path.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!(
                "vlm-worker script not found at {}; set a repo/resource root that contains workers/vlm-worker/server.py",
                script_path.display()
            ),
        ));
    }
    let cwd = script_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| root.to_path_buf());
    let mut env = BTreeMap::new();
    env.insert(
        "ZF_VLM_MODEL_REF".to_string(),
        DEFAULT_VLM_MODEL_REF.to_string(),
    );
    let args = vec![
        script_path.display().to_string(),
        "--host".to_string(),
        "127.0.0.1".to_string(),
        "--port".to_string(),
        DEFAULT_VLM_PORT.to_string(),
        "--backend".to_string(),
        "auto".to_string(),
        "--model".to_string(),
        DEFAULT_VLM_MODEL_REF.to_string(),
    ];
    Ok(ManagedWorkerSpec {
        id: DEFAULT_VLM_WORKER_ID.to_string(),
        name: "Local VLM Worker".to_string(),
        kind: "vlm-worker".to_string(),
        command: default_python_command(),
        args,
        cwd: Some(cwd),
        env,
        endpoint: DEFAULT_VLM_ENDPOINT.to_string(),
        health_path: "/health".to_string(),
        memory_mb: DEFAULT_VLM_MEMORY_MB,
        backend: default_vlm_backend(hardware),
        model_ref: DEFAULT_VLM_MODEL_REF.to_string(),
        capabilities: BackendCapabilities::mlx_lm(),
    })
}

/// Checks whether the `local-asr` worker's local virtualenv exists on disk.
///
/// The worker installs its optional MLX / Faster-Whisper runtime into
/// `~/.zenforge/workers/asr/.venv`; `zf-server` uses this check to decide
/// whether an on-demand `local-asr` auto-start makes sense.
pub fn local_asr_venv_installed() -> bool {
    user_home_dir()
        .map(|home| home.join(".zenforge/workers/asr/.venv"))
        .is_some_and(|venv| venv.is_dir())
}

/// Resolves the Python interpreter for the `local-asr` worker, preferring the
/// worker's local virtualenv (`~/.zenforge/workers/asr/.venv`) over system
/// Python. On Windows the venv interpreter lives under `Scripts/python.exe`.
fn resolve_asr_python_command() -> String {
    let Some(home) = user_home_dir() else {
        return default_python_command();
    };
    let venv = home.join(".zenforge/workers/asr/.venv");
    if let Some(python) = venv_python_in(&venv) {
        return python.display().to_string();
    }
    default_python_command()
}

/// The bare interpreter name on `PATH` for this platform.
fn default_python_command() -> String {
    if cfg!(windows) { "python" } else { "python3" }.to_string()
}

/// The interpreter path, relative to a virtualenv root, for this platform.
fn venv_python_relative() -> &'static str {
    if cfg!(windows) {
        "Scripts/python.exe"
    } else {
        "bin/python"
    }
}

/// The per-user home directory: `HOME`, falling back to `USERPROFILE` on
/// Windows where `HOME` is typically unset.
fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
}

/// Returns the interpreter path inside `venv` when one exists, checking the
/// Unix layout first on non-Windows hosts and the Windows layout first on
/// Windows.
fn venv_python_in(venv: &Path) -> Option<PathBuf> {
    let unix = venv.join("bin/python");
    let windows = venv.join("Scripts/python.exe");
    let candidates = if cfg!(windows) {
        [windows, unix]
    } else {
        [unix, windows]
    };
    candidates.into_iter().find(|python| python.is_file())
}

fn default_asr_worker_spec(
    root: &Path,
    hardware: &HardwareProfile,
) -> std::io::Result<ManagedWorkerSpec> {
    let script_path = root.join("workers/asr-worker/server.py");
    if !script_path.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!(
                "asr-worker script not found at {}; set a repo/resource root that contains workers/asr-worker/server.py",
                script_path.display()
            ),
        ));
    }
    let cwd = script_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| root.to_path_buf());
    let mut env = BTreeMap::new();
    env.insert(
        "ZF_ASR_MODEL_REF".to_string(),
        DEFAULT_ASR_MODEL_REF.to_string(),
    );
    let args = vec![
        script_path.display().to_string(),
        "--host".to_string(),
        "127.0.0.1".to_string(),
        "--port".to_string(),
        DEFAULT_ASR_PORT.to_string(),
        "--backend".to_string(),
        "auto".to_string(),
        "--model".to_string(),
        DEFAULT_ASR_MODEL_REF.to_string(),
    ];
    Ok(ManagedWorkerSpec {
        id: DEFAULT_ASR_WORKER_ID.to_string(),
        name: "Local ASR Worker".to_string(),
        kind: "asr-worker".to_string(),
        command: resolve_asr_python_command(),
        args,
        cwd: Some(cwd),
        env,
        endpoint: DEFAULT_ASR_ENDPOINT.to_string(),
        health_path: "/health".to_string(),
        memory_mb: DEFAULT_ASR_MEMORY_MB,
        backend: default_vlm_backend(hardware),
        model_ref: DEFAULT_ASR_MODEL_REF.to_string(),
        capabilities: BackendCapabilities::mlx_lm(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hardware::{AcceleratorInfo, HardwareProfile};
    use crate::registry::{LOCAL_VLA_DEXTER_ID, LOCAL_VLM_QWEN_VL_ID, ModelRegistry};
    use chrono::Utc;

    /// Repository root of this checkout (`crates/zf-infra/../..`), which
    /// contains `workers/vla-worker/` and `workers/vlm-worker/`.
    const REPO_ROOT_RESOURCE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

    fn hardware(cores: usize, budget_mb: u64, backend: ComputeBackend) -> HardwareProfile {
        HardwareProfile {
            os: "macos".into(),
            arch: "aarch64".into(),
            cpu_brand: "Apple M3 Pro".into(),
            cpu_cores: cores,
            ram_total_mb: budget_mb,
            accelerators: vec![AcceleratorInfo {
                backend,
                name: "Apple M3 Pro".into(),
                vram_total_mb: budget_mb,
                vram_budget_mb: budget_mb,
                unified_memory: backend == ComputeBackend::Metal,
            }],
            primary_local_backend: backend,
            probed_at: Utc::now(),
        }
    }

    fn vla_spec(id: &str, endpoint: String, memory_mb: u64) -> ManagedWorkerSpec {
        ManagedWorkerSpec {
            id: id.into(),
            name: "Local VLA".into(),
            kind: "vla-worker".into(),
            command: "sleep".into(),
            args: vec!["30".into()],
            cwd: None,
            env: BTreeMap::new(),
            endpoint,
            health_path: "/health".into(),
            memory_mb,
            backend: ComputeBackend::Metal,
            model_ref: "SteelmanLabs/Dexter-1-0.8B".into(),
            capabilities: BackendCapabilities::default(),
        }
    }

    /// Starts a stub HTTP server answering 200 OK to health probes and returns
    /// its base URL plus a shutdown trigger.
    async fn health_server() -> (String, tokio::sync::oneshot::Sender<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, mut rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut rx => break,
                    Ok((mut stream, _)) = listener.accept() => {
                        let _ = tokio::io::AsyncWriteExt::write_all(
                            &mut stream,
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                        )
                        .await;
                    }
                }
            }
        });
        (format!("http://{addr}"), tx)
    }

    fn request(
        capability: ModelCapability,
        priority: TaskPriority,
        prefer_local: bool,
    ) -> CapabilityRequest {
        CapabilityRequest {
            capability,
            priority,
            prefer_local,
            latency_sensitive: false,
            min_context_window: None,
        }
    }

    #[tokio::test]
    async fn vla_requests_pick_ready_worker_or_fall_back_to_cloud() {
        let hw = hardware(10, 24_000, ComputeBackend::Metal);
        let manager = InfraManager::with_hardware(
            hw.clone(),
            ModelRegistry::in_memory(ComputeBackend::Metal),
            WorkerManager::new(),
        );
        let req = request(
            ModelCapability::GuiVla,
            TaskPriority::ComputerUseRealtime,
            false,
        );
        let fallback = manager.route(&req);
        assert_eq!(fallback.model_id, CLOUD_PRIMARY_ID);
        assert_eq!(fallback.backend, ComputeBackend::CloudApi);
        assert!(fallback.fallback_used);
        assert!(fallback.reason.contains("no local VLA worker ready"));

        let (endpoint, _shutdown) = health_server().await;
        let workers = WorkerManager::new();
        workers.register(vla_spec("local-vla", endpoint, DEFAULT_VLA_MEMORY_MB));
        workers.start("local-vla", 8_000, None).await.unwrap();
        let manager = InfraManager::with_hardware(
            hw,
            ModelRegistry::in_memory(ComputeBackend::Metal),
            workers,
        );
        let decision = manager.route(&req);
        assert_eq!(decision.model_id, LOCAL_VLA_DEXTER_ID);
        assert_eq!(decision.backend, ComputeBackend::Metal);
        assert_eq!(decision.worker_id.as_deref(), Some("local-vla"));
        assert!(decision.endpoint.is_some());
        assert!(!decision.fallback_used);
    }

    #[tokio::test]
    async fn prefer_local_and_background_routes_use_ready_worker() {
        let hw = hardware(10, 24_000, ComputeBackend::Metal);
        let (endpoint, _shutdown) = health_server().await;
        let workers = WorkerManager::new();
        workers.register(vla_spec("local-vla", endpoint, DEFAULT_VLA_MEMORY_MB));
        workers.start("local-vla", 8_000, None).await.unwrap();
        let manager = InfraManager::with_hardware(
            hw,
            ModelRegistry::in_memory(ComputeBackend::Metal),
            workers,
        );
        let decision = manager.route(&CapabilityRequest {
            capability: ModelCapability::Vision,
            priority: TaskPriority::BackgroundBot,
            prefer_local: true,
            latency_sensitive: false,
            min_context_window: Some(8_192),
        });
        assert_eq!(decision.model_id, LOCAL_VLA_DEXTER_ID);
        assert!(!decision.fallback_used);
        assert_eq!(decision.backend, ComputeBackend::Metal);
        assert_eq!(decision.worker_id.as_deref(), Some("local-vla"));

        let no_ready = InfraManager::with_hardware(
            hardware(10, 24_000, ComputeBackend::Metal),
            ModelRegistry::in_memory(ComputeBackend::Metal),
            WorkerManager::new(),
        );
        let fallback = no_ready.route(&request(
            ModelCapability::Text,
            TaskPriority::Subagent,
            true,
        ));
        assert_eq!(fallback.model_id, CLOUD_PRIMARY_ID);
        assert!(fallback.fallback_used);
    }

    #[test]
    fn interactive_and_reasoning_default_to_cloud() {
        let manager = InfraManager::with_hardware(
            hardware(10, 24_000, ComputeBackend::Metal),
            ModelRegistry::in_memory(ComputeBackend::Metal),
            WorkerManager::new(),
        );
        for capability in [ModelCapability::Text, ModelCapability::Reasoning] {
            let decision = manager.route(&request(capability, TaskPriority::Interactive, false));
            assert_eq!(decision.model_id, CLOUD_PRIMARY_ID);
            assert_eq!(decision.backend, ComputeBackend::CloudApi);
            assert!(!decision.fallback_used);
        }
        assert_eq!(
            manager
                .route(&request(
                    ModelCapability::Text,
                    TaskPriority::Interactive,
                    false
                ))
                .reason,
            "cloud default for Interactive Text request"
        );
    }

    #[tokio::test]
    async fn recommended_swarm_concurrency_scales_with_cores_budget_and_allocation() {
        let low = InfraManager::with_hardware(
            hardware(2, 8_000, ComputeBackend::Metal),
            ModelRegistry::in_memory(ComputeBackend::Metal),
            WorkerManager::new(),
        );
        assert_eq!(low.recommended_swarm_concurrency(), 2);

        let mid = InfraManager::with_hardware(
            hardware(16, 32_000, ComputeBackend::Metal),
            ModelRegistry::in_memory(ComputeBackend::Metal),
            WorkerManager::new(),
        );
        assert_eq!(mid.recommended_swarm_concurrency(), 7);

        let large = InfraManager::with_hardware(
            hardware(48, 128_000, ComputeBackend::Cuda),
            ModelRegistry::in_memory(ComputeBackend::Cuda),
            WorkerManager::new(),
        );
        assert_eq!(large.recommended_swarm_concurrency(), 12);

        // Starting a worker reserves memory from the free budget, which
        // shrinks the concurrency recommendation.
        let (endpoint, _shutdown) = health_server().await;
        let workers = WorkerManager::new();
        workers.register(vla_spec("local-vla", endpoint, 24_000));
        workers.start("local-vla", 32_000, None).await.unwrap();
        let allocated = InfraManager::with_hardware(
            hardware(16, 32_000, ComputeBackend::Metal),
            ModelRegistry::in_memory(ComputeBackend::Metal),
            workers,
        );
        assert_eq!(allocated.status_snapshot().allocated_memory_mb, 24_000);
        assert_eq!(allocated.recommended_swarm_concurrency(), 2);
    }

    #[tokio::test]
    async fn open_registers_default_local_vlm_worker() {
        let dir = tempfile::tempdir().unwrap();
        let manager =
            InfraManager::open(dir.path(), Some(PathBuf::from(REPO_ROOT_RESOURCE))).unwrap();
        let worker = manager.workers().get(DEFAULT_VLM_WORKER_ID).unwrap();
        assert_eq!(worker.kind, "vlm-worker");
        assert_eq!(worker.endpoint, DEFAULT_VLM_ENDPOINT);
        assert_eq!(worker.model_ref, DEFAULT_VLM_MODEL_REF);
        assert_eq!(worker.memory_mb, DEFAULT_VLM_MEMORY_MB);
        assert_eq!(worker.state, WorkerState::Stopped);
        // The VLA worker is still registered alongside it.
        assert!(manager.workers().get(DEFAULT_VLA_WORKER_ID).is_some());

        let spec =
            default_vlm_worker_spec(Path::new(REPO_ROOT_RESOURCE), manager.hardware()).unwrap();
        assert!(
            spec.args
                .iter()
                .any(|arg| arg.ends_with("workers/vlm-worker/server.py")),
            "{:?}",
            spec.args
        );
        assert!(
            spec.args
                .windows(2)
                .any(|pair| pair == ["--backend", "auto"]),
            "{:?}",
            spec.args
        );
        assert!(
            spec.args
                .windows(2)
                .any(|pair| pair == ["--port", DEFAULT_VLM_PORT]),
            "{:?}",
            spec.args
        );
        match manager.hardware().primary_local_backend {
            ComputeBackend::Metal => assert_eq!(spec.backend, ComputeBackend::Metal),
            ComputeBackend::Cuda => assert_eq!(spec.backend, ComputeBackend::Cuda),
            _ => assert_eq!(spec.backend, ComputeBackend::Cpu),
        }
    }

    #[tokio::test]
    async fn open_registers_default_local_asr_worker() {
        let dir = tempfile::tempdir().unwrap();
        let manager =
            InfraManager::open(dir.path(), Some(PathBuf::from(REPO_ROOT_RESOURCE))).unwrap();
        let worker = manager.workers().get(DEFAULT_ASR_WORKER_ID).unwrap();
        assert_eq!(worker.kind, "asr-worker");
        assert_eq!(worker.endpoint, DEFAULT_ASR_ENDPOINT);
        assert_eq!(worker.model_ref, DEFAULT_ASR_MODEL_REF);
        assert_eq!(worker.memory_mb, DEFAULT_ASR_MEMORY_MB);
        assert_eq!(worker.state, WorkerState::Stopped);
        // The VLA and VLM workers are still registered alongside it.
        assert!(manager.workers().get(DEFAULT_VLA_WORKER_ID).is_some());
        assert!(manager.workers().get(DEFAULT_VLM_WORKER_ID).is_some());

        let spec =
            default_asr_worker_spec(Path::new(REPO_ROOT_RESOURCE), manager.hardware()).unwrap();
        assert!(
            spec.args
                .iter()
                .any(|arg| arg.ends_with("workers/asr-worker/server.py")),
            "{:?}",
            spec.args
        );
        assert!(
            spec.args
                .windows(2)
                .any(|pair| pair == ["--backend", "auto"]),
            "{:?}",
            spec.args
        );
        assert!(
            spec.args
                .windows(2)
                .any(|pair| pair == ["--port", DEFAULT_ASR_PORT]),
            "{:?}",
            spec.args
        );
        assert!(!spec.command.is_empty());
    }

    #[test]
    fn venv_python_in_prefers_existing_interpreter() {
        let dir = tempfile::tempdir().unwrap();
        let venv = dir.path().join(".venv");
        assert!(venv_python_in(&venv).is_none());
        let python = if cfg!(windows) {
            venv.join("Scripts/python.exe")
        } else {
            venv.join("bin/python")
        };
        std::fs::create_dir_all(python.parent().unwrap()).unwrap();
        std::fs::write(&python, b"").unwrap();
        assert_eq!(venv_python_in(&venv), Some(python));
    }

    #[tokio::test]
    async fn vision_routes_to_ready_local_vlm_worker() {
        let hw = hardware(10, 24_000, ComputeBackend::Metal);
        let (endpoint, _shutdown) = health_server().await;
        let mut spec = vla_spec("local-vlm", endpoint, DEFAULT_VLM_MEMORY_MB);
        spec.kind = "vlm-worker".into();
        spec.model_ref = DEFAULT_VLM_MODEL_REF.into();
        let workers = WorkerManager::new();
        workers.register(spec);
        workers.start("local-vlm", 8_000, None).await.unwrap();
        let manager = InfraManager::with_hardware(
            hw,
            ModelRegistry::in_memory(ComputeBackend::Metal),
            workers,
        );

        // Vision with prefer_local picks the managed local-vlm worker.
        let decision = manager.route(&request(
            ModelCapability::Vision,
            TaskPriority::Interactive,
            true,
        ));
        assert_eq!(decision.model_id, LOCAL_VLM_QWEN_VL_ID);
        assert_eq!(
            decision.worker_id.as_deref().map(str::to_owned),
            Some(DEFAULT_VLM_WORKER_ID.to_string())
        );
        assert_eq!(decision.backend, ComputeBackend::Metal);
        assert!(decision.endpoint.is_some());
        assert!(!decision.fallback_used);

        // Without a ready local-vlm worker, Vision falls back to cloud-primary.
        let no_ready = InfraManager::with_hardware(
            hardware(10, 24_000, ComputeBackend::Metal),
            ModelRegistry::in_memory(ComputeBackend::Metal),
            WorkerManager::new(),
        );
        let fallback = no_ready.route(&request(
            ModelCapability::Vision,
            TaskPriority::Interactive,
            true,
        ));
        assert_eq!(fallback.model_id, CLOUD_PRIMARY_ID);
        assert!(fallback.fallback_used);
    }

    #[tokio::test]
    async fn vision_routes_to_remote_vlm_descriptor_when_registered() {
        // A remote OpenAI-compatible VLM (e.g. RTX 5070 Ti node) registered as a
        // Cuda descriptor is selected for Vision when it is the ready candidate.
        let hw = hardware(10, 24_000, ComputeBackend::Cuda);
        let (endpoint, _shutdown) = health_server().await;
        let workers = WorkerManager::new();
        let manager = InfraManager::with_hardware(
            hw,
            ModelRegistry::in_memory(ComputeBackend::Cuda),
            workers,
        );
        let remote = ModelDescriptor {
            id: "remote-vlm-5070ti".into(),
            name: "Remote Qwen2.5-VL (5070 Ti)".into(),
            backend: ComputeBackend::Cuda,
            capabilities: vec![ModelCapability::Vision],
            memory_mb: 0,
            context_window: 32_768,
            endpoint: Some(endpoint.clone()),
            model_ref: "Qwen/Qwen2.5-VL-7B-Instruct".into(),
            worker_id: Some(DEFAULT_VLM_WORKER_ID.to_string()),
            enabled: true,
            builtin: false,
        };
        manager.registry().upsert(remote).unwrap();
        let mut spec = vla_spec("local-vlm", endpoint.clone(), DEFAULT_VLM_MEMORY_MB);
        spec.kind = "vlm-worker".into();
        spec.backend = ComputeBackend::Cuda;
        spec.model_ref = "Qwen/Qwen2.5-VL-7B-Instruct".into();
        manager.workers().register(spec);
        manager
            .workers()
            .start("local-vlm", 24_000, None)
            .await
            .unwrap();

        let decision = manager.route(&request(
            ModelCapability::Vision,
            TaskPriority::Interactive,
            true,
        ));
        assert_eq!(decision.model_id, "remote-vlm-5070ti");
        assert_eq!(decision.backend, ComputeBackend::Cuda);
        assert_eq!(decision.worker_id.as_deref(), Some(DEFAULT_VLM_WORKER_ID));
        assert_eq!(decision.endpoint.as_deref(), Some(endpoint.as_str()));
        assert!(!decision.fallback_used);
    }
}
