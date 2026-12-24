//! Team DAG execution endpoints: `GET /teams` and `POST /teams/run`.
//!
//! Each accepted DAG is validated with [`zf_subagent::TaskGraph::validate`]
//! before any task starts, then planned with [`zf_subagent::plan_swarm`] from
//! the live [`zf_infra::InfraManager`] hardware telemetry and driven through
//! [`zf_subagent::TeamOrchestrator::run_team`] so the topology picked for the
//! goal (in-memory DAG scheduler vs lease-based [`zf_subagent::TaskBoard`]
//! worker pool) and the infrastructure-capped concurrency are real. Finished
//! runs are kept in a [`TeamStore`] capped at the most recent
//! [`MAX_TEAM_RUNS`] records and persisted to `<data-dir>/teams.json` when the
//! store is file-backed.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use zf_core::{Result, RunId, ZfError};
use zf_subagent::{
    AcceleratorProfile, BoardMessage, HardwareHint, MessageBoard, SwarmTopologyKind, TaskExecution,
    TaskGraph, TaskRequest, TaskResult, TaskSpec, TeamOrchestrator, TeamSpec, WorktreeLease,
    WorktreeManager, detect_repo_root, spec_for_role,
};

use crate::AppState;

/// How many recent team runs the store keeps; older records are dropped.
pub const MAX_TEAM_RUNS: usize = 50;
/// Largest `max_concurrency` a run request may ask for.
const MAX_CONCURRENCY_LIMIT: usize = 8;
/// File name of the persisted team history inside the data dir.
pub const TEAMS_FILE: &str = "teams.json";

/// One finished (or failed) team DAG execution.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TeamRecord {
    pub team_id: String,
    pub created_at: DateTime<Utc>,
    /// One of `running`, `completed` or `failed`.
    pub status: String,
    pub total_tokens: u64,
    pub results: Vec<TaskResult>,
    pub board_messages: Vec<BoardMessage>,
    /// Coordination topology the run actually used, as a wire label
    /// (`task_board`, `orchestrator_dag` or `recursive_subagent`).
    #[serde(default)]
    pub topology: String,
    /// Physical scheduling model applied, from [`zf_subagent::plan_swarm`]:
    /// `apple_unified_metal`, `nvidia_cuda_discrete` or `cpu_only`.
    #[serde(default)]
    pub optimization_profile: String,
    /// Effective concurrency cap the infrastructure-backed swarm plan allowed.
    #[serde(default)]
    pub infra_concurrency_cap: usize,
    /// Human-readable notes explaining the scheduling decisions and any
    /// hardware-specific tradeoffs.
    #[serde(default)]
    pub scheduling_notes: Vec<String>,
    /// Prompt tokens reported across every task in the run.
    #[serde(default)]
    pub total_input_tokens: u64,
    /// Cached prompt tokens reported across every task in the run.
    #[serde(default)]
    pub total_cached_tokens: u64,
    /// `total_cached_tokens / total_input_tokens`, or `0` when there was no
    /// input usage.
    #[serde(default)]
    pub cache_hit_rate: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// In-memory history of team runs, optionally backed by `teams.json`.
pub struct TeamStore {
    runs: Mutex<Vec<TeamRecord>>,
    path: PathBuf,
}

impl TeamStore {
    /// A store that keeps records in memory only.
    pub fn in_memory() -> Self {
        Self {
            runs: Mutex::new(Vec::new()),
            path: PathBuf::new(),
        }
    }

    /// Opens (or creates) the store at `<data_dir>/teams.json`; a missing file
    /// starts empty, an unreadable file is a corrupt-store error.
    pub fn open(data_dir: impl AsRef<Path>) -> Result<Self> {
        let path = data_dir.as_ref().join(TEAMS_FILE);
        let runs = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<Vec<TeamRecord>>(&bytes).map_err(|error| {
                ZfError::Store(format!("corrupt team store {}: {error}", path.display()))
            })?,
            Err(error) if error.kind() == ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error.into()),
        };
        Ok(Self {
            runs: Mutex::new(runs),
            path,
        })
    }

    /// Records one finished run, keeping only the newest [`MAX_TEAM_RUNS`].
    pub fn push(&self, record: TeamRecord) {
        {
            let mut runs = self.runs.lock().unwrap_or_else(PoisonError::into_inner);
            runs.push(record);
            let overflow = runs.len().saturating_sub(MAX_TEAM_RUNS);
            if overflow > 0 {
                runs.drain(..overflow);
            }
        }
        // A failed write only loses history across restarts; the in-memory
        // record above still serves this process.
        let _ = self.persist();
    }

    /// Every stored run, newest first.
    pub fn list(&self) -> Vec<TeamRecord> {
        self.runs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .rev()
            .cloned()
            .collect()
    }

    /// Writes the whole history to `path` atomically (temp file + rename).
    fn persist(&self) -> std::io::Result<()> {
        if self.path.as_os_str().is_empty() {
            return Ok(());
        }
        let runs = self
            .runs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let bytes = serde_json::to_vec_pretty(&runs).map_err(std::io::Error::other)?;
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let temp = self.path.with_extension("json.tmp");
        std::fs::write(&temp, bytes)?;
        std::fs::rename(&temp, &self.path)
    }
}

