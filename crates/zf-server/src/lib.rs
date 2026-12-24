//! HTTP/SSE server for the Zenforge runtime.
//!
//! `POST /runs` starts a run in the background and answers `202 Accepted`
//! with its `run_id`; pass `?wait=true` to keep the old synchronous shape
//! (`200` with the finished content). `GET /runs/{run_id}` reports the
//! server's in-memory status and `GET /runs/{run_id}/events` streams the
//! run's events as server-sent events.
//!
//! The SSE endpoint tails `events.jsonl` on disk instead of subscribing to
//! the runner's in-process broadcast channel: the broadcast exists only
//! inside one process, so a subscriber that reconnects, arrives after a
//! restart, or lands on another replica of a multi-instance deployment could
//! never see a run's past or live events through it. The JSONL file is the
//! durable source of truth every replica shares, and tailing it keeps the
//! stream correct regardless of which process drove the run.

use std::collections::HashMap;
use std::convert::Infallible;
use std::io::SeekFrom;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::Stream;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use zf_approval::{ApprovalBroker, Approver, Decision as ApprovalDecision};
use zf_core::{Event as RunEvent, EventRecord, RunId};
use zf_goals::GoalStore;
use zf_jobs::JobManager;
use zf_memory::FileStore as MemoryFileStore;
use zf_memory::Store as MemoryStoreTrait;
use zf_runtime::Runner;
use zf_schedule::File as ScheduleFile;
use zf_store::{CheckpointStore, JsonlEventLog, LocalArtifactStore, MemoryCheckpointStore};
use zf_wire::StreamCursor;

pub mod artifacts;
pub mod auth;
pub mod bots;
pub mod bots_natural;
pub mod bots_routine;
pub mod bots_tool;
pub mod bots_watch;
pub mod computer_use;
pub mod cycling_model;
pub mod images;
pub mod infra_api;
pub mod mcp_api;
pub mod memory_profile;
pub mod memory_tools;
pub mod model_config;
pub mod prompt_builder;
mod qr;
pub mod relay;
pub mod runtime_config;
pub mod sessions;
pub mod skills_api;
pub mod teams;
pub mod voice;
pub mod web_config;
mod webui;
pub mod ws_mux;
pub mod zenpilot_setup;

pub use auth::DeviceStore;
pub use cycling_model::CyclingFakeModel;
pub use images::ImageInput;
pub use model_config::{
    ModelConfig, ModelConfigManager, ModelProfile, OPENCODE_BASE_URL, OPENCODE_MODEL, ProviderKind,
    ReasoningEffort, StoredConfig,
};
pub use runtime_config::{
    ApprovalMode, DEFAULT_AUTO_COMPACTION_THRESHOLD, MemoryPolicy, RuntimeConfig,
    RuntimeConfigManager, SandboxMode,
};
pub use web_config::WebConfigManager;

/// How often the SSE endpoint checks `events.jsonl` for newly appended bytes.
const POLL_INTERVAL: Duration = Duration::from_millis(30);
/// How long the SSE endpoint stays quiet before sending a comment keep-alive.
const KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(15);
/// Buffer between the tailing task and the response body.
const EVENT_CHANNEL_CAPACITY: usize = 64;

tokio::task_local! {
    /// Run id of the parent conversation whose task currently drives
    /// `Runner`. `SubagentOrchestrator`'s spawn hook reads it (via
    /// [`active_parent_run_id`]) so every `task` / `team_run` child is linked
    /// to the conversation that spawned it, even when the tool runs on a
    /// detached task inside the runtime.
    pub static ACTIVE_PARENT_RUN_ID: String;
}

/// The parent run id of the current task, when this server task completed its
/// setup and is driving a conversation; `None` in detached contexts.
pub fn active_parent_run_id() -> Option<String> {
    ACTIVE_PARENT_RUN_ID
        .try_with(String::clone)
        .ok()
        .filter(|parent| !parent.is_empty())
}

/// Runs `future` with `parent_run_id` bound as the active parent so child
/// spawns inside it are linked to that conversation.
pub async fn with_active_parent<F: std::future::Future>(
    parent_run_id: String,
    future: F,
) -> F::Output {
    ACTIVE_PARENT_RUN_ID.scope(parent_run_id, future).await
}

/// Builds the `SubagentOrchestrator` child-spawned hook: every child run
/// spawned while a parent conversation is active is persisted as a child of
/// that parent (`parent_run_id`, `role`, `kind`) and inherits the parent's
/// workspace binding so its new conversation stays grouped with the parent.
pub fn child_spawned_hook(
    session_meta: &sessions::SessionMetaStore,
    workspace: Option<&str>,
) -> zf_subagent::ChildSpawnedHook {
    let session_meta = session_meta.clone();
    let workspace = workspace.map(str::to_string);
    Arc::new(move |child_run_id, role, kind| {
        record_child_spawned(
            &session_meta,
            workspace.as_deref(),
            child_run_id,
            role,
            kind,
        );
    })
}

/// Builds the `SubagentOrchestrator` child-spawned and child-finished hooks
/// backed by the shared `runs` status table [`AppState`] reads: a spawned
/// child is recorded as [`RunStatus::Running`] while it drives and moved to
/// [`RunStatus::Completed`] / [`RunStatus::Failed`] when it returns, so
/// `GET /runs/{parent}/subagents` reports a live child as `running` instead of
/// mistaking its non-terminal checkpoint for an `interrupted` zombie.
pub fn child_status_hooks(
    session_meta: &sessions::SessionMetaStore,
    workspace: Option<&str>,
    runs: &RunStatusTable,
) -> (
    zf_subagent::ChildSpawnedHook,
    zf_subagent::ChildFinishedHook,
) {
    let session_meta = session_meta.clone();
    let workspace = workspace.map(str::to_string);
    let spawn_runs = Arc::clone(runs);
    let spawned: zf_subagent::ChildSpawnedHook = Arc::new(move |child_run_id, role, kind| {
        record_child_spawned(
            &session_meta,
            workspace.as_deref(),
            child_run_id,
            role,
            kind,
        );
        set_table_status(&spawn_runs, child_run_id, RunStatus::Running);
    });
    let finish_runs = Arc::clone(runs);
    let finished: zf_subagent::ChildFinishedHook = Arc::new(move |child_run_id, succeeded| {
        let status = if succeeded {
            RunStatus::Completed {
                content: String::new(),
            }
        } else {
            RunStatus::Failed {
                error: String::new(),
            }
        };
        set_table_status(&finish_runs, child_run_id, status);
    });
    (spawned, finished)
}

/// Persists the parent/workspace linkage of a freshly spawned child run.
fn record_child_spawned(
    session_meta: &sessions::SessionMetaStore,
    workspace: Option<&str>,
    child_run_id: &str,
    role: &str,
    kind: &str,
) {
    let parent = active_parent_run_id().unwrap_or_default();
    session_meta.bind_child(
        child_run_id,
        sessions::ChildMeta {
            parent_run_id: parent,
            role: role.to_string(),
            kind: kind.to_string(),
        },
    );
    if let Some(workspace) = workspace {
        session_meta.bind(child_run_id, workspace);
    }
}

/// Records `status` for `run_id` in a shared run-status table.
pub(crate) fn set_table_status(table: &RunStatusTable, run_id: &str, status: RunStatus) {
    table
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(run_id.to_string(), status);
}

