use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use zf_core::{Result, ZfError};

use crate::board::{BoardMessage, MessageBoard, MessageKind};
use crate::topology::{BoardTask, BoardTaskStatus, SharedTaskBoard, SwarmTopologyKind};

/// Lease duration granted to a worker that claims a [`BoardTask`]. Workers
/// renew their lease on every poll tick, so a dead worker is reclaimed shortly
/// after it stops heart-beating.
const TASK_BOARD_LEASE_TTL_MS: u64 = 5_000;
/// How often a worker with no ready task checks the board again.
const TASK_BOARD_POLL_MS: u64 = 20;
/// Number of attempts a board task gets before it fails permanently.
const TASK_BOARD_MAX_ATTEMPTS: u32 = 2;

/// One unit of work in a team DAG.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSpec {
    /// Unique task id within the graph.
    pub id: String,
    /// Role name of the worker that runs the task.
    pub role: String,
    /// Work item handed to the worker.
    pub prompt: String,
    /// Ids of tasks that must succeed before this one may start.
    pub depends_on: Vec<String>,
    /// Hint that the worker edits files and wants its own worktree.
    pub write_isolated: bool,
    /// Optional per-task token cap.
    pub max_tokens: Option<u64>,
    /// Optional per-task tool-call cap.
    pub max_tool_calls: Option<usize>,
}

impl TaskSpec {
    /// A task declaration with every optional field at its default.
    pub fn new(id: impl Into<String>, role: impl Into<String>, prompt: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            role: role.into(),
            prompt: prompt.into(),
            depends_on: Vec::new(),
            write_isolated: false,
            max_tokens: None,
            max_tool_calls: None,
        }
    }
}

/// A complete team run request: the task declarations plus the coordination
/// topology.
///
/// `topology` defaults to `None`, preserving the original DAG scheduler. When
/// set to [`SwarmTopologyKind::TaskBoard`] the same tasks are moved onto a
/// shared lease-based [`TaskBoard`] and pulled by `max_concurrency` worker
/// loops.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamSpec {
    /// Tasks to run, in declaration order.
    pub tasks: Vec<TaskSpec>,
    /// Coordination topology; `None` keeps the DAG scheduler.
    #[serde(default)]
    pub topology: Option<SwarmTopologyKind>,
    /// Optional output marker that, when a task's summary contains it, ends
    /// the remaining redundant tasks early (e.g. `"[RESOLVED]"`).
    #[serde(default)]
    pub early_termination_marker: Option<String>,
}

impl TeamSpec {
    /// Wraps a task list with the default (DAG) topology.
    pub fn new(tasks: Vec<TaskSpec>) -> Self {
        Self {
            tasks,
            topology: None,
            early_termination_marker: None,
        }
    }

    /// Selects a coordination topology.
    pub fn with_topology(mut self, topology: SwarmTopologyKind) -> Self {
        self.topology = Some(topology);
        self
    }

    /// Configures an early-termination marker. When a task's output contains
    /// `marker`, sibling tasks are cancelled and remaining pending tasks are
    /// skipped.
    pub fn with_early_termination_marker(mut self, marker: impl Into<String>) -> Self {
        self.early_termination_marker = Some(marker.into());
        self
    }
}

/// Lifecycle state of a task in a team run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    /// Waiting for dependencies.
    Pending,
    /// Executing.
    Running,
    /// Finished successfully.
    Succeeded,
    /// Ran and returned an error.
    Failed,
    /// Never started because a dependency did not succeed.
    Skipped,
    /// Never started because the team token budget was exhausted.
    Cancelled,
}

/// What one task produced in a team run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskResult {
    /// Id of the task that ran.
    pub task_id: String,
    /// Role of the worker.
    pub role: String,
    /// Final state of the task.
    pub status: TaskStatus,
    /// Output summary on success, empty otherwise.
    pub summary: String,
    /// Error message when `status` is [`TaskStatus::Failed`] or [`TaskStatus::Cancelled`].
    pub error: Option<String>,
    /// Tokens charged against the team budget.
    pub tokens_used: u64,
    /// Wall-clock duration of the task in milliseconds.
    pub duration_ms: u64,
}

/// Outcome of a whole team run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamOutcome {
    /// One result per task, in declaration order.
    pub results: Vec<TaskResult>,
    /// Tokens charged across every task.
    pub total_tokens: u64,
    /// Messages posted to the board during this run, in posting order.
    pub board_messages: Vec<BoardMessage>,
    /// Number of tasks skipped because an early-termination marker fired.
    #[serde(default)]
    pub cancelled_redundant_tasks: usize,
}

/// What a worker's execution produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskExecution {
    /// Output summary; becomes the predecessor context for dependents.
    pub summary: String,
    /// Tokens charged to the team budget.
    pub tokens_used: u64,
}

impl TaskExecution {
    /// Convenience constructor for a successful execution.
    pub fn new(summary: impl Into<String>, tokens_used: u64) -> Self {
        Self {
            summary: summary.into(),
            tokens_used,
        }
    }
}

/// What the task executor is handed to do its work.
pub struct TaskRequest {
    /// The task being executed.
    pub spec: TaskSpec,
    /// Summaries of every dependency, keyed by task id, in `depends_on` order.
    pub predecessor_summaries: Vec<(String, String)>,
    /// Team-level cancellation token this task's executor may observe so a
    /// sibling emitting the early-termination marker can stop redundant work.
    pub cancel: Option<CancellationToken>,
}

