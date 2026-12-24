use std::sync::Arc;

use zf_core::{Config, Result, ZfError};
use zf_model::ModelClient;
use zf_runtime::Runner;
use zf_store::{CheckpointStore, EventLog};
use zf_tools::{SharedToolCache, ToolRegistry};

use crate::board::{BoardPostTool, BoardReadTool, MessageBoard};
use crate::task_tool::TaskTool;
use crate::topology::RecursiveDepthGuard;
use crate::types::{SubagentResult, SubagentTask};

/// Builds a registry containing only the tools named in `allowed`.
///
/// Names missing from `base` are skipped: a spec may narrow the base registry,
/// never widen it. Duplicate names are harmless.
pub fn filter_tools(base: &ToolRegistry, allowed: &[String]) -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    for name in allowed {
        if let Some(tool) = base.get(name) {
            registry.register(tool);
        }
    }
    registry
}

/// Failure to collect a spawned subagent run.
#[derive(Debug, thiserror::Error)]
enum TaskJoinError {
    /// The child task panicked or the runtime shut down before it finished.
    #[error("subagent task failed to join: {0}")]
    Join(#[from] tokio::task::JoinError),
}

/// Callback invoked by [`SubagentOrchestrator`] once a child run has been
/// allocated and bound to its pre-created run id, before the child drives.
pub type ChildSpawnedHook = Arc<dyn Fn(&str, &str, &str) + Send + Sync>;

/// Callback invoked by [`SubagentOrchestrator`] once a child run returns,
/// receiving `(child_run_id, succeeded)`; `succeeded` is `false` when the
/// child run failed or its task could not be joined.
pub type ChildFinishedHook = Arc<dyn Fn(&str, bool) + Send + Sync>;

/// Runs [`SubagentTask`]s, each in a fresh [`Runner`] with its own tool
/// registry filtered down to the spec's `allowed_tools`.
///
/// Every task gets an independent run: a fresh [`zf_core::RunId`], its own
/// event-log directory, and its own checkpoint. Nothing is shared between
/// sibling runs except the immutable handles held here.
pub struct SubagentOrchestrator {
    model: Arc<dyn ModelClient>,
    event_log: Arc<dyn EventLog>,
    checkpoints: Arc<dyn CheckpointStore>,
    base_tools: Arc<ToolRegistry>,
    config: Config,
    on_child_spawned: Option<ChildSpawnedHook>,
    on_child_finished: Option<ChildFinishedHook>,
    child_kind: Option<String>,
    /// Depth a task dispatched through this orchestrator sits at. The root
    /// orchestrator is depth 0; each nested `task` tool dispatches one level
    /// deeper, and `spawn_depth + 1 <= max_recursive_depth` decides whether a
    /// child receives its own `task` tool.
    current_depth: usize,
    /// How many nested `task` delegation levels are allowed below the root.
    max_recursive_depth: usize,
    /// Shared team message board attached to child workers, if any. When set,
    /// every child's registry gains `board_post` (tagged with the child's role
    /// as sender) and `board_read` bound to `board_team_id`.
    message_board: Option<(Arc<MessageBoard>, String)>,
    /// Shared tool-result cache handed to every child runner so concurrent
    /// Swarm workers deduplicate identical read-only tool calls.
    shared_tool_cache: Arc<SharedToolCache>,
}

impl SubagentOrchestrator {
    pub fn new(
        model: Arc<dyn ModelClient>,
        event_log: Arc<dyn EventLog>,
        checkpoints: Arc<dyn CheckpointStore>,
        base_tools: Arc<ToolRegistry>,
        config: Config,
    ) -> Self {
        Self {
            model,
            event_log,
            checkpoints,
            base_tools,
            config,
            on_child_spawned: None,
            on_child_finished: None,
            child_kind: None,
            current_depth: 0,
            max_recursive_depth: 0,
            message_board: None,
            shared_tool_cache: Arc::new(SharedToolCache::new()),
        }
    }