/// Lifecycle state of a run as tracked by this server process.
///
/// The registry is only an in-memory convenience for `GET /runs/{run_id}`;
/// the JSONL event log on disk remains the durable record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunStatus {
    Running,
    Completed { content: String },
    Failed { error: String },
}

/// Shared in-memory table of run statuses held by [`AppState`] and the child
/// subagent hooks.
pub type RunStatusTable = Arc<Mutex<HashMap<String, RunStatus>>>;

impl RunStatus {
    /// Wire name used in status responses.
    pub fn label(&self) -> &'static str {
        match self {
            RunStatus::Running => "running",
            RunStatus::Completed { .. } => "completed",
            RunStatus::Failed { .. } => "failed",
        }
    }
}

/// Shared server state: one runner, the event log it writes to, and the
/// in-memory status of every run this process has started.
#[derive(Clone)]
pub struct AppState {
    pub runner: Arc<Runner>,
    pub event_log: Arc<JsonlEventLog>,
    /// The broker runs consult for approval. Present when the server was
    /// wired with gates; `None` keeps the older construction path (tests,
    /// embedded callers) working.
    pub approvals: Option<Arc<ApprovalBroker>>,
    /// Background runs are handed to this manager when it is present, which
    /// makes them observable through `GET /jobs`.
    pub jobs: Option<Arc<JobManager>>,
    /// Paired devices and pairing codes backing the auth gate and
    /// `/pairing/*` + `/devices` routes.
    pub devices: DeviceStore,
    /// When `true`, every non-exempt request needs a valid device token even
    /// from loopback; `--require-auth` turns this on.
    pub require_auth: bool,
    /// Backing store for the goal endpoints; `None` answers `404`.
    pub goals: Option<Arc<dyn GoalStore>>,
    /// Durable schedules backing `/schedules`; `None` answers `404`.
    pub schedules: Option<Arc<Mutex<ScheduleFile>>>,
    /// Durable memories backing `/memories`; `None` answers `404`.
    pub memories: Option<Arc<MemoryFileStore>>,
    /// Autonomous owner-profile memory manager backing `/memories/profile`;
    /// `None` answers `404`.
    pub memory_profile: Option<Arc<memory_profile::MemoryProfileManager>>,
    /// Runtime model-configuration manager backing `/config/model`; `None`
    /// answers `404` and the model stays fixed at startup.
    pub model_config: Option<ModelConfigManager>,
    /// Durable checkpoint store backing `/runs` and `/runs/{id}/history`.
    /// The default in-memory store keeps the construction path unchanged.
    pub checkpoints: Arc<dyn CheckpointStore>,
    /// Runtime workspace/sandbox/approval configuration backing
    /// `/config/runtime`; `None` answers `404`.
    pub runtime_config: Option<runtime_config::RuntimeConfigManager>,
    /// Web retrieval configuration backing `/config/web`; `None` answers
    /// `404`.
    pub web_config: Option<web_config::WebConfigManager>,
    /// Outbound relay configuration backing `/config/relay`; `None` answers
    /// `404`.
    pub relay: Option<Arc<relay::RelayManager>>,
    /// Local artifact store backing `/artifacts`; `None` answers `404`.
    pub artifacts: Option<Arc<LocalArtifactStore>>,
    /// Bot/personal-agent supervisor backing `/bots`; `None` answers `404`.
    pub bots: Option<Arc<bots::BotSupervisor>>,
    /// Durable watcher fingerprints backing `POST /bots/{id}/watchers/check`
    /// and the background watcher loop; defaults to an in-memory store.
    pub watchers: Option<bots_watch::WatcherStateStore>,
    /// Desktop computer-use kill switch backing `/computer/*` and the
    /// `desktop_screenshot` / `desktop_action` tools; defaults to disabled.
    pub computer_use: Arc<computer_use::ComputerUseController>,
    /// Computer Use 2.0 kernel backing `/computer/capabilities`,
    /// `/computer/config` and the `desktop_vla_task` tool; `None` answers
    /// `404` on the capability/config routes.
    pub computer_vla: Option<Arc<computer_use::VlaRuntime>>,
    /// AI infrastructure facade (hardware probe, model registry, managed
    /// workers, capability router) backing `/infra/*`; `None` answers `503`
    /// on those routes.
    pub infra: Option<Arc<zf_infra::InfraManager>>,
    /// Data directory skills live under (`<data_dir>/skills`) for `/skills`;
    /// defaults to the process working directory.
    pub(crate) data_dir: PathBuf,
    /// Durable MCP server list backing `/mcp/servers`; `open` in `main.rs`
    /// loads `<data_dir>/mcp-servers.json`.
    pub mcp_servers: mcp_api::McpServerStore,
    /// Recent team DAG runs backing `GET /teams` and `POST /teams/run`; the
    /// default in-memory store keeps `/teams` working unconfigured.
    pub teams: Arc<teams::TeamStore>,
    /// Durable `run_id -> workspace_root` bindings grouping `GET /runs` by
    /// workspace. The default in-memory store keeps `/runs` working
    /// unconfigured.
    pub(crate) session_meta: sessions::SessionMetaStore,
    /// Optional built UI directory: when it contains `index.html`,
    /// `GET /` and `GET /assets/{*path}` are served from it instead of the
    /// embedded console.
    pub ui_dir: Option<PathBuf>,
    runs: RunStatusTable,
}

impl AppState {
    pub fn new(runner: Arc<Runner>, event_log: Arc<JsonlEventLog>) -> Self {
        Self::with_services(runner, event_log, None, None, None)
    }

    /// Builds state whose approval endpoints talk to `approvals`.
    pub fn with_approvals(
        runner: Arc<Runner>,
        event_log: Arc<JsonlEventLog>,
        approvals: Option<Arc<ApprovalBroker>>,
    ) -> Self {
        Self::with_services(runner, event_log, approvals, None, None)
    }