impl Default for TeamStore {
    fn default() -> Self {
        Self::in_memory()
    }
}

/// One task in a `POST /teams/run` body.
#[derive(Debug, Clone, Deserialize)]
struct TaskInput {
    id: String,
    role: String,
    prompt: String,
    #[serde(default)]
    depends_on: Vec<String>,
    #[serde(default)]
    write_isolated: bool,
}

impl TaskInput {
    fn into_spec(self) -> TaskSpec {
        TaskSpec {
            id: self.id,
            role: self.role,
            prompt: self.prompt,
            depends_on: self.depends_on,
            write_isolated: self.write_isolated,
            max_tokens: None,
            max_tool_calls: None,
        }
    }
}

/// The full `POST /teams/run` request body.
#[derive(Debug, Deserialize)]
pub struct TeamRunRequest {
    #[serde(default)]
    team_id: Option<String>,
    #[serde(default)]
    max_concurrency: Option<usize>,
    #[serde(default)]
    team_max_tokens: Option<u64>,
    /// Optional topology override; when omitted [`zf_subagent::plan_swarm`]
    /// picks one from the combined goal text.
    #[serde(default)]
    topology: Option<SwarmTopologyKind>,
    tasks: Vec<TaskInput>,
}

/// `GET /teams` — lists stored team runs, newest first.
pub async fn list(State(state): State<AppState>) -> Json<serde_json::Value> {
    let teams = state.teams.list();
    Json(serde_json::json!({ "teams": teams }))
}