    /// Replaces the shared tool-result cache handed to spawned children.
    ///
    /// Sharing one [`SharedToolCache`] across orchestrators (or across a team
    /// and its nested subagents) lets concurrent workers deduplicate identical
    /// read-only tool calls.
    pub fn with_shared_tool_cache(mut self, cache: Arc<SharedToolCache>) -> Self {
        self.shared_tool_cache = cache;
        self
    }

    /// The shared tool-result cache this orchestrator hands to children.
    pub fn shared_tool_cache(&self) -> Arc<SharedToolCache> {
        Arc::clone(&self.shared_tool_cache)
    }

    /// Enables recursive subagent delegation up to `max_depth` levels below
    /// the orchestrator.
    ///
    /// With `max_depth = 0` (the default) a child's registry never contains a
    /// `task` tool, preserving single-level delegation. With `max_depth = 1` a
    /// level-0 child may spawn a level-1 subagent; that level-1 subagent
    /// receives no further `task` tool. In general the task at `spawn_depth`
    /// gets a `task` tool iff `spawn_depth < max_depth`.
    pub fn with_max_depth(mut self, max_depth: usize) -> Self {
        self.max_recursive_depth = max_depth;
        self
    }

    /// The configured recursion depth limit.
    pub fn max_depth(&self) -> usize {
        self.max_recursive_depth
    }

    /// `spawn_depth` recorded for tasks dispatched through this orchestrator.
    pub fn current_depth(&self) -> usize {
        self.current_depth
    }

    /// Installs a callback fired for every child run the orchestrator starts,
    /// receiving `(child_run_id, role, kind)` where `kind` is `"subagent"` or
    /// `"team"`. The server uses it to link children to the active parent run.
    pub fn with_child_spawned_hook(mut self, hook: ChildSpawnedHook) -> Self {
        self.on_child_spawned = Some(hook);
        self
    }

    /// Installs a callback fired once every child run returns, receiving
    /// `(child_run_id, succeeded)`. The server uses it to move the child out
    /// of its in-memory `running` status.
    pub fn with_child_finished_hook(mut self, hook: ChildFinishedHook) -> Self {
        self.on_child_finished = Some(hook);
        self
    }

    /// Tags this orchestrator with the delegation kind its children report to
    /// the spawn hook when their task does not override it.
    pub fn with_child_kind(mut self, kind: &str) -> Self {
        self.child_kind = Some(kind.to_string());
        self
    }

    /// Attaches a shared team [`MessageBoard`] so every child run this
    /// orchestrator spawns receives `board_post` (tagged with the child's
    /// role as sender) and `board_read` bound to `team_id`.
    ///
    /// Attaching the board is what makes live peer coordination real: a Swarm
    /// worker can publish a note with `board_post` and a concurrent sibling
    /// reading `board_read` sees it through the same shared board.
    pub fn with_message_board(
        mut self,
        board: Arc<MessageBoard>,
        team_id: impl Into<String>,
    ) -> Self {
        self.message_board = Some((board, team_id.into()));
        self
    }

    fn notify_child_spawned(&self, run_id: &zf_core::RunId, task: &SubagentTask) {
        if let Some(hook) = &self.on_child_spawned {
            let kind = task
                .kind
                .as_deref()
                .or(self.child_kind.as_deref())
                .unwrap_or("subagent");
            hook(&run_id.0, &task.spec.name, kind);
        }
    }

    fn notify_child_finished(&self, run_id: &zf_core::RunId, succeeded: bool) {
        if let Some(hook) = &self.on_child_finished {
            hook(&run_id.0, succeeded);
        }
    }