    /// Builds state with every optional service a deployment can wire up.
    ///
    /// `jobs` makes background runs observable as managed jobs; `goals`
    /// backs `POST /goals` and its read endpoints. Either may be `None`, in
    /// which case the corresponding endpoints answer `404`.
    pub fn with_services(
        runner: Arc<Runner>,
        event_log: Arc<JsonlEventLog>,
        approvals: Option<Arc<ApprovalBroker>>,
        jobs: Option<Arc<JobManager>>,
        goals: Option<Arc<dyn GoalStore>>,
    ) -> Self {
        Self {
            runner,
            event_log,
            approvals,
            jobs,
            devices: DeviceStore::in_memory(),
            require_auth: false,
            goals,
            schedules: None,
            memories: None,
            memory_profile: None,
            model_config: None,
            checkpoints: Arc::new(MemoryCheckpointStore::default()),
            runtime_config: None,
            web_config: None,
            relay: None,
            artifacts: None,
            bots: None,
            watchers: None,
            computer_use: Arc::new(computer_use::ComputerUseController::new(false)),
            computer_vla: None,
            infra: None,
            data_dir: PathBuf::from("."),
            mcp_servers: mcp_api::McpServerStore::in_memory(),
            teams: Arc::new(teams::TeamStore::in_memory()),
            session_meta: sessions::SessionMetaStore::in_memory(),
            ui_dir: None,
            runs: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Wires the durable checkpoint store behind `/runs` and
    /// `/runs/{id}/history`.
    pub fn with_checkpoints(mut self, checkpoints: Arc<dyn CheckpointStore>) -> Self {
        self.checkpoints = checkpoints;
        self
    }

    /// Wires the durable device/pairing store behind the auth gate and the
    /// `/pairing/*` + `/devices` routes.
    pub fn with_devices(mut self, devices: DeviceStore) -> Self {
        self.devices = devices;
        self
    }

    /// Requires a valid device token on every non-exempt request, including
    /// loopback ones.
    pub fn with_auth(mut self, require_auth: bool) -> Self {
        self.require_auth = require_auth;
        self
    }

    /// Wires the runtime configuration manager behind `/config/runtime`.
    pub fn with_runtime_config(
        mut self,
        runtime_config: runtime_config::RuntimeConfigManager,
    ) -> Self {
        self.runtime_config = Some(runtime_config);
        self
    }

    /// Wires the durable session-workspace bindings behind `GET /runs`.
    pub fn with_session_meta(mut self, session_meta: sessions::SessionMetaStore) -> Self {
        self.session_meta = session_meta;
        self
    }

    /// Wires the durable schedule store behind `/schedules`.
    pub fn with_schedules(mut self, schedules: Arc<Mutex<ScheduleFile>>) -> Self {
        self.schedules = Some(schedules);
        self
    }

    /// Wires the durable memory store behind `/memories`.
    pub fn with_memories(mut self, memories: Arc<MemoryFileStore>) -> Self {
        self.memories = Some(memories);
        self
    }

    /// Wires the autonomous owner-profile memory manager behind
    /// `/memories/profile`.
    pub fn with_memory_profile(
        mut self,
        memory_profile: Arc<memory_profile::MemoryProfileManager>,
    ) -> Self {
        self.memory_profile = Some(memory_profile);
        self
    }

    /// Returns the owner-profile memory manager when one is wired in.
    pub fn memory_profile(&self) -> Option<&Arc<memory_profile::MemoryProfileManager>> {
        self.memory_profile.as_ref()
    }

    /// Wires the runtime model-configuration manager behind `/config/model`.
    pub fn with_model_config(mut self, model_config: ModelConfigManager) -> Self {
        self.model_config = Some(model_config);
        self
    }

    /// Wires the web retrieval configuration manager behind `/config/web`.
    pub fn with_web_config(mut self, web_config: web_config::WebConfigManager) -> Self {
        self.web_config = Some(web_config);
        self
    }

    /// Wires the outbound relay manager behind `/config/relay`.
    pub fn with_relay(mut self, relay: Arc<relay::RelayManager>) -> Self {
        self.relay = Some(relay);
        self
    }

    /// Returns the relay manager when one is wired in.
    pub fn relay(&self) -> Option<&Arc<relay::RelayManager>> {
        self.relay.as_ref()
    }

    /// Wires the local artifact store behind `/artifacts`.
    pub fn with_artifacts(mut self, artifacts: Arc<LocalArtifactStore>) -> Self {
        self.artifacts = Some(artifacts);
        self
    }

    /// Wires the bot/personal-agent supervisor behind `/bots`.
    pub fn with_bots(mut self, bots: Arc<bots::BotSupervisor>) -> Self {
        self.bots = Some(bots);
        self
    }

    /// Wires the durable watcher fingerprint store behind
    /// `POST /bots/{id}/watchers/check`.
    pub fn with_watchers(mut self, watchers: bots_watch::WatcherStateStore) -> Self {
        self.watchers = Some(watchers);
        self
    }

    /// Wires the desktop computer-use kill switch behind `/computer/*` and
    /// the `desktop_screenshot` / `desktop_action` tools.
    pub fn with_computer_use(
        mut self,
        computer_use: Arc<computer_use::ComputerUseController>,
    ) -> Self {
        self.computer_use = computer_use;
        self
    }

    /// Wires the Computer Use 2.0 kernel behind `/computer/capabilities`,
    /// `/computer/config` and the `desktop_vla_task` tool.
    pub fn with_computer_vla(mut self, computer_vla: Arc<computer_use::VlaRuntime>) -> Self {
        self.computer_vla = Some(computer_vla);
        self
    }

    /// Wires the AI infrastructure facade behind `/infra/*`.
    pub fn with_infra(mut self, infra: Arc<zf_infra::InfraManager>) -> Self {
        self.infra = Some(infra);
        self
    }

    /// Wires the team run store behind `/teams` and `/teams/run`.
    pub fn with_teams(mut self, teams: Arc<teams::TeamStore>) -> Self {
        self.teams = teams;
        self
    }

    /// Wires the durable MCP server store behind `/mcp/servers`.
    pub fn with_mcp_servers(mut self, mcp_servers: mcp_api::McpServerStore) -> Self {
        self.mcp_servers = mcp_servers;
        self
    }

    /// Sets the data directory `GET /skills` scans for user skills
    /// (`<data_dir>/skills`).
    pub fn with_data_dir(mut self, data_dir: impl Into<PathBuf>) -> Self {
        self.data_dir = data_dir.into();
        self
    }

    /// Serves a built UI directory (`index.html` and `assets/`) from `GET /`
    /// and `GET /assets/{*path}` instead of the embedded console.
    pub fn with_ui_dir(mut self, ui_dir: impl Into<PathBuf>) -> Self {
        self.ui_dir = Some(ui_dir.into());
        self
    }

    /// Sets the built UI directory only when one was detected.
    pub fn with_optional_ui_dir(mut self, ui_dir: Option<PathBuf>) -> Self {
        self.ui_dir = ui_dir;
        self
    }

    /// Shares an existing run-status table: the child subagent hooks record
    /// their child runs here so `GET /runs/{id}/subagents` sees a live child
    /// as `running` instead of `interrupted`.
    pub fn with_runs(mut self, runs: RunStatusTable) -> Self {
        self.runs = runs;
        self
    }

    /// The shared in-memory run-status table, for wiring child hooks.
    pub fn run_status_table(&self) -> RunStatusTable {
        Arc::clone(&self.runs)
    }

    /// Returns the tracked status of `run_id`, if this process started it.
    pub fn run_status(&self, run_id: &str) -> Option<RunStatus> {
        self.runs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(run_id)
            .cloned()
    }

    fn set_run_status(&self, run_id: String, status: RunStatus) {
        self.runs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(run_id, status);
    }

    /// Drops the tracked status of `run_id`, returning `true` when it existed.
    fn remove_run_status(&self, run_id: &str) -> bool {
        self.runs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(run_id)
            .is_some()
    }

    /// Records `status` for a run driven outside the HTTP handler path (the
    /// `call_bot` handoff tool).
    pub(crate) fn mark_run_status(&self, run_id: String, status: RunStatus) {
        self.set_run_status(run_id, status);
    }

    /// The workspace new runs belong to: the live runtime configuration's
    /// `workspace_root`, or `None` when the server is unconfigured.
    pub(crate) fn current_workspace(&self) -> Option<String> {
        self.runtime_config
            .as_ref()
            .map(|manager| manager.snapshot().workspace_root)
    }

    /// Records the workspace a new conversation was started in, once.
    pub(crate) fn bind_run_workspace(&self, run_id: &str) {
        if let Some(workspace) = self.current_workspace() {
            self.session_meta.bind(run_id, &workspace);
        }
    }

    /// Snapshot of every run this process knows, for merging into `GET /runs`.
    pub(crate) fn listed_runs(&self) -> Vec<(String, RunStatus)> {
        self.runs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(run_id, status)| (run_id.clone(), status.clone()))
            .collect()
    }
}

/// Builds the axum router for the given state.
pub fn build_router(state: AppState) -> Router {
    let router = Router::new()
        .route("/", get(index))
        .route("/assets/{*path}", get(ui_asset))
        .route("/health", get(health))
        .route("/runs", post(create_run).get(sessions::list))
        .route("/runs/{run_id}", get(get_run).delete(sessions::delete_run))
        .route("/runs/{run_id}/history", get(sessions::history))
        .route("/runs/{run_id}/subagents", get(sessions::subagents))
        .route("/runs/{run_id}/compact", post(sessions::compact))
        .route(
            "/runs/{run_id}/save-as-bot",
            post(bots_routine::save_run_as_bot),
        )
        .route("/runs/{run_id}/messages", post(continue_run_endpoint))
        .route("/runs/{run_id}/events", get(run_events))
        .route("/runs/{run_id}/cancel", post(cancel_run))
        .route("/runs/{run_id}/steer", post(steer_run))
        .route("/approvals", get(list_approvals))
        .route("/approvals/{approval_id}", post(resolve_approval))
        .route("/jobs", get(list_jobs))
        .route("/jobs/{job_id}", get(get_job))
        .route("/goals", post(create_goal).get(list_goals))
        .route("/goals/{goal_id}", get(get_goal))
        .route("/schedules", get(list_schedules).post(create_schedule))
        .route("/memories", get(list_memories).post(create_memory))
        .route(
            "/memories/profile",
            get(memory_profile::get_profile)
                .post(memory_profile::update_profile)
                .delete(memory_profile::delete_profile),
        )
        .route(
            "/memories/profile/analyze",
            post(memory_profile::analyze_profile),
        )
        .route(
            "/memories/{memory_id}",
            axum::routing::delete(delete_memory),
        )
        .route(
            "/config/model",
            get(model_config::get_config).post(model_config::set_config),
        )
        .route("/config/model/test", post(model_config::test_config))
        .route(
            "/config/runtime",
            get(runtime_config::get_runtime_config).post(runtime_config::set_runtime_config),
        )
        .route("/workspaces/browse", get(runtime_config::browse_workspaces))
        .route("/workspace/diff", get(runtime_config::get_workspace_diff))
        .route(
            "/config/web",
            get(web_config::get_web_config).post(web_config::set_web_config),
        )
        .route("/config/web/test", post(web_config::test_web_config))
        .route(
            "/config/relay",
            get(relay::get_relay_config).post(relay::update_relay_config),
        )
        .route(
            "/artifacts",
            post(artifacts::upload_artifact)
                .get(artifacts::list_artifacts)
                .layer(axum::extract::DefaultBodyLimit::max(
                    artifacts::UPLOAD_BODY_LIMIT,
                )),
        )
        .route("/artifacts/{id}", get(artifacts::get_artifact))
        .route("/artifacts/{id}/meta", get(artifacts::get_artifact_meta))
        .route("/computer/status", get(computer_use::status))
        .route("/computer/kill", post(computer_use::kill))
        .route("/computer/resume", post(computer_use::resume))
        .route("/computer/screenshot", post(computer_use::screenshot))
        .route("/computer/capabilities", get(computer_use::capabilities))
        .route(
            "/computer/config",
            get(computer_use::get_config).post(computer_use::set_config),
        )
        .route("/computer/session", get(computer_use::session_status))
        .route("/computer/session/start", post(computer_use::session_start))
        .route("/computer/session/steer", post(computer_use::session_steer))
        .route("/computer/session/stop", post(computer_use::session_stop))
        .route("/infra/status", get(infra_api::status))
        .route(
            "/infra/models",
            get(infra_api::list_models).post(infra_api::create_model),
        )
        .route(
            "/infra/models/{id}",
            axum::routing::delete(infra_api::delete_model),
        )
        .route("/infra/workers/{id}/start", post(infra_api::start_worker))
        .route("/infra/workers/{id}/stop", post(infra_api::stop_worker))
        .route("/infra/workers/{id}/logs", get(infra_api::worker_logs))
        .route("/infra/route", post(infra_api::route))
        .route("/infra/zenpilot/setup", get(zenpilot_setup::status))
        .route("/infra/zenpilot/install", post(zenpilot_setup::install))
        .route("/infra/zenpilot/dismiss", post(zenpilot_setup::dismiss))
        .route("/voice/status", get(voice::status))
        .route(
            "/voice/transcribe",
            post(voice::transcribe).layer(axum::extract::DefaultBodyLimit::max(
                voice::TRANSCRIBE_BODY_LIMIT,
            )),
        )
        .route("/teams", get(teams::list))
        .route("/teams/run", post(teams::run))
        .route("/teams/plan", post(teams::plan))
        .route(
            "/skills",
            get(skills_api::list_skills).post(skills_api::create_skill),
        )
        .route("/skills/optimize", post(skills_api::optimize_skill))
        .route("/skills/replay", get(skills_api::replay_skill))
        .route("/skills/candidates", get(skills_api::get_skill_candidates))
        .route(
            "/skills/candidates/{slug}/promote",
            post(skills_api::promote_skill_candidate),
        )
        .route(
            "/skills/{name}",
            axum::routing::delete(skills_api::delete_skill),
        )
        .route(
            "/mcp/servers",
            get(mcp_api::list_servers).post(mcp_api::create_server),
        )
        .route(
            "/mcp/servers/{id}",
            axum::routing::delete(mcp_api::delete_server),
        )
        .route("/mcp/import", post(mcp_api::import_mcp))
        .route("/mcp/registry", get(mcp_api::mcp_registry))
        .route("/ws", get(ws_mux::handle))
        .route("/api/remote.mux", get(ws_mux::handle))
        .merge(bots::router());
    let router = auth::layer(state.clone(), router);
    let router = router.layer(axum::middleware::from_fn(dev_cors));
    router.with_state(state)
}

/// Origins allowed by the localhost dev CORS policy: a `vite dev` server on
/// the default port talking to `zf-server` cross-origin.
const DEV_CORS_ORIGINS: &[&str] = &["http://localhost:5173", "http://127.0.0.1:5173"];

/// Origin header value for CORS responses: the echoed request origin when it
/// is a known localhost dev origin, `*` for requests without an `Origin`.
fn cors_allow_origin(headers: &HeaderMap) -> Option<&'static str> {
    let origin = headers
        .get(axum::http::header::ORIGIN)
        .and_then(|value| value.to_str().ok());
    match origin {
        Some(origin) => DEV_CORS_ORIGINS
            .iter()
            .copied()
            .find(|allowed| *allowed == origin),
        None => Some("*"),
    }
}