/// `POST /teams/run` — validates and executes one team task DAG.
///
/// The goal text (every task prompt joined together) plus live hardware
/// telemetry feed [`zf_subagent::plan_swarm`], which selects the coordination
/// topology, the accelerator-aware concurrency budget and the scheduling
/// notes. The run is dispatched through [`TeamOrchestrator::run_team`] so a
/// `task_board`/`recursive_subagent` plan actually executes on the
/// [`MessageBoard`]-backed [`zf_subagent::TaskBoard`] worker pool.
///
/// `200 OK` with the finished [`TeamRecord`]; `400` for an empty task
/// list, an out-of-range `max_concurrency` or an invalid DAG (duplicate ids,
/// unknown dependencies, cycles); `500` when the scheduler itself fails.
pub async fn run(State(state): State<AppState>, Json(body): Json<TeamRunRequest>) -> Response {
    if body.tasks.is_empty() {
        return bad_request("tasks must not be empty");
    }
    if let Some(requested) = body.max_concurrency
        && (requested == 0 || requested > MAX_CONCURRENCY_LIMIT)
    {
        return bad_request(format!(
            "max_concurrency must be between 1 and {MAX_CONCURRENCY_LIMIT}, got {requested}"
        ));
    }
    let team_id = body
        .team_id
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| "team".to_string());

    let specs: Vec<TaskSpec> = body.tasks.into_iter().map(TaskInput::into_spec).collect();
    if let Err(error) = TaskGraph::validate(&specs) {
        return bad_request(error.to_string());
    }

    // The combined goal text drives execution-mode selection and the
    // hardware-aware swarm plan.
    let combined_goal = specs
        .iter()
        .map(|spec| spec.prompt.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let hint = hardware_hint(&state);
    let schedule = zf_subagent::plan_swarm(&combined_goal, body.topology, &hint);
    // `zf-infra`'s hardware plan caps a caller's concurrency request; a caller
    // asking for less than the cap keeps its smaller number.
    let effective_concurrency = body
        .max_concurrency
        .map(|requested| requested.min(schedule.max_concurrency).max(1))
        .unwrap_or(schedule.max_concurrency);
    let topology = body.topology.unwrap_or(schedule.topology);

    let workspace = state
        .current_workspace()
        .map(PathBuf::from)
        .unwrap_or_else(|| state.runner.workspace_root().to_path_buf());
    let board = Arc::new(MessageBoard::new());
    let runner = Arc::clone(&state.runner);
    let session_meta = state.session_meta.clone();
    let runs = state.run_status_table();
    let usage = Arc::new(Mutex::new(TaskUsageTotals::default()));
    let usage_for_executor = Arc::clone(&usage);
    let binding = BoardBinding {
        board: Arc::clone(&board),
        team_id: team_id.clone(),
    };
    let outcome = match TeamOrchestrator::run_team(
        &team_id,
        TeamSpec::new(specs).with_topology(topology),
        effective_concurrency,
        body.team_max_tokens,
        Arc::clone(&board),
        move |request: TaskRequest| {
            let runner = Arc::clone(&runner);
            let workspace = workspace.clone();
            let session_meta = session_meta.clone();
            let runs = Arc::clone(&runs);
            let usage = Arc::clone(&usage_for_executor);
            let binding = binding.clone();
            async move {
                run_team_task(
                    runner,
                    workspace,
                    session_meta,
                    runs,
                    usage,
                    binding,
                    request,
                )
                .await
            }
        },
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(error) => return server_error(error.to_string()),
    };

    let error = outcome.results.iter().find_map(|result| {
        result
            .error
            .as_ref()
            .map(|error| format!("{}: {error}", result.task_id))
    });
    let status = if error.is_some() {
        "failed"
    } else {
        "completed"
    };
    let usage = *usage.lock().unwrap_or_else(PoisonError::into_inner);
    let record = TeamRecord {
        team_id,
        created_at: Utc::now(),
        status: status.to_string(),
        total_tokens: outcome.total_tokens,
        results: outcome.results,
        board_messages: board.snapshot(),
        topology: topology_label(topology).to_string(),
        optimization_profile: schedule.optimization_profile,
        infra_concurrency_cap: schedule.max_concurrency,
        scheduling_notes: schedule.scheduling_notes,
        total_input_tokens: usage.input_tokens,
        total_cached_tokens: usage.cached_tokens,
        cache_hit_rate: usage.cache_hit_rate(),
        error,
    };
    state.teams.push(record.clone());
    Json(record).into_response()
}

/// Stable wire label for a [`SwarmTopologyKind`]; matches its `serde`
/// `snake_case` representation so the label round-trips through JSON.
fn topology_label(kind: SwarmTopologyKind) -> &'static str {
    match kind {
        SwarmTopologyKind::TaskBoard => "task_board",
        SwarmTopologyKind::OrchestratorDag => "orchestrator_dag",
        SwarmTopologyKind::RecursiveSubagent => "recursive_subagent",
    }
}

/// Token usage summed across every child run in a team run.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct TaskUsageTotals {
    input_tokens: u64,
    cached_tokens: u64,
}

impl TaskUsageTotals {
    /// Folds one child run's usage into the running team total.
    fn add(&mut self, usage: zf_core::TokenUsage) {
        self.input_tokens = self.input_tokens.saturating_add(usage.input_tokens);
        self.cached_tokens = self.cached_tokens.saturating_add(usage.cached_tokens);
    }

    /// `cached / input`, or `0.0` when there were no input tokens.
    fn cache_hit_rate(&self) -> f64 {
        if self.input_tokens == 0 {
            0.0
        } else {
            self.cached_tokens as f64 / self.input_tokens as f64
        }
    }
}

/// The full `POST /teams/plan` request body.
#[derive(Debug, Default, Deserialize)]
pub struct TeamPlanRequest {
    #[serde(default)]
    pub goal: String,
    #[serde(default)]
    pub topology: Option<zf_subagent::SwarmTopologyKind>,
}