    /// Builds the runner for one child task. The child's registry is the
    /// allowed subset of the base tools, plus a nested `task` tool when the
    /// child has recursion budget left, plus the shared board tools when a
    /// message board is attached.
    fn runner_for(&self, task: &SubagentTask) -> Runner {
        let mut allowed = task.spec.allowed_tools.clone();
        let mut base = ToolRegistry::new();
        if let Some((board, team_id)) = &self.message_board {
            for name in self.base_tools.names() {
                if let Some(tool) = self.base_tools.get(name) {
                    base.register(tool);
                }
            }
            let post: Arc<dyn zf_tools::Tool> = Arc::new(BoardPostTool::new(
                Arc::clone(board),
                team_id.clone(),
                task.spec.name.clone(),
            ));
            let read: Arc<dyn zf_tools::Tool> = Arc::new(BoardReadTool::new_with_reader(
                Arc::clone(board),
                team_id.clone(),
                task.spec.name.clone(),
            ));
            for tool in [post, read] {
                let name = tool.name().to_string();
                if !allowed.contains(&name) {
                    allowed.push(name);
                }
                base.register(tool);
            }
        } else {
            for name in self.base_tools.names() {
                if let Some(tool) = self.base_tools.get(name) {
                    base.register(tool);
                }
            }
        }
        let mut tools = filter_tools(&base, &allowed);
        if let Some(child_tool) = self.child_task_tool(task) {
            tools.register(child_tool);
        }
        Runner::new(
            Arc::clone(&self.model),
            tools,
            Arc::clone(&self.event_log),
            Arc::clone(&self.checkpoints),
            self.config.clone(),
        )
        .with_shared_tool_cache(Arc::clone(&self.shared_tool_cache))
    }

    /// Builds the nested `task` tool a child at `task.spawn_depth` may call,
    /// or `None` once the recursion limit has been reached.
    ///
    /// The tool dispatches into a clone of this orchestrator operating one
    /// level deeper, so every task it spawns is tagged `spawn_depth + 1`. A
    /// child only receives this tool while `guard.descend()` yields a child
    /// guard, which stops recursion cleanly at `max_recursive_depth`.
    fn child_task_tool(&self, task: &SubagentTask) -> Option<Arc<TaskTool>> {
        let guard = RecursiveDepthGuard {
            current_depth: task.spawn_depth,
            max_depth: self.max_recursive_depth,
        };
        let child_guard = guard.descend()?;
        let child_orchestrator = Arc::new(self.clone_at_depth(child_guard.current_depth));
        Some(
            TaskTool::new(child_orchestrator, crate::builtin::builtin_specs())
                .expect("built-in specs have unique names"),
        )
    }

    fn clone_at_depth(&self, current_depth: usize) -> Self {
        Self {
            model: Arc::clone(&self.model),
            event_log: Arc::clone(&self.event_log),
            checkpoints: Arc::clone(&self.checkpoints),
            base_tools: Arc::clone(&self.base_tools),
            config: self.config.clone(),
            on_child_spawned: self.on_child_spawned.clone(),
            on_child_finished: self.on_child_finished.clone(),
            child_kind: self.child_kind.clone(),
            current_depth,
            max_recursive_depth: self.max_recursive_depth,
            message_board: self.message_board.clone(),
            shared_tool_cache: Arc::clone(&self.shared_tool_cache),
        }
    }