/// Lightweight CORS middleware for local development: answers `OPTIONS`
/// preflights and tags every other response with the allow headers when the
/// request comes from a known `vite dev` origin (or carries no origin).
async fn dev_cors(request: axum::extract::Request, next: axum::middleware::Next) -> Response {
    use axum::http::Method;

    let Some(allowed) = cors_allow_origin(request.headers()) else {
        return next.run(request).await;
    };
    let is_preflight = request.method() == Method::OPTIONS;

    let mut response = if is_preflight {
        Response::default()
    } else {
        next.run(request).await
    };
    let headers = response.headers_mut();
    headers.insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
        axum::http::HeaderValue::from_static(allowed),
    );
    headers.insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_METHODS,
        axum::http::HeaderValue::from_static("GET, POST, PUT, PATCH, DELETE, OPTIONS"),
    );
    headers.insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_HEADERS,
        axum::http::HeaderValue::from_static("authorization, content-type, last-event-id"),
    );
    headers.insert(
        axum::http::header::ACCESS_CONTROL_MAX_AGE,
        axum::http::HeaderValue::from_static("600"),
    );
    if is_preflight {
        *response.status_mut() = StatusCode::NO_CONTENT;
    }
    response
}

fn has_ui_dir(state: &AppState) -> Option<&PathBuf> {
    state
        .ui_dir
        .as_ref()
        .filter(|dir| dir.join("index.html").is_file())
}