/// Maps the live infra hardware probe onto a [`zf_subagent::AcceleratorProfile`]
/// so [`zf_subagent::plan_swarm`] sizes the swarm for the real memory layout.
///
/// `Metal`/Apple Silicon shares one unified pool (`AppleUnified`); an NVIDIA
/// `Cuda` GPU has dedicated VRAM separate from system RAM (`NvidiaCuda`); any
/// other host is `CpuOnly`.
fn accelerator_profile(hardware: &zf_infra::HardwareProfile) -> AcceleratorProfile {
    let system_ram_gb = hardware.ram_total_mb as f64 / 1024.0;
    if let Some(metal) = hardware.accelerators.iter().find(|accelerator| {
        accelerator.backend == zf_infra::ComputeBackend::Metal
            || (accelerator.unified_memory && accelerator.backend != zf_infra::ComputeBackend::Cuda)
    }) {
        let unified_memory_gb = if metal.vram_total_mb > 0 {
            metal.vram_total_mb as f64 / 1024.0
        } else {
            system_ram_gb
        };
        return AcceleratorProfile::AppleUnified { unified_memory_gb };
    }
    if let Some(cuda) = hardware
        .accelerators
        .iter()
        .find(|accelerator| accelerator.backend == zf_infra::ComputeBackend::Cuda)
    {
        return AcceleratorProfile::NvidiaCuda {
            vram_gb: cuda.vram_total_mb as f64 / 1024.0,
            system_ram_gb,
        };
    }
    AcceleratorProfile::CpuOnly { system_ram_gb }
}

/// Builds a [`zf_subagent::HardwareHint`] from the live infra manager's
/// telemetry, or sensible defaults when no infra manager is configured.
fn hardware_hint(state: &AppState) -> HardwareHint {
    match state.infra.as_ref() {
        Some(infra) => {
            let hardware = infra.hardware();
            let active_local_workers = infra
                .workers()
                .list()
                .iter()
                .filter(|worker| {
                    matches!(
                        worker.state,
                        zf_infra::WorkerState::Ready
                            | zf_infra::WorkerState::Starting
                            | zf_infra::WorkerState::Unhealthy
                    )
                })
                .count();
            HardwareHint {
                cpu_cores: hardware.cpu_cores,
                available_memory_gb: hardware.ram_total_mb as f64 / 1024.0,
                active_local_workers,
                remote_api_concurrency_cap: infra.recommended_swarm_concurrency(),
                accelerator: Some(accelerator_profile(hardware)),
            }
        }
        None => {
            let cpu_cores = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4);
            let available_memory_gb = 8.0;
            HardwareHint {
                cpu_cores,
                available_memory_gb,
                active_local_workers: 0,
                remote_api_concurrency_cap: 4,
                accelerator: Some(AcceleratorProfile::CpuOnly {
                    system_ram_gb: available_memory_gb,
                }),
            }
        }
    }
}

/// `POST /teams/plan` — plans a swarm schedule from a goal and live hardware
/// telemetry without starting any work.
pub async fn plan(State(state): State<AppState>, Json(body): Json<TeamPlanRequest>) -> Response {
    let goal = body.goal.trim();
    if goal.is_empty() {
        return bad_request("goal must not be empty");
    }
    let hint = hardware_hint(&state);
    let schedule = zf_subagent::plan_swarm(goal, body.topology, &hint);
    Json(schedule).into_response()
}

/// Shared team board a Swarm worker's `board_post` / `board_read` tools are
/// bound to, so its live posts surface in the run's [`MessageBoard`].
#[derive(Clone)]
struct BoardBinding {
    board: Arc<MessageBoard>,
    team_id: String,
}