    /// Returns an `Arc` copy of this orchestrator with `board` attached for
    /// `team_id`, sharing every `Arc` handle with `self`.
    ///
    /// Lets a caller that holds only an `Arc<SubagentOrchestrator>` (such as
    /// [`crate::TeamRunTool`]) give workers a live board without mutating the
    /// shared orchestrator other callers use.
    pub fn clone_with_message_board(
        &self,
        board: Arc<MessageBoard>,
        team_id: impl Into<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            model: Arc::clone(&self.model),
            event_log: Arc::clone(&self.event_log),
            checkpoints: Arc::clone(&self.checkpoints),
            base_tools: Arc::clone(&self.base_tools),
            config: self.config.clone(),
            on_child_spawned: self.on_child_spawned.clone(),
            on_child_finished: self.on_child_finished.clone(),
            child_kind: self.child_kind.clone(),
            current_depth: self.current_depth,
            max_recursive_depth: self.max_recursive_depth,
            message_board: Some((board, team_id.into())),
            shared_tool_cache: Arc::clone(&self.shared_tool_cache),
        })
    }

    /// The workspace root child runs are configured with.
    pub fn workspace_root(&self) -> &std::path::Path {
        &self.config.workspace_root
    }

    /// Runs one task to completion.
    ///
    /// The child prompt is the spec's system prompt, a blank line, and
    /// `Task: <task>`, so the role instructions and the work item travel
    /// together in the child's user message.
    pub async fn run_one(&self, task: SubagentTask) -> Result<SubagentResult> {
        let runner = self.runner_for(&task);
        let prompt = format!("{}\n\nTask: {}", task.spec.system_prompt, task.task);
        let child_id = zf_core::RunId::new();
        self.notify_child_spawned(&child_id, &task);
        let outcome = runner.run_with_id(child_id.clone(), &prompt).await;
        self.notify_child_finished(&child_id, outcome.is_ok());
        let outcome = outcome?;
        Ok(SubagentResult {
            name: task.spec.name,
            run_id: outcome.run_id,
            output: outcome.content,
        })
    }

    /// Continues an existing persistent child run with a new task, keeping its
    /// checkpoint history and tool registry intake. The resumed child is
    /// announced again so its parent linkage survives restarts.
    pub async fn continue_one(
        &self,
        run_id: zf_core::RunId,
        task: SubagentTask,
    ) -> Result<SubagentResult> {
        let runner = self.runner_for(&task);
        let prompt = format!("{}\n\nTask: {}", task.spec.system_prompt, task.task);
        self.notify_child_spawned(&run_id, &task);
        let outcome = runner.continue_run(&run_id, &prompt).await;
        self.notify_child_finished(&run_id, outcome.is_ok());
        let outcome = outcome?;
        Ok(SubagentResult {
            name: task.spec.name,
            run_id: outcome.run_id,
            output: outcome.content,
        })
    }

    /// Runs every task concurrently and returns one result per task, in input
    /// order.
    ///
    /// A task that panics is reported as [`ZfError::Run`] in its own slot; the
    /// remaining tasks are unaffected.
    pub async fn run_many(&self, tasks: Vec<SubagentTask>) -> Vec<Result<SubagentResult>> {
        let mut handles = Vec::with_capacity(tasks.len());
        for task in tasks {
            let orchestrator = self.clone_at_depth(self.current_depth);
            handles.push(tokio::spawn(
                async move { orchestrator.run_one(task).await },
            ));
        }

        let mut results = Vec::with_capacity(handles.len());
        for handle in handles {
            results.push(match handle.await {
                Ok(result) => result,
                Err(error) => Err(ZfError::Run(TaskJoinError::from(error).to_string())),
            });
        }
        results
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use async_trait::async_trait;
    use serde_json::json;
    use zf_core::{Event, Role, ToolCall};
    use zf_model::{CompletionRequest, CompletionResponse, FakeModel, ModelClient};
    use zf_store::{EventLog, JsonlEventLog, MemoryCheckpointStore};
    use zf_tools::{ReadFileTool, ShellTool, ToolRegistry};

    use super::*;
    use crate::types::SubagentSpec;

    /// Returns `echo: <last user content>` so tests can inspect the child
    /// prompt through the output.
    struct EchoModel;

    fn last_user_content(request: &CompletionRequest) -> String {
        request
            .messages
            .iter()
            .rev()
            .find(|message| message.role == Role::User)
            .map(|message| message.content.clone())
            .unwrap_or_default()
    }

    #[async_trait]
    impl ModelClient for EchoModel {
        async fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse> {
            Ok(CompletionResponse::text(format!(
                "echo: {}",
                last_user_content(&request)
            )))
        }
    }

    /// Echoes like [`EchoModel`], but blocks on a shared barrier while
    /// tracking how many calls are in flight at once.
    ///
    /// A call only returns once `parties` calls have reached the barrier at
    /// the same moment, so the test proves concurrency instead of hoping for
    /// it: a serialized orchestrator never fills the barrier and the caller's
    /// timeout fires. A barrier generation that both calls pass together also
    /// blocks a rare third overlapping call rather than miscounting it.
    struct BarrierEchoModel {
        barrier: Arc<tokio::sync::Barrier>,
        in_flight: AtomicUsize,
        max_in_flight: AtomicUsize,
    }

    impl BarrierEchoModel {
        fn new(parties: usize) -> Self {
            Self {
                barrier: Arc::new(tokio::sync::Barrier::new(parties)),
                in_flight: AtomicUsize::new(0),
                max_in_flight: AtomicUsize::new(0),
            }
        }

        fn max_in_flight(&self) -> usize {
            self.max_in_flight.load(Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl ModelClient for BarrierEchoModel {
        async fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse> {
            let in_flight = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_in_flight.fetch_max(in_flight, Ordering::SeqCst);
            let rendezvous = tokio::time::timeout(CONCURRENCY_TIMEOUT, self.barrier.wait()).await;
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            if rendezvous.is_err() {
                return Err(ZfError::Run(format!(
                    "barrier timed out after {CONCURRENCY_TIMEOUT:?}: subagent calls ran serially"
                )));
            }
            Ok(CompletionResponse::text(format!(
                "echo: {}",
                last_user_content(&request)
            )))
        }
    }

    /// Upper bound on the barrier rendezvous; generous enough for a loaded CI
    /// box, short enough to fail a serialized orchestrator well within the
    /// test harness default.
    const CONCURRENCY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

    /// Offline orchestrator over a temp session root and a `read_file` +
    /// `shell` base registry.
    struct Harness {
        dir: tempfile::TempDir,
        orchestrator: SubagentOrchestrator,
        event_log: Arc<JsonlEventLog>,
    }

    impl Harness {
        fn new(model: Arc<dyn ModelClient>) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let mut base = ToolRegistry::new();
            base.register(Arc::new(ReadFileTool::new(dir.path()).unwrap()));
            base.register(Arc::new(ShellTool::new(dir.path()).unwrap()));

            let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
            let orchestrator = SubagentOrchestrator::new(
                model,
                event_log.clone(),
                Arc::new(MemoryCheckpointStore::default()),
                Arc::new(base),
                Config::new(dir.path()),
            );
            Self {
                dir,
                orchestrator,
                event_log,
            }
        }

        fn path(&self) -> &Path {
            self.dir.path()
        }
    }

    fn task(name: &str, system_prompt: &str, task: &str) -> SubagentTask {
        SubagentTask {
            spec: SubagentSpec {
                name: name.into(),
                system_prompt: system_prompt.into(),
                allowed_tools: vec![],
            },
            task: task.into(),
            kind: None,
            spawn_depth: 0,
        }
    }

    #[tokio::test]
    async fn finished_hook_reports_success_and_failure_with_the_child_id() {
        let dir = tempfile::tempdir().unwrap();
        let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
        let spawned: Arc<std::sync::Mutex<Vec<String>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let finished: Arc<std::sync::Mutex<Vec<(String, bool)>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let spawn_sink = Arc::clone(&spawned);
        let finish_sink = Arc::clone(&finished);
        let orchestrator = SubagentOrchestrator::new(
            Arc::new(EchoModel),
            event_log,
            Arc::new(MemoryCheckpointStore::default()),
            Arc::new(ToolRegistry::new()),
            Config::new(dir.path()),
        )
        .with_child_spawned_hook(Arc::new(move |run_id, _, _| {
            spawn_sink
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(run_id.to_string());
        }))
        .with_child_finished_hook(Arc::new(move |run_id, succeeded| {
            finish_sink
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((run_id.to_string(), succeeded));
        }));

        let result = orchestrator
            .run_one(task("reviewer", "You review.", "look"))
            .await
            .unwrap();
        orchestrator
            .continue_one(
                result.run_id.clone(),
                task("reviewer", "You review.", "again"),
            )
            .await
            .unwrap();

        let spawned = spawned
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let finished = finished
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert_eq!(
            spawned.len(),
            2,
            "spawn hook fires per child run: {spawned:?}"
        );
        assert_eq!(
            finished,
            vec![
                (result.run_id.0.clone(), true),
                (result.run_id.0.clone(), true)
            ],
            "finished hook must report the spawned child id after success"
        );

        // A failing child run also fires the finished hook with `succeeded=false`.
        struct FailingModel;
        #[async_trait]
        impl ModelClient for FailingModel {
            async fn complete(&self, _: CompletionRequest) -> Result<CompletionResponse> {
                Err(ZfError::Model("boom".to_string()))
            }
        }
        let failures: Arc<std::sync::Mutex<Vec<(String, bool)>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let fail_sink = Arc::clone(&failures);
        let failing = SubagentOrchestrator::new(
            Arc::new(FailingModel),
            Arc::new(JsonlEventLog::new(dir.path().join("sessions-fail"))),
            Arc::new(MemoryCheckpointStore::default()),
            Arc::new(ToolRegistry::new()),
            Config::new(dir.path()),
        )
        .with_child_finished_hook(Arc::new(move |run_id, succeeded| {
            fail_sink
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((run_id.to_string(), succeeded));
        }));
        assert!(
            failing
                .run_one(task("reviewer", "You review.", "fail"))
                .await
                .is_err()
        );
        let failures = failures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert_eq!(failures.len(), 1, "{failures:?}");
        assert!(!failures[0].1, "failed run must report succeeded=false");
    }

    #[tokio::test]
    async fn run_one_echoes_the_system_prompt_and_task() {
        let harness = Harness::new(Arc::new(EchoModel));

        let result = harness
            .orchestrator
            .run_one(task(
                "reviewer",
                "You review Rust code.",
                "summarize src/lib.rs",
            ))
            .await
            .unwrap();

        assert_eq!(result.name, "reviewer");
        assert!(result.output.contains("You review Rust code."));
        assert!(result.output.contains("summarize src/lib.rs"));
    }

    #[tokio::test]
    async fn filter_tools_keeps_only_known_allowed_names() {
        let dir = tempfile::tempdir().unwrap();
        let mut base = ToolRegistry::new();
        base.register(Arc::new(ReadFileTool::new(dir.path()).unwrap()));
        base.register(Arc::new(ShellTool::new(dir.path()).unwrap()));

        let filtered = filter_tools(
            &base,
            &["read_file".to_string(), "missing_tool".to_string()],
        );

        assert_eq!(filtered.names(), vec!["read_file"]);
    }

    #[tokio::test]
    async fn run_one_hides_tools_outside_the_allow_list() {
        let harness = Harness::new(Arc::new(FakeModel::new(vec![
            CompletionResponse::with_tool_calls(
                "",
                vec![ToolCall {
                    call_id: "call-1".into(),
                    name: "read_file".into(),
                    args: json!({ "path": "hello.txt" }),
                }],
            ),
            CompletionResponse::with_tool_calls(
                "",
                vec![ToolCall {
                    call_id: "call-2".into(),
                    name: "shell".into(),
                    args: json!({ "command": "echo hi" }),
                }],
            ),
            CompletionResponse::text("done"),
        ])));
        std::fs::write(harness.path().join("hello.txt"), "hello from disk\n").unwrap();

        let result = harness
            .orchestrator
            .run_one(SubagentTask {
                spec: SubagentSpec {
                    name: "reader".into(),
                    system_prompt: "Only read files.".into(),
                    allowed_tools: vec!["read_file".into()],
                },
                task: "read hello.txt".into(),
                kind: None,
                spawn_depth: 0,
            })
            .await
            .unwrap();
        assert_eq!(result.output, "done");

        let events = harness.event_log.read_all(&result.run_id).await.unwrap();
        let tool_results: Vec<(String, bool)> = events
            .iter()
            .filter_map(|record| match &record.event {
                Event::ToolResult {
                    output, is_error, ..
                } => Some((output.clone(), *is_error)),
                _ => None,
            })
            .collect();
        assert_eq!(tool_results.len(), 2, "one result per scripted call");
        assert_eq!(tool_results[0], ("hello from disk\n".to_string(), false));
        assert!(
            tool_results[1].1,
            "shell is outside the allow-list and must not run"
        );
        assert!(tool_results[1].0.contains("unknown tool: shell"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn run_many_runs_concurrently_and_preserves_input_order() {
        let model = Arc::new(BarrierEchoModel::new(2));
        let harness = Harness::new(model.clone());

        let results = harness
            .orchestrator
            .run_many(vec![
                task("alpha", "You are alpha.", "first task"),
                task("beta", "You are beta.", "second task"),
            ])
            .await;

        assert_eq!(results.len(), 2);
        let results: Vec<SubagentResult> = results
            .into_iter()
            .map(|result| result.expect("subagent run must succeed"))
            .collect();
        assert_eq!(results[0].name, "alpha");
        assert!(results[0].output.contains("You are alpha."));
        assert!(results[0].output.contains("first task"));
        assert_eq!(results[1].name, "beta");
        assert!(results[1].output.contains("You are beta."));
        assert!(results[1].output.contains("second task"));
        assert_eq!(
            model.max_in_flight(),
            2,
            "both subagent model calls must be in flight at the same time"
        );
    }

    #[tokio::test]
    async fn spawn_hook_reports_every_child_with_role_and_kind() {
        let dir = tempfile::tempdir().unwrap();
        let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
        let spawned: Arc<std::sync::Mutex<Vec<(String, String, String)>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = Arc::clone(&spawned);
        let orchestrator = SubagentOrchestrator::new(
            Arc::new(EchoModel),
            event_log,
            Arc::new(MemoryCheckpointStore::default()),
            Arc::new(ToolRegistry::new()),
            Config::new(dir.path()),
        )
        .with_child_spawned_hook(Arc::new(move |run_id, role, kind| {
            sink.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((run_id.to_string(), role.to_string(), kind.to_string()));
        }));

        let result = orchestrator
            .run_one(task("reviewer", "You review.", "look"))
            .await
            .unwrap();

        let entries = spawned
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, result.run_id.0);
        assert_eq!(entries[0].1, "reviewer");
        assert_eq!(entries[0].2, "subagent");
    }

    #[tokio::test]
    async fn each_subagent_run_gets_its_own_run_id_and_event_directory() {
        let harness = Harness::new(Arc::new(EchoModel));

        let results = harness
            .orchestrator
            .run_many(vec![
                task("one", "You are one.", "alpha task"),
                task("two", "You are two.", "beta task"),
            ])
            .await;
        let first = results[0].as_ref().unwrap();
        let second = results[1].as_ref().unwrap();

        assert_ne!(first.run_id, second.run_id);

        let first_path = harness.event_log.events_path(&first.run_id);
        let second_path = harness.event_log.events_path(&second.run_id);
        assert!(first_path.exists(), "first run must log its own events");
        assert!(second_path.exists(), "second run must log its own events");
        assert_ne!(first_path.parent(), second_path.parent());

        for (result, expected_task) in [(first, "alpha task"), (second, "beta task")] {
            let events = harness.event_log.read_all(&result.run_id).await.unwrap();
            let started = events
                .iter()
                .find_map(|record| match &record.event {
                    Event::RunStarted { run_id, prompt } => Some((run_id.clone(), prompt.clone())),
                    _ => None,
                })
                .expect("every child run starts with run_started");
            assert_eq!(started.0, result.run_id);
            assert!(started.1.contains(expected_task));
        }
    }
}