/// Resolves `relative` under `root`, rejecting `..` traversal and symlinks or
/// paths that escape `root`. Returns `None` when the file does not exist.
fn safe_ui_file(root: &Path, relative: &str) -> Option<PathBuf> {
    if relative.is_empty()
        || relative.starts_with('/')
        || relative.starts_with('\\')
        || relative
            .split(['/', '\\'])
            .any(|part| part == ".." || part == ".")
    {
        return None;
    }
    let canonical_root = std::fs::canonicalize(root).ok()?;
    let candidate = std::fs::canonicalize(canonical_root.join(relative)).ok()?;
    if !candidate.starts_with(&canonical_root) || !candidate.is_file() {
        return None;
    }
    Some(candidate)
}

/// MIME type for a UI asset path, defaulting to octet-stream for unknown
/// extensions.
fn ui_content_type(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("html") => "text/html; charset=utf-8",
        Some("js") | Some("mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("json") => "application/json",
        Some("wasm") => "application/wasm",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        Some("map") => "application/json",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// Reads `file` into a response with its MIME type.
fn file_response(file: &Path) -> Response {
    match std::fs::read(file) {
        Ok(bytes) => (
            [
                (axum::http::header::CONTENT_TYPE, ui_content_type(file)),
                (axum::http::header::CACHE_CONTROL, "no-cache"),
            ],
            bytes,
        )
            .into_response(),
        Err(_) => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

/// `GET /`: serves `<ui_dir>/index.html` when a UI dir is configured, else
/// the embedded console.
async fn index(State(state): State<AppState>) -> Response {
    if let Some(dir) = has_ui_dir(&state)
        && let Some(file) = safe_ui_file(dir, "index.html")
    {
        return file_response(&file);
    }
    webui::index().await.into_response()
}

/// `GET /assets/{*path}`: serves static assets from `<ui_dir>/assets/`.
async fn ui_asset(State(state): State<AppState>, UrlPath(path): UrlPath<String>) -> Response {
    let Some(dir) = has_ui_dir(&state) else {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    };
    let Some(file) = safe_ui_file(dir, &format!("assets/{path}")) else {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    };
    file_response(&file)
}

/// Serves the HTTP API on `addr` until the process is stopped.
pub async fn serve(state: AppState, addr: SocketAddr) -> std::io::Result<()> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(
        listener,
        build_router(state).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
}

async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "ok": true }))
}

fn bad_request(message: impl Into<String>) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({ "error": message.into() })),
    )
        .into_response()
}

#[derive(Deserialize)]
struct CreateRunRequest {
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    images: Vec<ImageInput>,
}

#[derive(Deserialize)]
struct CreateRunParams {
    #[serde(default)]
    wait: bool,
}

#[derive(Serialize)]
struct CreateRunResponse {
    run_id: String,
    content: String,
}

/// Starts one prompt. By default the run is registered as `Running`, driven
/// on a background task, and the `run_id` is returned immediately with
/// `202 Accepted`; `?wait=true` drives it inside the request and returns the
/// finished `200` outcome instead.
async fn create_run(
    State(state): State<AppState>,
    Query(params): Query<CreateRunParams>,
    Json(body): Json<CreateRunRequest>,
) -> Response {
    let images = images::resolve(&state, body.images, None);
    let Some(prompt) = images::finalize_prompt(&body.prompt, &images) else {
        return bad_request("prompt or images is required");
    };
    let prompt = apply_skill_replay_hint(&state.data_dir, prompt);
    if params.wait {
        return match state
            .runner
            .run_with_id_with_images(RunId::new(), &prompt, images)
            .await
        {
            Ok(outcome) => {
                state.bind_run_workspace(&outcome.run_id.0);
                state.set_run_status(
                    outcome.run_id.0.clone(),
                    RunStatus::Completed {
                        content: outcome.content.clone(),
                    },
                );
                spawn_skill_candidate_distill(&state, &outcome.run_id.0);
                Json(CreateRunResponse {
                    run_id: outcome.run_id.0,
                    content: outcome.content,
                })
                .into_response()
            }
            Err(error) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": error.to_string() })),
            )
                .into_response(),
        };
    }

    let run_id = RunId::new();
    state.bind_run_workspace(&run_id.0);
    state.set_run_status(run_id.0.clone(), RunStatus::Running);
    // Register the run's cancellation token before the `202` goes out. A
    // cancel that lands between the response and the spawned driver then hits
    // the very token the driver later observes, instead of a run that has not
    // registered yet and would silently ignore it.
    let registration = state.runner.pre_register(&run_id);
    let name = run_id.0.clone();

    if let Some(jobs) = state.jobs.clone() {
        let drive_state = state.clone();
        let parent = name.clone();
        let drive_images = images.clone();
        let job_id = jobs.submit(&name, async move {
            let _registration = registration;
            with_active_parent(parent, drive_run(drive_state, run_id, prompt, drive_images)).await
        });
        return (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({ "run_id": name, "job_id": job_id.as_str() })),
        )
            .into_response();
    }

    let spawning_state = state.clone();
    let parent = name.clone();
    tokio::spawn(async move {
        let _registration = registration;
        let _ = with_active_parent(parent, drive_run(spawning_state, run_id, prompt, images)).await;
    });
    (
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "run_id": name })),
    )
        .into_response()
}