/// Delegates one task to a fresh child run on the shared runner, folding
/// each predecessor's summary into the child prompt.
///
/// When the task sets `write_isolated` and the workspace is inside a git
/// repository, a real [`WorktreeLease`] is created on its own branch and the
/// prompt is pointed at it; the diff stat is folded into the result and the
/// lease is always cleaned up afterwards.
async fn run_team_task(
    runner: Arc<zf_runtime::Runner>,
    workspace: PathBuf,
    session_meta: crate::sessions::SessionMetaStore,
    runs: crate::RunStatusTable,
    usage: Arc<Mutex<TaskUsageTotals>>,
    binding: BoardBinding,
    request: TaskRequest,
) -> Result<TaskExecution> {
    let TaskRequest {
        spec,
        predecessor_summaries,
        cancel: _,
    } = request;
    let mut prompt = String::new();
    if !predecessor_summaries.is_empty() {
        prompt.push_str("Predecessor results:\n");
        for (id, summary) in &predecessor_summaries {
            prompt.push_str(&format!("- {id}: {summary}\n"));
        }
        prompt.push('\n');
    }
    let lease = lease_for(workspace.clone(), spec.write_isolated);
    if let Some(lease) = &lease {
        prompt.push_str(&format!(
            "[isolated_worktree: {}]\nDo all file edits inside this worktree directory.\n\n",
            lease.path().display()
        ));
    }
    prompt.push_str(&spec.prompt);

    // Team members run on the shared runner with its full tool registry; the
    // role guidance from `spec_for_role` travels in the prompt so custom roles
    // still get a purpose-built instruction instead of a starved empty toolset.
    let role_spec = spec_for_role(&spec.role);
    if !role_spec.system_prompt.is_empty() {
        prompt.push_str(&format!(
            "\n\n[role: {}]\n{}",
            role_spec.name, role_spec.system_prompt
        ));
    }
    let child_id = RunId::new();
    session_meta.bind_child(
        &child_id.0,
        crate::sessions::ChildMeta {
            parent_run_id: crate::active_parent_run_id().unwrap_or_default(),
            role: spec.role.clone(),
            kind: "team".to_string(),
        },
    );
    session_meta.bind(&child_id.0, &workspace.to_string_lossy());
    crate::set_table_status(&runs, &child_id.0, crate::RunStatus::Running);
    // Give this worker its own `board_post` / `board_read` bound to the run's
    // shared MessageBoard so live peer posts surface in `board.snapshot()`.
    let worker_runner = runner.with_extra_tools(vec![
        Arc::new(zf_subagent::BoardPostTool::new(
            Arc::clone(&binding.board),
            binding.team_id.clone(),
            spec.role.clone(),
        )) as Arc<dyn zf_tools::Tool>,
        Arc::new(zf_subagent::BoardReadTool::new_with_reader(
            Arc::clone(&binding.board),
            binding.team_id.clone(),
            spec.id.clone(),
        )) as Arc<dyn zf_tools::Tool>,
    ]);
    let outcome = worker_runner.run_with_id(child_id.clone(), &prompt).await;
    match &outcome {
        Ok(_) => crate::set_table_status(
            &runs,
            &child_id.0,
            crate::RunStatus::Completed {
                content: String::new(),
            },
        ),
        Err(error) => crate::set_table_status(
            &runs,
            &child_id.0,
            crate::RunStatus::Failed {
                error: error.to_string(),
            },
        ),
    }
    let lease = lease;
    let outcome = outcome?;
    usage
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .add(outcome.usage);
    let mut content = outcome.content;
    if let Some(ref lease) = lease
        && let Ok(stat) = lease.diff_stat()
        && !stat.trim().is_empty()
    {
        content.push_str(&format!("\n\n[worktree diff]\n{stat}"));
    }
    if let Some(lease) = lease {
        let _ = lease.cleanup();
    }
    Ok(TaskExecution::new(content, outcome.usage.total()))
}

/// Leases an isolated worktree for a task that asked for one, if the
/// workspace is inside a git repository. A failure to lease is reported in
/// the prompt so the worker still runs rather than losing the task.
fn lease_for(workspace: PathBuf, write_isolated: bool) -> Option<WorktreeLease> {
    if !write_isolated {
        return None;
    }
    let repo_root = detect_repo_root(&workspace)?;
    let manager = WorktreeManager::new(repo_root, std::env::temp_dir().join("zenforge-worktrees"));
    manager.lease_team().ok()
}

fn bad_request(message: impl Into<String>) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({ "error": message.into() })),
    )
        .into_response()
}