/// Dependency-graph validation for [`TaskSpec`] lists.
pub struct TaskGraph;

impl TaskGraph {
    /// Validates duplicate ids, unknown dependencies and cycles.
    ///
    /// Uses Kahn's algorithm: any task left with an unresolved incoming edge
    /// after peeling every zero-indegree task is part of a cycle.
    pub fn validate(specs: &[TaskSpec]) -> Result<()> {
        let mut index_by_id: HashMap<&str, usize> = HashMap::with_capacity(specs.len());
        for (index, spec) in specs.iter().enumerate() {
            if index_by_id.insert(spec.id.as_str(), index).is_some() {
                return Err(ZfError::Run(format!("duplicate task id `{}`", spec.id)));
            }
        }

        let mut indegree = vec![0usize; specs.len()];
        let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); specs.len()];
        for (index, spec) in specs.iter().enumerate() {
            let mut seen: HashSet<usize> = HashSet::new();
            for dependency in &spec.depends_on {
                let Some(&dependency_index) = index_by_id.get(dependency.as_str()) else {
                    return Err(ZfError::Run(format!(
                        "task `{}` depends on unknown task `{dependency}`",
                        spec.id
                    )));
                };
                if !seen.insert(dependency_index) {
                    continue;
                }
                indegree[index] += 1;
                dependents[dependency_index].push(index);
            }
        }

        let mut ready: VecDeque<usize> = indegree
            .iter()
            .enumerate()
            .filter(|(_, degree)| **degree == 0)
            .map(|(index, _)| index)
            .collect();
        let mut visited = 0usize;
        while let Some(index) = ready.pop_front() {
            visited += 1;
            for &dependent in &dependents[index] {
                indegree[dependent] -= 1;
                if indegree[dependent] == 0 {
                    ready.push_back(dependent);
                }
            }
        }

        if visited != specs.len() {
            let mut residual: Vec<&str> = specs
                .iter()
                .enumerate()
                .filter(|(index, _)| indegree[*index] > 0)
                .map(|(_, spec)| spec.id.as_str())
                .collect();
            residual.sort_unstable();
            return Err(ZfError::Run(format!(
                "dependency cycle among tasks: {}",
                residual.join(", ")
            )));
        }
        Ok(())
    }
}

/// A task that is ready to start, paired with its predecessors' summaries.
struct ReadyTask {
    spec: TaskSpec,
    predecessors: Vec<(String, String)>,
}

/// Runs a validated [`TaskSpec`] DAG with bounded concurrency, shared token
/// budget and message-board reporting.
pub struct TeamOrchestrator;