/// Appends a new user message to an existing run and drives the next turn
/// using the checkpointed multi-turn conversation history.
async fn continue_run_endpoint(
    State(state): State<AppState>,
    UrlPath(run_id): UrlPath<String>,
    Query(params): Query<CreateRunParams>,
    Json(body): Json<CreateRunRequest>,
) -> Response {
    let id = RunId(run_id.clone());
    // History from before workspace bindings existed joins the current
    // workspace on its next message; a known conversation keeps its own.
    state.bind_run_workspace(&run_id);
    let images = images::resolve(&state, body.images, Some(&run_id));
    let Some(prompt) = images::finalize_prompt(&body.prompt, &images) else {
        return bad_request("prompt or images is required");
    };
    if params.wait {
        return match state
            .runner
            .continue_run_with_images(&id, &prompt, images)
            .await
        {
            Ok(outcome) => {
                state.set_run_status(
                    outcome.run_id.0.clone(),
                    RunStatus::Completed {
                        content: outcome.content.clone(),
                    },
                );
                spawn_skill_candidate_distill(&state, &outcome.run_id.0);
                Json(CreateRunResponse {
                    run_id: outcome.run_id.0,
                    content: outcome.content,
                })
                .into_response()
            }
            Err(error) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": error.to_string() })),
            )
                .into_response(),
        };
    }

    state.set_run_status(run_id.clone(), RunStatus::Running);
    let registration = state.runner.pre_register(&id);
    let spawning_state = state.clone();
    let spawned_id = id.clone();
    let parent = run_id.clone();
    let drive = async move {
        let _registration = registration;
        with_active_parent(parent, async {
            match spawning_state
                .runner
                .continue_run_with_images(&spawned_id, &prompt, images)
                .await
            {
                Ok(outcome) => {
                    spawning_state.set_run_status(
                        spawned_id.0.clone(),
                        RunStatus::Completed {
                            content: outcome.content.clone(),
                        },
                    );
                    spawn_skill_candidate_distill(&spawning_state, &spawned_id.0);
                    Ok(outcome.content)
                }
                Err(error) => {
                    let error = error.to_string();
                    spawning_state.set_run_status(
                        spawned_id.0,
                        RunStatus::Failed {
                            error: error.clone(),
                        },
                    );
                    Err(error)
                }
            }
        })
        .await
    };
    if let Some(jobs) = state.jobs.as_ref() {
        let job_id = jobs.submit("run", drive);
        return (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({ "run_id": run_id, "job_id": job_id })),
        )
            .into_response();
    }
    tokio::spawn(async move {
        let _ = drive.await;
    });
    (
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "run_id": run_id })),
    )
        .into_response()
}

/// Drives one already-registered run to completion and records its terminal
/// status in the shared table.
///
/// Returns the final content on success and the error message on failure, so
/// a job manager can mirror the same outcome into its own record.
/// Prepends a one-line dynamic replay hint to `prompt` when an installed skill
/// matches it, leaving the prompt unchanged otherwise.
///
/// The hint rides on the run prompt, never the static system prompt, so the
/// cacheable system prefix stays byte-identical across turns and Prompt
/// Caching is not disturbed.
fn apply_skill_replay_hint(data_dir: &std::path::Path, prompt: String) -> String {
    match skills_api::replay_hint_for_prompt(data_dir, &prompt) {
        Some(matched) => format!(
            "[Skill replay match: '{}' — read its SKILL.md if relevant before reinventing steps]\n\n{prompt}",
            matched.name
        ),
        None => prompt,
    }
}

/// Spawns a best-effort background distillation of a successfully completed
/// run into a reusable skill candidate under `<data_dir>/skills/.candidates`.
///
/// Runs on its own task and ignores failures so it never blocks or alters the
/// user-visible outcome of the request that just finished.
fn spawn_skill_candidate_distill(state: &AppState, run_id: &str) {
    let data_dir = state.data_dir.clone();
    let event_log = Arc::clone(&state.event_log);
    let run_id = run_id.to_string();
    tokio::spawn(async move {
        let _ = tokio::task::spawn_blocking(move || {
            skills_api::record_completed_run_candidate(&data_dir, &event_log, &run_id);
        })
        .await;
    });
}

async fn drive_run(
    state: AppState,
    run_id: RunId,
    prompt: String,
    images: Vec<zf_core::ImageAttachment>,
) -> std::result::Result<String, String> {
    match state
        .runner
        .run_with_id_with_images(run_id.clone(), &prompt, images)
        .await
    {
        Ok(outcome) => {
            state.set_run_status(
                run_id.0.clone(),
                RunStatus::Completed {
                    content: outcome.content.clone(),
                },
            );
            spawn_skill_candidate_distill(&state, &run_id.0);
            Ok(outcome.content)
        }
        Err(error) => {
            let error = error.to_string();
            state.set_run_status(
                run_id.0,
                RunStatus::Failed {
                    error: error.clone(),
                },
            );
            Err(error)
        }
    }
}

#[derive(Serialize)]
struct RunStatusResponse {
    run_id: String,
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

/// Reports the tracked status of one run, or `404` when this process did not
/// start it.
async fn get_run(State(state): State<AppState>, UrlPath(run_id): UrlPath<String>) -> Response {
    match state.run_status(&run_id) {
        Some(RunStatus::Running) => Json(RunStatusResponse {
            run_id,
            status: RunStatus::Running.label(),
            content: None,
            error: None,
        })
        .into_response(),
        Some(RunStatus::Completed { content }) => Json(RunStatusResponse {
            run_id,
            status: "completed",
            content: Some(content),
            error: None,
        })
        .into_response(),
        Some(RunStatus::Failed { error }) => Json(RunStatusResponse {
            run_id,
            status: "failed",
            content: None,
            error: Some(error),
        })
        .into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "unknown run" })),
        )
            .into_response(),
    }
}

/// Streams a run's persisted events as server-sent events.
///
/// Every record is sent as `event: <type>` plus its JSON body under `data:`
/// with an empty line terminating the frame. The endpoint tails the run's
/// `events.jsonl` file incrementally: the first round replays everything from
/// byte 0, and each later poll only reads bytes appended since the previous
/// offset, so the cost of a long stream stays linear in the number of new
/// events rather than re-reading and re-parsing the whole file. After
/// `run_completed`/`run_failed`/`run_cancelled` and one quiet poll interval
/// the stream ends; 15 seconds of silence produce a comment keep-alive frame
/// instead of terminating, so long-running runs are never cut off.
///
/// Resumption: every frame carries `id: <seq>`, so a browser `EventSource`
/// reconnecting after a drop sends the last id back as `Last-Event-ID`. The
/// handler also accepts `?after_seq=N` for clients that cannot set headers.
/// Either way a [`StreamCursor`] skips every record at or below the resume
/// point, so a reconnecting client never sees an event twice. A malformed
/// `Last-Event-ID` is answered with `400` rather than silently replaying.
async fn run_events(
    State(state): State<AppState>,
    UrlPath(run_id): UrlPath<String>,
    headers: HeaderMap,
    Query(params): Query<EventsParams>,
) -> Response {
    let header = headers
        .get("last-event-id")
        .and_then(|value| value.to_str().ok());
    let cursor = match StreamCursor::resolve(header, params.after_seq) {
        Ok(cursor) => cursor,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": error.to_string() })),
            )
                .into_response();
        }
    };
    Sse::new(event_stream(state.event_log, RunId(run_id), cursor)).into_response()
}

#[derive(Deserialize)]
struct EventsParams {
    #[serde(default)]
    after_seq: Option<u64>,
}