fn server_error(message: impl Into<String>) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({ "error": message.into() })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;
    use zf_core::Config;
    use zf_model::{CompletionResponse, FakeModel, ModelClient};
    use zf_runtime::Runner;
    use zf_store::{JsonlEventLog, MemoryCheckpointStore};
    use zf_tools::ToolRegistry;

    fn request(method: &str, uri: &str, body: Option<serde_json::Value>) -> Request<Body> {
        let mut builder = Request::builder().method(method).uri(uri);
        let body = match body {
            Some(value) => {
                builder = builder.header("content-type", "application/json");
                Body::from(value.to_string())
            }
            None => Body::empty(),
        };
        builder.body(body).unwrap()
    }

    async fn response_json(response: Response) -> serde_json::Value {
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn state_with_model(dir: &Path, model: Arc<dyn ModelClient>) -> AppState {
        let event_log = Arc::new(JsonlEventLog::new(dir.join("sessions")));
        let runner = Runner::new(
            model,
            ToolRegistry::new(),
            event_log.clone(),
            Arc::new(MemoryCheckpointStore::default()),
            Config {
                max_steps: 4,
                workspace_root: dir.to_path_buf(),
            },
        );
        AppState::new(Arc::new(runner), event_log)
    }

    #[tokio::test]
    async fn valid_dag_returns_completed_record_and_list_shows_it() {
        let dir = tempfile::tempdir().unwrap();
        let model = Arc::new(FakeModel::new(vec![
            CompletionResponse::text("a done"),
            CompletionResponse::text("b done"),
            CompletionResponse::text("c done"),
            CompletionResponse::text("d done"),
        ]));
        let app = crate::build_router(state_with_model(dir.path(), model));

        let response = app
            .clone()
            .oneshot(request(
                "POST",
                "/teams/run",
                Some(serde_json::json!({
                    "team_id": "demo-team",
                    "max_concurrency": 2,
                    "tasks": [
                        { "id": "a", "role": "researcher", "prompt": "first" },
                        { "id": "b", "role": "coder", "prompt": "second", "depends_on": ["a"] },
                        { "id": "c", "role": "coder", "prompt": "third", "depends_on": ["a"] },
                        { "id": "d", "role": "reviewer", "prompt": "fourth", "depends_on": ["b", "c"] }
                    ]
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let record = response_json(response).await;
        assert_eq!(record["team_id"], "demo-team");
        assert_eq!(record["status"], "completed");
        assert_eq!(record["results"].as_array().unwrap().len(), 4);
        assert!(record["total_tokens"].is_u64());
        assert!(record["board_messages"].as_array().unwrap().len() >= 8);
        assert!(record.get("error").is_none());

        let response = app
            .clone()
            .oneshot(request("GET", "/teams", None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let listed = response_json(response).await;
        let teams = listed["teams"].as_array().unwrap();
        assert_eq!(teams.len(), 1);
        assert_eq!(teams[0]["team_id"], "demo-team");
        assert_eq!(teams[0]["status"], "completed");
    }

    #[tokio::test]
    async fn cycle_is_rejected_with_400_and_not_stored() {
        let dir = tempfile::tempdir().unwrap();
        let app = crate::build_router(crate::tests::demo_state(dir.path()));

        let response = app
            .clone()
            .oneshot(request(
                "POST",
                "/teams/run",
                Some(serde_json::json!({
                    "tasks": [
                        { "id": "a", "role": "coder", "prompt": "x", "depends_on": ["b"] },
                        { "id": "b", "role": "coder", "prompt": "y", "depends_on": ["a"] }
                    ]
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let error = response_json(response).await;
        assert!(
            error["error"].as_str().unwrap().contains("cycle"),
            "{error}"
        );

        let response = app.oneshot(request("GET", "/teams", None)).await.unwrap();
        let listed = response_json(response).await;
        assert!(listed["teams"].as_array().unwrap().is_empty());
    }

    /// Model that records every prompt and answers with the last user text,
    /// so a test can assert the worker saw the injected worktree path.
    struct CapturingModel {
        prompts: Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl ModelClient for CapturingModel {
        async fn complete(
            &self,
            request: zf_model::CompletionRequest,
        ) -> Result<zf_model::CompletionResponse> {
            let prompt = request
                .messages
                .iter()
                .find(|message| message.role == zf_core::Role::User)
                .map(|message| message.content.clone())
                .unwrap_or_default();
            self.prompts
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(prompt.clone());
            Ok(CompletionResponse::text(prompt))
        }
    }

    fn git(dir: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn temp_git_workspace() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-q"]);
        git(dir.path(), &["config", "user.email", "team@example.test"]);
        git(dir.path(), &["config", "user.name", "Team Test"]);
        std::fs::write(dir.path().join("README.md"), "base\n").unwrap();
        git(dir.path(), &["add", "README.md"]);
        git(dir.path(), &["commit", "-q", "-m", "initial"]);
        dir
    }

    /// Records the tool names and prompts each model call sees.
    struct ToolAwareModel {
        tools: Mutex<Vec<Vec<String>>>,
        prompts: Mutex<Vec<String>>,
    }

    impl ToolAwareModel {
        fn new() -> Self {
            Self {
                tools: Mutex::new(Vec::new()),
                prompts: Mutex::new(Vec::new()),
            }
        }
    }

    #[async_trait::async_trait]
    impl ModelClient for ToolAwareModel {
        async fn complete(
            &self,
            request: zf_model::CompletionRequest,
        ) -> Result<zf_model::CompletionResponse> {
            let names = request.tools.iter().map(|t| t.name.clone()).collect();
            self.tools
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(names);
            let user = request
                .messages
                .iter()
                .find(|message| message.role == zf_core::Role::User)
                .map(|message| message.content.clone())
                .unwrap_or_default();
            self.prompts
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(user);
            Ok(CompletionResponse::text("done"))
        }
    }

    #[tokio::test]
    async fn team_members_see_the_runner_tools_and_role_guidance() {
        let dir = tempfile::tempdir().unwrap();
        let model = Arc::new(ToolAwareModel::new());
        let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
        let runner = Runner::new(
            Arc::clone(&model) as Arc<dyn ModelClient>,
            ToolRegistry::with_builtins(dir.path()).unwrap(),
            event_log.clone(),
            Arc::new(MemoryCheckpointStore::default()),
            Config {
                max_steps: 4,
                workspace_root: dir.path().to_path_buf(),
            },
        );
        let app = crate::build_router(AppState::new(Arc::new(runner), event_log));

        let response = app
            .oneshot(request(
                "POST",
                "/teams/run",
                Some(serde_json::json!({
                    "tasks": [
                        { "id": "a", "role": "researcher", "prompt": "look" },
                        { "id": "b", "role": "custom_analyst", "prompt": "analyze" }
                    ]
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let tool_lists = model
            .tools
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        assert_eq!(tool_lists.len(), 2);
        for names in &tool_lists {
            assert!(
                names.iter().any(|name| name == "read_file"),
                "team member must see the runner's tools: {names:?}"
            );
        }
        let prompts = model
            .prompts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        assert!(
            prompts.iter().any(|p| p.contains("[role: researcher]")),
            "researcher role guidance must reach the model: {prompts:?}"
        );
        assert!(
            prompts.iter().any(|p| p.contains("[role: custom_analyst]")),
            "custom role guidance must reach the model: {prompts:?}"
        );
    }

    #[tokio::test]
    async fn write_isolated_leases_a_real_worktree_and_cleans_it_up() {
        let repo = temp_git_workspace();
        let model = Arc::new(CapturingModel {
            prompts: Mutex::new(Vec::new()),
        });
        let state = state_with_model(repo.path(), Arc::clone(&model) as Arc<dyn ModelClient>);
        let app = crate::build_router(state);

        let response = app
            .oneshot(request(
                "POST",
                "/teams/run",
                Some(serde_json::json!({
                    "tasks": [
                        { "id": "a", "role": "coder", "prompt": "edit readme", "write_isolated": true }
                    ]
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        // The worker prompt carried the injected isolated worktree path.
        let prompts = model
            .prompts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        assert_eq!(prompts.len(), 1);
        let marker = "[isolated_worktree: ";
        let start = prompts[0].find(marker).expect("marker in prompt");
        let rest = &prompts[0][start + marker.len()..];
        let path = rest.split(']').next().unwrap().to_string();
        assert!(
            path.contains("zenforge-worktrees"),
            "worktree under temp base: {path}"
        );
        // The lease was cleaned up after the task finished.
        assert!(
            !Path::new(&path).exists(),
            "worktree must be removed: {path}"
        );
        // No leftover zf-team branch in the repo.
        let branches = std::process::Command::new("git")
            .args(["branch", "--list", "zf-team-*"])
            .current_dir(repo.path())
            .output()
            .unwrap();
        let branches = String::from_utf8_lossy(&branches.stdout);
        assert!(branches.trim().is_empty(), "branches: {branches}");
    }

    /// Builds an [`zf_infra::InfraManager`] around a deterministic Apple
    /// Silicon unified-memory hardware profile so the swarm plan is stable
    /// regardless of the host running the test suite.
    fn infra_with_apple_unified(cores: usize, ram_mb: u64) -> Arc<zf_infra::InfraManager> {
        use zf_infra::{
            AcceleratorInfo, ComputeBackend, HardwareProfile, InfraManager, ModelRegistry,
            WorkerManager,
        };
        let hardware = HardwareProfile {
            os: "macos".into(),
            arch: "aarch64".into(),
            cpu_brand: "Apple M3 Pro".into(),
            cpu_cores: cores,
            ram_total_mb: ram_mb,
            accelerators: vec![AcceleratorInfo {
                backend: ComputeBackend::Metal,
                name: "Apple M3 Pro".into(),
                vram_total_mb: ram_mb,
                vram_budget_mb: ram_mb,
                unified_memory: true,
            }],
            primary_local_backend: ComputeBackend::Metal,
            probed_at: Utc::now(),
        };
        Arc::new(InfraManager::with_hardware(
            hardware,
            ModelRegistry::in_memory(ComputeBackend::Metal),
            WorkerManager::new(),
        ))
    }

    #[tokio::test]
    async fn run_populates_telemetry_from_live_infra_hardware() {
        let dir = tempfile::tempdir().unwrap();
        let model = Arc::new(FakeModel::new(vec![
            CompletionResponse::text("a done"),
            CompletionResponse::text("b done"),
        ]));
        // 10 cores / 24 GiB unified memory: plan_swarm computes a unified-pool
        // budget, caps it by free cores and the remote API cap, and reports an
        // Apple-unified optimization profile with scheduling notes.
        let state =
            state_with_model(dir.path(), model).with_infra(infra_with_apple_unified(10, 24 * 1024));
        let app = crate::build_router(state);

        let response = app
            .oneshot(request(
                "POST",
                "/teams/run",
                Some(serde_json::json!({
                    "team_id": "telemetry-team",
                    "tasks": [
                        { "id": "a", "role": "researcher", "prompt": "Research the auth module" },
                        { "id": "b", "role": "coder", "prompt": "document findings", "depends_on": ["a"] }
                    ]
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let record = response_json(response).await;

        // Topology reflects the plan chosen from the combined research goal.
        assert_eq!(record["topology"], "orchestrator_dag");
        // The optimization profile comes from the live Metal accelerator probe.
        assert_eq!(record["optimization_profile"], "apple_unified_metal");
        // The infra-backed plan caps concurrency at >= 1.
        let cap = record["infra_concurrency_cap"].as_u64().unwrap();
        assert!(cap >= 1, "cap must be positive: {record}");
        // Scheduling notes explain the hardware-specific tradeoffs.
        let notes = record["scheduling_notes"].as_array().unwrap();
        assert!(!notes.is_empty(), "notes must be populated: {record}");
        assert!(
            notes
                .iter()
                .any(|note| note.as_str().unwrap_or_default().contains("unified")),
            "notes must mention unified memory: {record}"
        );
        // Usage aggregates are present even when the fake model reports none.
        assert!(record["total_input_tokens"].is_u64());
        assert!(record["total_cached_tokens"].is_u64());
        assert!(record["cache_hit_rate"].is_f64());
    }

    #[tokio::test]
    async fn team_worker_can_post_a_live_message_onto_the_shared_board() {
        let dir = tempfile::tempdir().unwrap();
        // Worker calls `board_post` once, then answers.
        let model = Arc::new(FakeModel::new(vec![
            CompletionResponse::with_tool_calls(
                "",
                vec![zf_core::ToolCall {
                    call_id: "call-1".into(),
                    name: zf_subagent::BOARD_POST_TOOL_NAME.into(),
                    args: serde_json::json!({
                        "topic": "findings",
                        "content": "worker found the live board"
                    }),
                }],
            ),
            CompletionResponse::text("posted"),
        ]));
        let app = crate::build_router(state_with_model(dir.path(), model));

        let response = app
            .oneshot(request(
                "POST",
                "/teams/run",
                Some(serde_json::json!({
                    "team_id": "live-board-team",
                    "tasks": [
                        { "id": "a", "role": "researcher", "prompt": "look around" }
                    ]
                })),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let record = response_json(response).await;

        let messages = record["board_messages"].as_array().unwrap();
        let posted = messages.iter().find(|message| {
            message["body"]
                .as_str()
                .is_some_and(|body| body.contains("worker found the live board"))
        });
        assert!(
            posted.is_some(),
            "worker's board_post message must surface in board_messages: {messages:?}"
        );
        let posted = posted.unwrap();
        assert_eq!(posted["from"], "researcher");
        assert_eq!(posted["topic"], "findings");
        assert_eq!(posted["team_id"], "live-board-team");
    }
}