impl TeamOrchestrator {
    /// Runs every task in `specs` subject to `max_concurrency` and an optional
    /// shared `team_max_tokens` budget.
    ///
    /// `executor` is called once per task that actually starts. It receives a
    /// [`TaskRequest`] with the task spec and its predecessors' summaries and
    /// returns a [`TaskExecution`] or an error. Because it is generic, tests
    /// can drive the orchestrator in-process with no network.
    ///
    /// Scheduling rules:
    /// - A task starts only once every dependency has [`TaskStatus::Succeeded`].
    /// - If any dependency ended `Failed`, `Skipped` or `Cancelled`, the task
    ///   is marked [`TaskStatus::Skipped`] and never started.
    /// - Tokens are accumulated into an atomic counter. Once the total
    ///   exceeds `team_max_tokens`, no further task is started and remaining
    ///   ones are marked [`TaskStatus::Cancelled`].
    ///
    /// See [`TeamOrchestrator::run_team`] for the topology-aware entry point.
    pub async fn run_dag<F, Fut>(
        team_id: &str,
        specs: Vec<TaskSpec>,
        max_concurrency: usize,
        team_max_tokens: Option<u64>,
        board: Arc<MessageBoard>,
        executor: F,
    ) -> Result<TeamOutcome>
    where
        F: Fn(TaskRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<TaskExecution>> + Send + 'static,
    {
        Self::run_team(
            team_id,
            TeamSpec::new(specs),
            max_concurrency,
            team_max_tokens,
            board,
            executor,
        )
        .await
    }

    /// Runs `spec` according to its [`TeamSpec::topology`].
    ///
    /// `None` and [`SwarmTopologyKind::OrchestratorDag`] use the in-memory DAG
    /// scheduler ([`TeamOrchestrator::run_dag_scheduler`]);
    /// [`SwarmTopologyKind::TaskBoard`] and
    /// [`SwarmTopologyKind::RecursiveSubagent`] run the tasks as a worker pool
    /// pulling from a lease-based [`TaskBoard`]
    /// ([`TeamOrchestrator::run_task_board`]). Both produce the same
    /// [`TeamOutcome`] shape.
    pub async fn run_team<F, Fut>(
        team_id: &str,
        spec: TeamSpec,
        max_concurrency: usize,
        team_max_tokens: Option<u64>,
        board: Arc<MessageBoard>,
        executor: F,
    ) -> Result<TeamOutcome>
    where
        F: Fn(TaskRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<TaskExecution>> + Send + 'static,
    {
        TaskGraph::validate(&spec.tasks)?;
        if max_concurrency == 0 {
            return Err(ZfError::Run(
                "max_concurrency must be at least 1".to_string(),
            ));
        }
        match spec.topology {
            Some(SwarmTopologyKind::TaskBoard | SwarmTopologyKind::RecursiveSubagent) => {
                Self::run_task_board(
                    team_id,
                    spec.tasks,
                    spec.early_termination_marker,
                    max_concurrency,
                    team_max_tokens,
                    board,
                    executor,
                )
                .await
            }
            Some(SwarmTopologyKind::OrchestratorDag) | None => {
                Self::run_dag_scheduler(
                    team_id,
                    spec.tasks,
                    spec.early_termination_marker,
                    max_concurrency,
                    team_max_tokens,
                    board,
                    executor,
                )
                .await
            }
        }
    }

    async fn run_dag_scheduler<F, Fut>(
        team_id: &str,
        specs: Vec<TaskSpec>,
        early_termination_marker: Option<String>,
        max_concurrency: usize,
        team_max_tokens: Option<u64>,
        board: Arc<MessageBoard>,
        executor: F,
    ) -> Result<TeamOutcome>
    where
        F: Fn(TaskRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<TaskExecution>> + Send + 'static,
    {
        let order: HashMap<String, usize> = specs
            .iter()
            .enumerate()
            .map(|(index, spec)| (spec.id.clone(), index))
            .collect();
        let roles: HashMap<String, String> = specs
            .iter()
            .map(|spec| (spec.id.clone(), spec.role.clone()))
            .collect();
        let mut pending: HashMap<String, TaskSpec> = specs
            .iter()
            .map(|spec| (spec.id.clone(), spec.clone()))
            .collect();
        let mut dependents: HashMap<String, Vec<String>> = HashMap::with_capacity(specs.len());
        for spec in &specs {
            for dependency in &spec.depends_on {
                dependents
                    .entry(dependency.clone())
                    .or_default()
                    .push(spec.id.clone());
            }
        }

        let results: Arc<Mutex<HashMap<String, TaskResult>>> =
            Arc::new(Mutex::new(HashMap::with_capacity(specs.len())));
        let tokens = Arc::new(AtomicU64::new(0));
        let semaphore = Arc::new(Semaphore::new(max_concurrency));
        let executor = Arc::new(executor);

        let mut ready: VecDeque<ReadyTask> = pending
            .values()
            .filter(|spec| spec.depends_on.is_empty())
            .map(|spec| ReadyTask {
                spec: spec.clone(),
                predecessors: Vec::new(),
            })
            .collect();
        for task in &ready {
            pending.remove(&task.spec.id);
        }
        sort_ready(&mut ready, &order);

        let mut running: JoinSet<(String, Result<TaskExecution>, u64)> = JoinSet::new();
        let cancel = CancellationToken::new();
        let mut terminated_by_marker = false;
        let mut cancelled_redundant_tasks = 0usize;

        loop {
            while let Some(task) = ready.pop_front() {
                if terminated_by_marker {
                    let result = cancelled_result(&task.spec, "early termination marker fired");
                    store_result(results.clone(), result, &mut pending, &mut dependents);
                    cancelled_redundant_tasks += 1;
                    continue;
                }
                if over_budget(team_max_tokens, tokens.load(Ordering::SeqCst)) {
                    let result = cancelled_result(&task.spec, "team token budget exhausted");
                    store_result(results.clone(), result, &mut pending, &mut dependents);
                    continue;
                }
                let Ok(permit) = Arc::clone(&semaphore).try_acquire_owned() else {
                    ready.push_front(task);
                    break;
                };
                board.post(
                    team_id,
                    &task.spec.role,
                    None,
                    MessageKind::Status,
                    format!("started `{}`", task.spec.id),
                );
                let request = TaskRequest {
                    spec: task.spec,
                    predecessor_summaries: task.predecessors,
                    cancel: Some(cancel.child_token()),
                };
                let executor = Arc::clone(&executor);
                let tokens = Arc::clone(&tokens);
                let task_id = request.spec.id.clone();
                running.spawn(async move {
                    let _permit = permit;
                    let started = Instant::now();
                    let outcome = executor(request).await;
                    let elapsed = started.elapsed().as_millis() as u64;
                    if let Ok(execution) = &outcome {
                        tokens.fetch_add(execution.tokens_used, Ordering::SeqCst);
                    }
                    (task_id, outcome, elapsed)
                });
            }

            if running.is_empty() {
                break;
            }

            let joined = running.join_next().await.ok_or_else(|| {
                ZfError::Run("team scheduler lost every running task".to_string())
            })?;
            let (task_id, outcome, duration_ms) =
                joined.map_err(|error| ZfError::Run(format!("team task join failed: {error}")))?;
            let role = roles.get(&task_id).cloned().unwrap_or_default();
            let (status, summary, error, tokens_used) = match outcome {
                Ok(execution) => (
                    TaskStatus::Succeeded,
                    execution.summary,
                    None,
                    execution.tokens_used,
                ),
                Err(error) => (
                    TaskStatus::Failed,
                    String::new(),
                    Some(error.to_string()),
                    0,
                ),
            };
            let (kind, body) = match &error {
                Some(error) => (MessageKind::Status, format!("`{task_id}` failed: {error}")),
                None => (
                    MessageKind::Result,
                    format!("`{task_id}` finished: {summary}"),
                ),
            };
            board.post(team_id, &role, None, kind, body);

            // Early termination: a completed task whose output contains the
            // configured marker stops redundant sibling/pending work.
            if status == TaskStatus::Succeeded
                && !terminated_by_marker
                && let Some(marker) = &early_termination_marker
                && summary.contains(marker.as_str())
            {
                terminated_by_marker = true;
                cancel.cancel();
            }

            let result = TaskResult {
                task_id: task_id.clone(),
                role,
                status,
                summary,
                error,
                tokens_used,
                duration_ms,
            };
            store_result(results.clone(), result, &mut pending, &mut dependents);
            release_ready(
                &task_id,
                results.clone(),
                &mut pending,
                &mut dependents,
                &mut ready,
            );
            sort_ready(&mut ready, &order);
        }

        for spec in pending.into_values() {
            let reason = if terminated_by_marker {
                "early termination marker fired"
            } else {
                "dependency never completed"
            };
            let result = cancelled_result(&spec, reason);
            results
                .lock()
                .expect("results mutex poisoned")
                .insert(spec.id.clone(), result);
            if terminated_by_marker {
                cancelled_redundant_tasks += 1;
            }
        }

        let mut final_results: Vec<TaskResult> = results
            .lock()
            .expect("results mutex poisoned")
            .values()
            .cloned()
            .collect();
        final_results
            .sort_by_key(|result| order.get(&result.task_id).copied().unwrap_or(usize::MAX));

        Ok(TeamOutcome {
            results: final_results,
            total_tokens: tokens.load(Ordering::SeqCst),
            board_messages: board.list(team_id, 0),
            cancelled_redundant_tasks,
        })
    }

    /// Runs `specs` as `max_concurrency` worker loops pulling ready tasks from
    /// a lease-based [`SharedTaskBoard`].
    ///
    /// Every task is registered with its `depends_on` edges and
    /// [`TASK_BOARD_MAX_ATTEMPTS`] retry budget. A worker claims the next ready
    /// [`BoardTask`], renews the lease on every poll tick while the task runs,
    /// propagates its predecessors' result texts into the [`TaskRequest`], and
    /// marks the task `Done` or `Failed` on the board. Leases abandoned by a
    /// worker are reclaimed automatically by
    /// [`SharedTaskBoard::claim_next`]; when no task is claimable while others
    /// are still executing the worker sleeps briefly and polls again. A
    /// permanent deadlock (detected via
    /// [`SharedTaskBoard::detect_deadlocked_tasks`] once every worker has run
    /// dry) ends the pool early and leaves the blocked tasks as
    /// [`TaskStatus::Skipped`].
    async fn run_task_board<F, Fut>(
        team_id: &str,
        specs: Vec<TaskSpec>,
        early_termination_marker: Option<String>,
        max_concurrency: usize,
        team_max_tokens: Option<u64>,
        board: Arc<MessageBoard>,
        executor: F,
    ) -> Result<TeamOutcome>
    where
        F: Fn(TaskRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<TaskExecution>> + Send + 'static,
    {
        let order: HashMap<String, usize> = specs
            .iter()
            .enumerate()
            .map(|(index, spec)| (spec.id.clone(), index))
            .collect();
        let roles: HashMap<String, String> = specs
            .iter()
            .map(|spec| (spec.id.clone(), spec.role.clone()))
            .collect();
        let spec_by_id: HashMap<String, TaskSpec> = specs
            .iter()
            .map(|spec| (spec.id.clone(), spec.clone()))
            .collect();

        let task_board = SharedTaskBoard::new();
        for spec in &specs {
            let board_task = BoardTask::new(spec.id.clone(), spec.id.clone(), spec.prompt.clone())
                .with_depends_on(spec.depends_on.iter().cloned())
                .with_max_attempts(TASK_BOARD_MAX_ATTEMPTS);
            task_board
                .add_task(board_task)
                .map_err(|error| ZfError::Run(format!("task board setup failed: {error}")))?;
        }
        let task_board = Arc::new(task_board);
        let executor = Arc::new(executor);
        let results: Arc<Mutex<HashMap<String, TaskResult>>> =
            Arc::new(Mutex::new(HashMap::with_capacity(specs.len())));
        let tokens = Arc::new(AtomicU64::new(0));
        let active_workers = Arc::new(AtomicU64::new(0));
        let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cancel = CancellationToken::new();
        let early_terminated = Arc::new(std::sync::atomic::AtomicBool::new(false));

        let mut workers: JoinSet<()> = JoinSet::new();
        for worker_index in 0..max_concurrency {
            let worker_id = format!("worker-{worker_index}");
            let task_board = Arc::clone(&task_board);
            let executor = Arc::clone(&executor);
            let results = Arc::clone(&results);
            let tokens = Arc::clone(&tokens);
            let active_workers = Arc::clone(&active_workers);
            let finished = Arc::clone(&finished);
            let board = Arc::clone(&board);
            let team_id = team_id.to_string();
            let spec_by_id = spec_by_id.clone();
            let roles = roles.clone();
            let cancel = cancel.clone();
            let early_terminated = Arc::clone(&early_terminated);
            let early_termination_marker = early_termination_marker.clone();

            workers.spawn(async move {
                loop {
                    if finished.load(Ordering::SeqCst) {
                        break;
                    }
                    if early_terminated.load(Ordering::SeqCst) {
                        finished.store(true, Ordering::SeqCst);
                        break;
                    }
                    let now = now_ms();
                    let Some(claimed) =
                        task_board.claim_next(&worker_id, now, TASK_BOARD_LEASE_TTL_MS)
                    else {
                        // Nothing claimable right now. If other workers are
                        // still executing, poll again shortly; otherwise check
                        // whether what remains is permanently deadlocked.
                        if active_workers.load(Ordering::SeqCst) > 0 {
                            tokio::time::sleep(Duration::from_millis(TASK_BOARD_POLL_MS)).await;
                            continue;
                        }
                        if task_board.detect_deadlocked_tasks().is_empty() {
                            break;
                        }
                        // Deadlock: mark the blocked tasks skipped and stop.
                        // Leave `finished` unset so the other dry workers exit
                        // on their own `detect_deadlocked_tasks` check.
                        for task in task_board.tasks() {
                            if task.status == BoardTaskStatus::Pending {
                                let role = roles.get(&task.id).cloned().unwrap_or_default();
                                let result = skipped_result(
                                    &spec_by_id[&task.id],
                                    format!("task `{}` is deadlocked", task.id),
                                );
                                results
                                    .lock()
                                    .expect("results mutex poisoned")
                                    .insert(task.id.clone(), result);
                                board.post(
                                    &team_id,
                                    &role,
                                    None,
                                    MessageKind::Status,
                                    format!("`{}` deadlocked", task.id),
                                );
                            }
                        }
                        finished.store(true, Ordering::SeqCst);
                        break;
                    };

                    let task_id = claimed.id.clone();
                    let Some(spec) = spec_by_id.get(&task_id).cloned() else {
                        break;
                    };
                    let role = spec.role.clone();
                    let predecessors: Vec<(String, String)> = spec
                        .depends_on
                        .iter()
                        .map(|dep| {
                            let summary = task_board.get_result(dep).unwrap_or_default();
                            (dep.clone(), summary)
                        })
                        .collect();
                    board.post(
                        &team_id,
                        &role,
                        None,
                        MessageKind::Status,
                        format!("started `{task_id}` (attempt {})", claimed.attempts),
                    );

                    let started = Instant::now();
                    let request = TaskRequest {
                        spec,
                        predecessor_summaries: predecessors,
                        cancel: Some(cancel.child_token()),
                    };
                    active_workers.fetch_add(1, Ordering::SeqCst);
                    // Drive the executor while renewing the lease on every poll
                    // tick so a long-running task cannot lose it to a
                    // concurrent worker.
                    let mut task_future = Box::pin(executor(request));
                    let outcome = loop {
                        tokio::select! {
                            done = &mut task_future => break done,
                            _ = tokio::time::sleep(Duration::from_millis(TASK_BOARD_POLL_MS)) => {
                                task_board.heartbeat(
                                    &task_id,
                                    &worker_id,
                                    now_ms(),
                                    TASK_BOARD_LEASE_TTL_MS,
                                );
                            }
                        }
                    };
                    active_workers.fetch_sub(1, Ordering::SeqCst);
                    let duration_ms = started.elapsed().as_millis() as u64;

                    match outcome {
                        Ok(execution) => {
                            tokens.fetch_add(execution.tokens_used, Ordering::SeqCst);
                            task_board.complete(&task_id, &worker_id, execution.summary.clone());
                            board.post(
                                &team_id,
                                &role,
                                None,
                                MessageKind::Result,
                                format!("`{task_id}` finished: {}", execution.summary),
                            );
                            let marker_fired = early_termination_marker
                                .as_deref()
                                .is_some_and(|marker| execution.summary.contains(marker));
                            let result = TaskResult {
                                task_id: task_id.clone(),
                                role,
                                status: TaskStatus::Succeeded,
                                summary: execution.summary,
                                error: None,
                                tokens_used: execution.tokens_used,
                                duration_ms,
                            };
                            results
                                .lock()
                                .expect("results mutex poisoned")
                                .insert(task_id, result);
                            if marker_fired
                                && !early_terminated.swap(true, Ordering::SeqCst)
                            {
                                cancel.cancel();
                                finished.store(true, Ordering::SeqCst);
                            }
                        }
                        Err(error) => {
                            let reason = error.to_string();
                            let now_lease_failed =
                                task_board.fail(&task_id, &worker_id, reason.clone());
                            let permanent = task_board
                                .task_status(&task_id)
                                .is_some_and(|status| status == BoardTaskStatus::Failed);
                            board.post(
                                &team_id,
                                &role,
                                None,
                                MessageKind::Status,
                                format!("`{task_id}` failed: {reason}"),
                            );
                            if permanent || !now_lease_failed {
                                let result = TaskResult {
                                    task_id: task_id.clone(),
                                    role,
                                    status: TaskStatus::Failed,
                                    summary: String::new(),
                                    error: Some(reason),
                                    tokens_used: 0,
                                    duration_ms,
                                };
                                results
                                    .lock()
                                    .expect("results mutex poisoned")
                                    .insert(task_id, result);
                            }
                            // Otherwise the task went back to Pending and the
                            // next poll (by any worker) retries it.
                        }
                    }
                    if over_budget(team_max_tokens, tokens.load(Ordering::SeqCst)) {
                        finished.store(true, Ordering::SeqCst);
                    }
                }
            });
        }

        while let Some(joined) = workers.join_next().await {
            joined.map_err(|error| ZfError::Run(format!("team worker join failed: {error}")))?;
        }

        let mut final_results: Vec<TaskResult> = Vec::with_capacity(specs.len());
        let mut cancelled_redundant_tasks = 0usize;
        {
            let mut stored = results.lock().expect("results mutex poisoned");
            for spec in &specs {
                if let Some(result) = stored.remove(&spec.id) {
                    final_results.push(result);
                } else {
                    // A task that was never claimed is skipped when one of its
                    // dependencies failed, and cancelled when the team budget
                    // ran out; a deadlocked task is already recorded above.
                    let dependency_failed = spec.depends_on.iter().any(|dependency| {
                        stored
                            .get(dependency)
                            .is_some_and(|result| result.status == TaskStatus::Failed)
                    });
                    let result = if dependency_failed {
                        skipped_result(spec, "a dependency did not succeed".to_string())
                    } else if early_terminated.load(Ordering::SeqCst) {
                        cancelled_redundant_tasks += 1;
                        cancelled_result(spec, "early termination marker fired")
                    } else {
                        let reason = if over_budget(team_max_tokens, tokens.load(Ordering::SeqCst))
                        {
                            "team token budget exhausted"
                        } else {
                            "task never became ready"
                        };
                        cancelled_result(spec, reason)
                    };
                    final_results.push(result);
                }
            }
        }
        final_results
            .sort_by_key(|result| order.get(&result.task_id).copied().unwrap_or(usize::MAX));

        Ok(TeamOutcome {
            results: final_results,
            total_tokens: tokens.load(Ordering::SeqCst),
            board_messages: board.list(team_id, 0),
            cancelled_redundant_tasks,
        })
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn over_budget(team_max_tokens: Option<u64>, used: u64) -> bool {
    team_max_tokens.is_some_and(|limit| used >= limit)
}

fn cancelled_result(spec: &TaskSpec, reason: &str) -> TaskResult {
    TaskResult {
        task_id: spec.id.clone(),
        role: spec.role.clone(),
        status: TaskStatus::Cancelled,
        summary: String::new(),
        error: Some(reason.to_string()),
        tokens_used: 0,
        duration_ms: 0,
    }
}

fn skipped_result(spec: &TaskSpec, reason: String) -> TaskResult {
    TaskResult {
        task_id: spec.id.clone(),
        role: spec.role.clone(),
        status: TaskStatus::Skipped,
        summary: String::new(),
        error: Some(reason),
        tokens_used: 0,
        duration_ms: 0,
    }
}

fn store_result(
    results: Arc<Mutex<HashMap<String, TaskResult>>>,
    result: TaskResult,
    pending: &mut HashMap<String, TaskSpec>,
    dependents: &mut HashMap<String, Vec<String>>,
) {
    let task_id = result.task_id.clone();
    let status = result.status;
    results
        .lock()
        .expect("results mutex poisoned")
        .insert(task_id.clone(), result);

    if status == TaskStatus::Succeeded {
        return;
    }
    // A failed or cancelled task skips every dependent that has not started.
    let mut queue: VecDeque<(String, String)> = dependents
        .remove(&task_id)
        .unwrap_or_default()
        .into_iter()
        .map(|child| (child, task_id.clone()))
        .collect();
    while let Some((child_id, cause)) = queue.pop_front() {
        let Some(spec) = pending.remove(&child_id) else {
            continue;
        };
        let reason = format!("dependency `{cause}` did not succeed");
        results
            .lock()
            .expect("results mutex poisoned")
            .insert(child_id.clone(), skipped_result(&spec, reason));
        if let Some(grandchildren) = dependents.remove(&child_id) {
            for grandchild in grandchildren {
                queue.push_back((grandchild, child_id.clone()));
            }
        }
    }
}

fn release_ready(
    task_id: &str,
    results: Arc<Mutex<HashMap<String, TaskResult>>>,
    pending: &mut HashMap<String, TaskSpec>,
    dependents: &mut HashMap<String, Vec<String>>,
    ready: &mut VecDeque<ReadyTask>,
) {
    let Some(children) = dependents.remove(task_id) else {
        return;
    };
    for child_id in children {
        let Some(spec) = pending.get(&child_id).cloned() else {
            continue;
        };
        let predecessors: Option<Vec<(String, String)>> = {
            let lookup = results.lock().expect("results mutex poisoned");
            spec.depends_on
                .iter()
                .map(|dependency| {
                    lookup
                        .get(dependency)
                        .filter(|result| result.status == TaskStatus::Succeeded)
                        .map(|result| (dependency.clone(), result.summary.clone()))
                })
                .collect()
        };
        if let Some(predecessors) = predecessors {
            pending.remove(&child_id);
            ready.push_back(ReadyTask { spec, predecessors });
        }
    }
}

fn sort_ready(ready: &mut VecDeque<ReadyTask>, order: &HashMap<String, usize>) {
    let mut tasks: Vec<ReadyTask> = ready.drain(..).collect();
    tasks.sort_by_key(|task| order.get(&task.spec.id).copied().unwrap_or(usize::MAX));
    ready.extend(tasks);
}

/// Builds a [`TaskSpec`] for tests.
#[cfg(test)]
fn spec(id: &str, role: &str, depends_on: &[&str]) -> TaskSpec {
    TaskSpec {
        id: id.to_string(),
        role: role.to_string(),
        prompt: format!("do {id}"),
        depends_on: depends_on.iter().map(|id| (*id).to_string()).collect(),
        write_isolated: false,
        max_tokens: None,
        max_tool_calls: None,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::topology::SwarmTopologyKind;

    #[test]
    fn validate_accepts_a_diamond_and_rejects_malformed_graphs() {
        let diamond = vec![
            spec("a", "coder", &[]),
            spec("b", "coder", &["a"]),
            spec("c", "coder", &["a"]),
            spec("d", "reviewer", &["b", "c"]),
        ];
        TaskGraph::validate(&diamond).unwrap();

        let mut duplicate = diamond.clone();
        duplicate.push(spec("a", "coder", &[]));
        let error = TaskGraph::validate(&duplicate).unwrap_err();
        assert!(error.to_string().contains("duplicate"), "{error}");

        let unknown = vec![spec("a", "coder", &["missing"])];
        let error = TaskGraph::validate(&unknown).unwrap_err();
        assert!(error.to_string().contains("unknown"), "{error}");

        let cyclic = vec![spec("a", "coder", &["b"]), spec("b", "coder", &["a"])];
        let error = TaskGraph::validate(&cyclic).unwrap_err();
        assert!(error.to_string().contains("cycle"), "{error}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn runs_parallel_predecessors_before_their_dependent() {
        // A and B rendezvous at a barrier: neither finishes until the other is
        // running, which proves they execute concurrently. C then waits for
        // both and receives their summaries.
        let board = Arc::new(MessageBoard::new());
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let recorder = Arc::clone(&log);
        let specs = vec![
            spec("a", "researcher", &[]),
            spec("b", "researcher", &[]),
            spec("c", "writer", &["a", "b"]),
        ];
        let outcome = TeamOrchestrator::run_dag(
            "team",
            specs,
            2,
            None,
            Arc::clone(&board),
            move |request: TaskRequest| {
                let barrier = Arc::clone(&barrier);
                let recorder = Arc::clone(&recorder);
                async move {
                    recorder
                        .lock()
                        .unwrap()
                        .push(format!("start:{}", request.spec.id));
                    if request.spec.id != "c" {
                        barrier.wait().await;
                    }
                    let context: String = request
                        .predecessor_summaries
                        .iter()
                        .map(|(id, summary)| format!("{id}={summary}"))
                        .collect::<Vec<_>>()
                        .join(",");
                    recorder
                        .lock()
                        .unwrap()
                        .push(format!("end:{}:{context}", request.spec.id));
                    Ok(TaskExecution::new(
                        format!("summary of {}", request.spec.id),
                        4,
                    ))
                }
            },
        )
        .await
        .unwrap();

        assert_eq!(outcome.results.len(), 3);
        assert!(
            outcome
                .results
                .iter()
                .all(|result| result.status == TaskStatus::Succeeded)
        );
        assert_eq!(outcome.total_tokens, 12);
        assert_eq!(outcome.board_messages.len(), 6, "start + result per task");
        assert!(
            outcome
                .board_messages
                .iter()
                .any(|message| message.kind == MessageKind::Result
                    && message.body.contains("`c` finished"))
        );

        let entries = log.lock().unwrap().clone();
        let index = |entry: &str| entries.iter().position(|item| item == entry);
        let a_end = index("end:a:").unwrap();
        let b_end = index("end:b:").unwrap();
        let c_start = index("start:c").unwrap();
        let c_end = index("end:c:a=summary of a,b=summary of b").unwrap();
        assert!(a_end < c_start, "c must wait for a: {entries:?}");
        assert!(b_end < c_start, "c must wait for b: {entries:?}");
        assert!(c_end > c_start, "c must end after it starts: {entries:?}");
    }

    #[tokio::test]
    async fn failed_dependency_skips_downstream_tasks() {
        let board = Arc::new(MessageBoard::new());
        let started: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let recorder = Arc::clone(&started);
        let specs = vec![
            spec("a", "coder", &[]),
            spec("b", "coder", &["a"]),
            spec("c", "coder", &["b"]),
            spec("independent", "coder", &[]),
        ];
        let outcome = TeamOrchestrator::run_dag(
            "team",
            specs,
            2,
            None,
            Arc::clone(&board),
            move |request: TaskRequest| {
                let recorder = Arc::clone(&recorder);
                async move {
                    recorder.lock().unwrap().push(request.spec.id.clone());
                    if request.spec.id == "a" {
                        return Err(ZfError::Run("a exploded".to_string()));
                    }
                    Ok(TaskExecution::new("ok", 1))
                }
            },
        )
        .await
        .unwrap();

        let status_of = |id: &str| {
            outcome
                .results
                .iter()
                .find(|result| result.task_id == id)
                .unwrap()
                .status
        };
        assert_eq!(status_of("a"), TaskStatus::Failed);
        assert_eq!(status_of("b"), TaskStatus::Skipped);
        assert_eq!(status_of("c"), TaskStatus::Skipped);
        assert_eq!(status_of("independent"), TaskStatus::Succeeded);

        let ran = started.lock().unwrap().clone();
        assert!(ran.contains(&"a".to_string()));
        assert!(ran.contains(&"independent".to_string()));
        assert!(
            !ran.contains(&"b".to_string()),
            "b must be skipped: {ran:?}"
        );
        assert!(
            !ran.contains(&"c".to_string()),
            "c must be skipped: {ran:?}"
        );
    }

    #[tokio::test]
    async fn shared_token_budget_stops_remaining_tasks() {
        let board = Arc::new(MessageBoard::new());
        let started: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let recorder = Arc::clone(&started);
        let specs = vec![
            spec("a", "coder", &[]),
            spec("b", "coder", &["a"]),
            spec("c", "coder", &["b"]),
        ];
        // The chain runs strictly in order. Each task spends 10 tokens and
        // the limit is 10, so only `a` fits: once it lands the budget is
        // exhausted, `b` is cancelled, and `c` is skipped because its
        // dependency never ran.
        let outcome = TeamOrchestrator::run_dag(
            "team",
            specs,
            1,
            Some(10),
            Arc::clone(&board),
            move |request: TaskRequest| {
                let recorder = Arc::clone(&recorder);
                async move {
                    recorder.lock().unwrap().push(request.spec.id.clone());
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    Ok(TaskExecution::new("done", 10))
                }
            },
        )
        .await
        .unwrap();

        let succeeded: Vec<&str> = outcome
            .results
            .iter()
            .filter(|result| result.status == TaskStatus::Succeeded)
            .map(|result| result.task_id.as_str())
            .collect();
        assert_eq!(succeeded.len(), 1, "budget allows one task: {succeeded:?}");
        assert_eq!(outcome.total_tokens, 10);
        let status_of = |id: &str| {
            outcome
                .results
                .iter()
                .find(|result| result.task_id == id)
                .unwrap()
                .status
        };
        assert_eq!(status_of("a"), TaskStatus::Succeeded);
        assert_eq!(status_of("b"), TaskStatus::Cancelled);
        assert_eq!(status_of("c"), TaskStatus::Skipped);
        assert_eq!(
            started.lock().unwrap().len(),
            1,
            "cancelled tasks never start"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn early_termination_marker_skips_remaining_redundant_tasks() {
        let board = Arc::new(MessageBoard::new());
        let started: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let recorder = Arc::clone(&started);
        // Three independent tasks. Task `a` emits the marker and resolves the
        // team; `b` and `c` are redundant and must be cancelled without running
        // (concurrency 1 keeps scheduling deterministic: `a` runs first).
        let specs = vec![
            spec("a", "researcher", &[]),
            spec("b", "researcher", &[]),
            spec("c", "researcher", &[]),
        ];
        let outcome = TeamOrchestrator::run_team(
            "team",
            TeamSpec::new(specs).with_early_termination_marker("[RESOLVED]"),
            1,
            None,
            Arc::clone(&board),
            move |request: TaskRequest| {
                let recorder = Arc::clone(&recorder);
                async move {
                    recorder.lock().unwrap().push(request.spec.id.clone());
                    if request.spec.id == "a" {
                        return Ok(TaskExecution::new("found the answer [RESOLVED]", 5));
                    }
                    Ok(TaskExecution::new("redundant work", 5))
                }
            },
        )
        .await
        .unwrap();

        assert_eq!(outcome.results.len(), 3);
        let status_of = |id: &str| {
            outcome
                .results
                .iter()
                .find(|result| result.task_id == id)
                .unwrap()
                .status
        };
        assert_eq!(status_of("a"), TaskStatus::Succeeded);
        assert_eq!(status_of("b"), TaskStatus::Cancelled);
        assert_eq!(status_of("c"), TaskStatus::Cancelled);
        assert_eq!(
            outcome.cancelled_redundant_tasks, 2,
            "both remaining redundant tasks are counted as cancelled"
        );

        let ran = started.lock().unwrap().clone();
        assert_eq!(ran, vec!["a".to_string()], "only `a` should have run: {ran:?}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn team_run_task_board_topology_executes_dependencies_in_parallel() {
        // `a` and `b` have no dependencies so both should be claimed at once;
        // the barrier proves they ran concurrently. `c` depends on both and
        // must only start once they finished, receiving both result texts.
        let board = Arc::new(MessageBoard::new());
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let specs = vec![
            spec("a", "researcher", &[]),
            spec("b", "researcher", &[]),
            spec("c", "writer", &["a", "b"]),
        ];
        let outcome = TeamOrchestrator::run_team(
            "board-team",
            TeamSpec::new(specs).with_topology(SwarmTopologyKind::TaskBoard),
            2,
            None,
            Arc::clone(&board),
            move |request: TaskRequest| {
                let barrier = Arc::clone(&barrier);
                async move {
                    if request.spec.id != "c" {
                        barrier.wait().await;
                    }
                    let context: String = request
                        .predecessor_summaries
                        .iter()
                        .map(|(id, summary)| format!("{id}={summary}"))
                        .collect::<Vec<_>>()
                        .join(",");
                    let summary = if context.is_empty() {
                        format!("result of {}", request.spec.id)
                    } else {
                        format!("{} saw {context}", request.spec.id)
                    };
                    Ok(TaskExecution::new(summary, 4))
                }
            },
        )
        .await
        .unwrap();

        assert_eq!(outcome.results.len(), 3);
        for result in &outcome.results {
            assert_eq!(
                result.status,
                TaskStatus::Succeeded,
                "task {} failed: {:?}",
                result.task_id,
                result.error
            );
        }
        assert_eq!(outcome.total_tokens, 12);

        let result_of = |id: &str| {
            outcome
                .results
                .iter()
                .find(|result| result.task_id == id)
                .unwrap()
        };
        let c = result_of("c");
        assert!(
            c.summary.contains("a=result of a") && c.summary.contains("b=result of b"),
            "c must receive both predecessor results: {}",
            c.summary
        );
        assert_eq!(c.role, "writer");
        assert!(
            outcome
                .board_messages
                .iter()
                .any(|message| message.kind == MessageKind::Result
                    && message.body.contains("`c` finished")),
            "board must record completion"
        );
    }
}