fn event_stream(
    event_log: Arc<JsonlEventLog>,
    run_id: RunId,
    mut cursor: StreamCursor,
) -> impl Stream<Item = Result<Event, Infallible>> {
    let (tx, rx) = mpsc::channel(EVENT_CHANNEL_CAPACITY);
    tokio::spawn(async move {
        let path = event_log.events_path(&run_id);
        let mut offset: u64 = 0;
        let mut partial: Vec<u8> = Vec::new();
        let mut terminal_seen = false;
        let mut last_frame = Instant::now();
        loop {
            let mut fresh_bytes = false;
            if let Ok(bytes) = read_from(&path, offset).await
                && !bytes.is_empty()
            {
                fresh_bytes = true;
                offset += bytes.len() as u64;
                partial.extend_from_slice(&bytes);
                while let Some(newline) = partial.iter().position(|byte| *byte == b'\n') {
                    let line: Vec<u8> = partial.drain(..=newline).collect();
                    let line = String::from_utf8_lossy(&line[..line.len() - 1]);
                    if line.trim().is_empty() {
                        continue;
                    }
                    let Ok(record) = serde_json::from_str::<EventRecord>(&line) else {
                        continue;
                    };
                    let terminal = matches!(
                        record.event,
                        RunEvent::RunCompleted { .. }
                            | RunEvent::RunFailed { .. }
                            | RunEvent::RunCancelled { .. }
                    );
                    // Already-consumed positions (reconnect from a cursor or
                    // a late subscriber that started past them) are skipped.
                    if !cursor.wants(record.seq) {
                        continue;
                    }
                    cursor.observe(record.seq);
                    let event = Event::default()
                        .id(record.seq.to_string())
                        .event(record.event.type_name())
                        .data(serde_json::to_string(&record).expect("event record serializes"));
                    if tx.send(Ok(event)).await.is_err() {
                        return; // client hung up
                    }
                    terminal_seen |= terminal;
                }
                last_frame = Instant::now();
            }
            // End one quiet poll interval after the terminal event, so bytes
            // appended concurrently with it are still delivered.
            if terminal_seen && !fresh_bytes {
                return;
            }
            if last_frame.elapsed() >= KEEP_ALIVE_INTERVAL {
                if tx
                    .send(Ok(Event::default().comment("keep-alive")))
                    .await
                    .is_err()
                {
                    return;
                }
                last_frame = Instant::now();
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    });
    ReceiverStream::new(rx)
}

/// Reads the bytes appended to `path` after `offset`.
///
/// A missing file is reported as an error; the caller treats it as "nothing
/// written yet" and keeps polling, because the run may not have started
/// writing when the subscriber connects.
pub(crate) async fn read_from(path: &Path, offset: u64) -> std::io::Result<Vec<u8>> {
    let mut file = tokio::fs::File::open(path).await?;
    file.seek(SeekFrom::Start(offset)).await?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).await?;
    Ok(bytes)
}

/// Cancels the in-flight run `run_id`.
///
/// `202 Accepted` when this process is running it, `404` otherwise. The
/// cancellation interrupts the model call, tool execution or approval wait in
/// flight and records a `run_cancelled` event plus a failed checkpoint.
async fn cancel_run(State(state): State<AppState>, UrlPath(run_id): UrlPath<String>) -> Response {
    if state.run_status(&run_id).is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": format!("unknown run `{run_id}`") })),
        )
            .into_response();
    }
    state.runner.cancel_run(&RunId(run_id));
    (
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "ok": true })),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
struct SteerRequest {
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

/// Injects a mid-run human-in-the-loop steering message into an active run.
///
/// `202 Accepted` when the run is actively executing and the message was
/// queued for the next step boundary; `409 Conflict` when the run has already
/// finished so callers can fall back to starting a normal follow-up turn.
async fn steer_run(
    State(state): State<AppState>,
    UrlPath(run_id): UrlPath<String>,
    Json(body): Json<SteerRequest>,
) -> Response {
    let text = body
        .prompt
        .or(body.message)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let Some(text) = text else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "missing non-empty `prompt` or `message`" })),
        )
            .into_response();
    };
    if state.run_status(&run_id).is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": format!("unknown run `{run_id}`") })),
        )
            .into_response();
    }
    // A steering message also reaches an in-flight ComputerUseSession so a
    // running desktop session follows the operator's direction.
    let session_steered = state
        .computer_vla
        .as_ref()
        .is_some_and(|vla| vla.steer_active_session(&text));
    if state.runner.steer_run(&RunId(run_id.clone()), text) || session_steered {
        (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({
                "ok": true,
                "steered": true,
                "run_id": run_id,
                "session_steered": session_steered,
            })),
        )
            .into_response()
    } else {
        (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "ok": false,
                "steered": false,
                "error": "run is not currently active"
            })),
        )
            .into_response()
    }
}

/// Lists every background job this process has started, oldest first.
async fn list_jobs(State(state): State<AppState>) -> Response {
    let Some(jobs) = state.jobs.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "jobs are not configured" })),
        )
            .into_response();
    };
    Json(serde_json::json!({ "jobs": jobs.list() })).into_response()
}

/// Reports one job's record, or `404` when no job carries that id.
async fn get_job(State(state): State<AppState>, UrlPath(job_id): UrlPath<String>) -> Response {
    let Some(jobs) = state.jobs.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "jobs are not configured" })),
        )
            .into_response();
    };
    match jobs
        .list()
        .into_iter()
        .find(|record| record.id.as_str() == job_id)
    {
        Some(record) => Json(record).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": format!("unknown job `{job_id}`") })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct CreateGoalRequest {
    objective: String,
}

/// Creates one active goal from `{"objective": "..."}`.
///
/// `201 Created` with the new goal's `id` and `status`; `404` when no goal
/// store is configured, and `400` when the objective is blank.
async fn create_goal(
    State(state): State<AppState>,
    Json(body): Json<CreateGoalRequest>,
) -> Response {
    let Some(goals) = state.goals.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "goals are not configured" })),
        )
            .into_response();
    };
    match goals.create(&body.objective).await {
        Ok(goal) => (
            StatusCode::CREATED,
            Json(serde_json::json!({ "id": goal.id, "status": goal.status })),
        )
            .into_response(),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": error.to_string() })),
        )
            .into_response(),
    }
}

/// Lists every known goal, oldest first.
async fn list_goals(State(state): State<AppState>) -> Response {
    let Some(goals) = state.goals.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "goals are not configured" })),
        )
            .into_response();
    };
    match goals.list().await {
        Ok(goals) => Json(serde_json::json!({ "goals": goals })).into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": error.to_string() })),
        )
            .into_response(),
    }
}

/// Reports one goal's latest snapshot, or `404` for an unknown id.
async fn get_goal(State(state): State<AppState>, UrlPath(goal_id): UrlPath<String>) -> Response {
    let Some(goals) = state.goals.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "goals are not configured" })),
        )
            .into_response();
    };
    let id = zf_goals::GoalId(goal_id.clone());
    match goals.get(&id).await {
        Ok(Some(goal)) => Json(goal).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": format!("unknown goal `{goal_id}`") })),
        )
            .into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": error.to_string() })),
        )
            .into_response(),
    }
}

/// Lists the approval requests currently waiting for a decision.
async fn list_approvals(State(state): State<AppState>) -> Json<serde_json::Value> {
    let approvals = state
        .approvals
        .as_ref()
        .map(|broker| broker.pending())
        .unwrap_or_default();
    Json(serde_json::json!({ "approvals": approvals }))
}

#[derive(Deserialize)]
struct ResolveApprovalRequest {
    #[serde(flatten)]
    decision: ApprovalDecision,
}

/// Resolves one pending approval on behalf of the operator.
///
/// Body shape follows the `Decision` enum: `{"decision":"approved"}`,
/// `{"decision":"approved_for_session"}` or
/// `{"decision":"denied","reason":"..."}`.
async fn resolve_approval(
    State(state): State<AppState>,
    UrlPath(approval_id): UrlPath<String>,
    Json(body): Json<ResolveApprovalRequest>,
) -> Response {
    let Some(broker) = state.approvals.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "approvals are not configured" })),
        )
            .into_response();
    };
    match broker.resolve(&approval_id, body.decision, Approver::User) {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(error) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": error.to_string() })),
        )
            .into_response(),
    }
}

/// Lists every stored schedule, soonest first.
async fn list_schedules(State(state): State<AppState>) -> Response {
    let Some(schedules) = state.schedules.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "schedules are not configured" })),
        )
            .into_response();
    };
    let entries = schedules
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .list();
    Json(serde_json::json!({ "schedules": entries })).into_response()
}

#[derive(Deserialize)]
struct CreateScheduleRequest {
    spec: String,
    task: String,
    #[serde(default)]
    workspace: String,
}

/// Creates one schedule from `{"spec": "every 1h", "task": "..."}`.
///
/// `201 Created` with the stored entry (id, next run time); `400` when the spec
/// or task is invalid, `404` when no schedule store is configured.
async fn create_schedule(
    State(state): State<AppState>,
    Json(body): Json<CreateScheduleRequest>,
) -> Response {
    let Some(schedules) = state.schedules.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "schedules are not configured" })),
        )
            .into_response();
    };
    let entry = zf_schedule::Entry {
        workspace: body.workspace,
        ..zf_schedule::Entry::new(body.spec, body.task)
    };
    let result = schedules
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .add(entry, chrono::Utc::now());
    match result {
        Ok(entry) => (StatusCode::CREATED, Json(entry)).into_response(),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": error.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct ListMemoriesParams {
    #[serde(default)]
    scope: String,
    #[serde(default)]
    project: String,
    #[serde(default, alias = "q")]
    query: Option<String>,
}

/// Lists the memories visible to a project, optionally filtered by a
/// case-insensitive substring of `query`.
///
/// `?scope=project&project=<name>&query=<text>`; the scope defaults to `user`.
/// `?scope=all` returns every user memory plus every project memory (scoped
/// to `project` when given, or to the current workspace root otherwise).
async fn list_memories(
    State(state): State<AppState>,
    Query(params): Query<ListMemoriesParams>,
) -> Response {
    let Some(memories) = state.memories.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "memories are not configured" })),
        )
            .into_response();
    };
    let entries = if params.scope.trim().eq_ignore_ascii_case("all") {
        let project = if params.project.trim().is_empty() {
            state.current_workspace().unwrap_or_default()
        } else {
            params.project.clone()
        };
        let mut all = match memories.list(zf_memory::Scope::User, "").await {
            Ok(entries) => entries,
            Err(error) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": error.to_string() })),
                )
                    .into_response();
            }
        };
        let mut projects = match memories.list(zf_memory::Scope::Project, &project).await {
            Ok(entries) => entries,
            Err(error) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": error.to_string() })),
                )
                    .into_response();
            }
        };
        projects.retain(|entry| entry.scope == zf_memory::Scope::Project);
        all.extend(projects);
        all
    } else {
        let scope = match zf_memory::parse_scope(&params.scope) {
            Ok(scope) => scope,
            Err(error) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": error.to_string() })),
                )
                    .into_response();
            }
        };
        let project = if scope == zf_memory::Scope::Project && params.project.trim().is_empty() {
            state.current_workspace().unwrap_or_default()
        } else {
            params.project.clone()
        };
        match memories.list(scope, &project).await {
            Ok(entries) => entries,
            Err(error) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": error.to_string() })),
                )
                    .into_response();
            }
        }
    };
    let needle = params
        .query
        .as_deref()
        .map(|query| query.trim().to_lowercase())
        .filter(|query| !query.is_empty());
    let filtered: Vec<zf_memory::Entry> = match needle {
        None => entries,
        Some(needle) => entries
            .into_iter()
            .filter(|entry| {
                entry.text.to_lowercase().contains(&needle)
                    || entry
                        .tags
                        .iter()
                        .any(|tag| tag.to_lowercase().contains(&needle))
            })
            .collect(),
    };
    Json(serde_json::json!({ "memories": filtered })).into_response()
}

/// `DELETE /memories/{id}`: removes one stored memory and refreshes the
/// summary. `200 { "deleted": true, "id": ... }` or `404` when absent.
async fn delete_memory(
    State(state): State<AppState>,
    UrlPath(memory_id): UrlPath<String>,
) -> Response {
    let Some(memories) = state.memories.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "memories are not configured" })),
        )
            .into_response();
    };
    match memories.delete(&memory_id).await {
        Ok(true) => Json(serde_json::json!({
            "deleted": true,
            "id": memory_id,
        }))
        .into_response(),
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": format!("unknown memory `{memory_id}`") })),
        )
            .into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": error.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct CreateMemoryRequest {
    text: String,
    #[serde(default)]
    scope: String,
    #[serde(default)]
    project: String,
    #[serde(default)]
    tags: Vec<String>,
}

/// Appends one memory from `{"text": "...", "scope": "user"}`.
///
/// `201 Created` with the stored entry; `400` for an unknown scope or a blank
/// text, `404` when no memory store is configured.
async fn create_memory(
    State(state): State<AppState>,
    Json(body): Json<CreateMemoryRequest>,
) -> Response {
    let Some(memories) = state.memories.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "memories are not configured" })),
        )
            .into_response();
    };
    if body.text.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "memory text is required" })),
        )
            .into_response();
    }
    let scope = match zf_memory::parse_scope(&body.scope) {
        Ok(scope) => scope,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": error.to_string() })),
            )
                .into_response();
        }
    };
    let project = if scope == zf_memory::Scope::Project && body.project.trim().is_empty() {
        state.current_workspace().unwrap_or_default()
    } else {
        body.project
    };
    let entry = zf_memory::Entry {
        id: zf_memory::id(scope, &project, &body.text),
        tags: body.tags,
        project,
        ..zf_memory::Entry::new(scope, body.text)
    };
    match memories.save_deduped(entry.clone()).await {
        Ok((id, false)) => {
            Json(serde_json::json!({ "memory": entry, "id": id, "inserted": false }))
                .into_response()
        }
        Ok((id, true)) => (
            StatusCode::CREATED,
            Json(serde_json::json!({ "memory": entry, "id": id })),
        )
            .into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": error.to_string() })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod replay_hint_tests {
    use super::apply_skill_replay_hint;

    #[test]
    fn injects_hint_for_matching_skill_and_leaves_others_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let skill_dir = dir.path().join("skills/bank-reconcile");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: bank-reconcile\ndescription: Reconcile bank statements\n---\nBody.\n",
        )
        .unwrap();

        // A prompt that matches the installed skill gets a one-line replay hint
        // prepended above the unchanged original prompt.
        let matched = apply_skill_replay_hint(
            dir.path(),
            "reconcile bank statements for last month".to_string(),
        );
        assert!(
            matched.starts_with("[Skill replay match: 'bank-reconcile'"),
            "{matched}"
        );
        assert!(
            matched.ends_with("reconcile bank statements for last month"),
            "original prompt must remain intact: {matched}"
        );
        assert!(matched.contains("SKILL.md"), "{matched}");

        // A non-matching prompt is returned byte-for-byte unchanged.
        let untouched = "unrelated zebra query".to_string();
        assert_eq!(
            apply_skill_replay_hint(dir.path(), untouched.clone()),
            untouched
        );

        // An empty data dir (no skills installed) also leaves the prompt alone.
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(
            apply_skill_replay_hint(empty.path(), untouched.clone()),
            untouched
        );
    }
}
