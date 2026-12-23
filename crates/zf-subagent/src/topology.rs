//! Pluggable multi-mode swarm topology, spontaneous execution-mode selection,
//! and infrastructure-aware swarm scheduling.
//!
//! Three coordination shapes are available to a parent run:
//!
//! * [`SwarmTopologyKind::TaskBoard`] — workers pull ready work from a shared,
//!   lease-based [`TaskBoard`]. Leases expire so a dead worker cannot starve the
//!   board, and blocked or cyclic dependencies surface through
//!   [`TaskBoard::detect_deadlocked_tasks`].
//! * [`SwarmTopologyKind::OrchestratorDag`] — a lead pre-plans the dependency
//!   graph and dispatches nodes with bounded concurrency. The
//!   [`HardwareHint`]-driven [`plan_swarm`] chooses this shape by default for
//!   parallel research work.
//! * [`SwarmTopologyKind::RecursiveSubagent`] — a worker spawns its own
//!   children, guarded by [`RecursiveDepthGuard`] so recursion terminates.
//!
//! [`recommend_execution_mode`] routes a goal spontaneously: exploratory
//! research goals run as a shared-context-free [`ExecutionMode::ResearchSwarm`],
//! while goals that mutate a repository run in a
//! [`ExecutionMode::LinearCodingWorktree`] with an isolated worktree per
//! worker.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

/// Which coordination shape a swarm uses to distribute work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwarmTopologyKind {
    /// Workers pull ready work from a shared lease-based board.
    TaskBoard,
    /// A lead pre-plans a dependency graph and dispatches ready nodes.
    OrchestratorDag,
    /// A worker recursively spawns its own child workers.
    RecursiveSubagent,
}

/// How a swarm's workers are expected to touch the repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    /// Read-only exploration: research, codebase analysis, audits. Workers
    /// share one checkout because nothing writes to it.
    ResearchSwarm,
    /// Mutating implementation work. Each worker gets an isolated worktree so
    /// edits cannot race.
    LinearCodingWorktree,
}

/// Spontaneously chooses an [`ExecutionMode`] from the goal text.
///
/// Research, codebase analysis, bug investigation, security audits, and
/// log/documentation exploration route to [`ExecutionMode::ResearchSwarm`];
/// implementation and repository mutation route to
/// [`ExecutionMode::LinearCodingWorktree`]. When a goal mentions both (for
/// example "investigate and fix the bug"), implementation keywords win because
/// a worker will write to the checkout.
pub fn recommend_execution_mode(goal: &str) -> ExecutionMode {
    let lower = goal.to_ascii_lowercase();
    let mut research_score = 0u32;
    let mut coding_score = 0u32;

    for keyword in RESEARCH_KEYWORDS {
        if lower.contains(keyword) {
            research_score += 1;
        }
    }
    for keyword in CODING_KEYWORDS {
        if lower.contains(keyword) {
            coding_score += 1;
        }
    }

    if coding_score > research_score {
        ExecutionMode::LinearCodingWorktree
    } else if research_score > 0 {
        ExecutionMode::ResearchSwarm
    } else {
        // A goal that matches neither set is most safely treated as mutating.
        ExecutionMode::LinearCodingWorktree
    }
}

const RESEARCH_KEYWORDS: &[&str] = &[
    "research",
    "investigate",
    "investigation",
    "analyze",
    "analyse",
    "analysis",
    "explore",
    "exploration",
    "audit",
    "security review",
    "codebase",
    "survey",
    "review the code",
    "understand",
    "debug",
    "root cause",
    "why does",
    "why is",
    "logs",
    "documentation",
    "compare",
];

const CODING_KEYWORDS: &[&str] = &[
    "implement",
    "implementation",
    "build",
    "write code",
    "edit",
    "refactor",
    "feature",
    "fix",
    "patch",
    "add support",
    "create",
    "scaffold",
    "migrate",
    "upgrade",
    "rename",
];

/// Lifecycle of one [`BoardTask`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoardTaskStatus {
    /// Ready to be claimed once its dependencies are all `Done`.
    Pending,
    /// Claimed by a worker for a bounded lease.
    Leased,
    /// Completed successfully.
    Done,
    /// Permanently failed (retries exhausted or explicitly failed).
    Failed,
}

/// One unit of work on a [`TaskBoard`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardTask {
    /// Unique id on the board.
    pub id: String,
    /// Short human-readable title.
    pub title: String,
    /// Full task description handed to the claiming worker.
    pub description: String,
    /// Ids of tasks that must be `Done` before this one can be claimed.
    pub depends_on: Vec<String>,
    /// Current lifecycle state.
    pub status: BoardTaskStatus,
    /// Worker currently holding the lease, if any.
    pub assignee: Option<String>,
    /// Absolute time in milliseconds at which the current lease expires.
    pub lease_expires_at_ms: Option<u64>,
    /// Number of times this task has been claimed.
    pub attempts: u32,
    /// Maximum number of claim attempts before the task is failed permanently.
    pub max_attempts: u32,
    /// Result text recorded on completion.
    pub result: Option<String>,
}

impl BoardTask {
    /// Creates a `Pending` task with the given id, title, description, and
    /// default retry budget.
    pub fn new(
        id: impl Into<String>,
        title: impl Into<String>,
        description: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            description: description.into(),
            depends_on: Vec::new(),
            status: BoardTaskStatus::Pending,
            assignee: None,
            lease_expires_at_ms: None,
            attempts: 0,
            max_attempts: 3,
            result: None,
        }
    }

    /// Sets the dependency list.
    pub fn with_depends_on(
        mut self,
        depends_on: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.depends_on = depends_on.into_iter().map(Into::into).collect();
        self
    }

    /// Sets the maximum number of claim attempts.
    pub fn with_max_attempts(mut self, max_attempts: u32) -> Self {
        self.max_attempts = max_attempts;
        self
    }
}

/// A lease-based, dependency-aware task board.
///
/// Workers call [`TaskBoard::claim_next`] to atomically take a ready task,
/// [`TaskBoard::heartbeat`] to extend their lease, and [`TaskBoard::complete`]
/// or [`TaskBoard::fail`] to release it. Leases that expire are reclaimed by
/// [`TaskBoard::reclaim_stale_leases`] (run automatically at the start of every
/// claim) so a crashed worker cannot starve the board.
#[derive(Debug, Default)]
pub struct TaskBoard {
    tasks: Vec<BoardTask>,
    index: HashMap<String, usize>,
}

impl TaskBoard {
    /// Creates an empty board.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a task, rejecting duplicate ids.
    pub fn add_task(&mut self, task: BoardTask) -> Result<(), String> {
        if self.index.contains_key(&task.id) {
            return Err(format!("task id already exists: {}", task.id));
        }
        let index = self.tasks.len();
        self.index.insert(task.id.clone(), index);
        self.tasks.push(task);
        Ok(())
    }

    /// Returns a task by id.
    pub fn get(&self, task_id: &str) -> Option<&BoardTask> {
        self.index.get(task_id).and_then(|&i| self.tasks.get(i))
    }

    /// Returns every task, in insertion order.
    pub fn tasks(&self) -> &[BoardTask] {
        &self.tasks
    }

    /// Claims the first ready `Pending` task for `worker_id`.
    ///
    /// A task is ready when all its `depends_on` ids are `Done`. Stale leases
    /// are reclaimed first so work abandoned by a dead worker becomes claimable
    /// again. On success the task becomes `Leased`, its `assignee` is set, its
    /// lease expires at `now_ms + lease_ttl_ms`, and `attempts` increments.
    pub fn claim_next(
        &mut self,
        worker_id: &str,
        now_ms: u64,
        lease_ttl_ms: u64,
    ) -> Option<BoardTask> {
        self.reclaim_stale_leases(now_ms);

        let done: HashSet<String> = self
            .tasks
            .iter()
            .filter(|task| task.status == BoardTaskStatus::Done)
            .map(|task| task.id.clone())
            .collect();

        let position = self.tasks.iter().position(|task| {
            task.status == BoardTaskStatus::Pending
                && task.depends_on.iter().all(|dep| done.contains(dep))
        })?;

        let task = &mut self.tasks[position];
        task.status = BoardTaskStatus::Leased;
        task.assignee = Some(worker_id.to_string());
        task.lease_expires_at_ms = Some(now_ms.saturating_add(lease_ttl_ms));
        task.attempts = task.attempts.saturating_add(1);
        Some(task.clone())
    }

    /// Extends the lease on `task_id` if it is currently leased by `worker_id`.
    pub fn heartbeat(
        &mut self,
        task_id: &str,
        worker_id: &str,
        now_ms: u64,
        lease_ttl_ms: u64,
    ) -> bool {
        let Some(&index) = self.index.get(task_id) else {
            return false;
        };
        let task = &mut self.tasks[index];
        if task.status != BoardTaskStatus::Leased || task.assignee.as_deref() != Some(worker_id) {
            return false;
        }
        task.lease_expires_at_ms = Some(now_ms.saturating_add(lease_ttl_ms));
        true
    }

    /// Completes `task_id` if it is leased by `worker_id`.
    pub fn complete(&mut self, task_id: &str, worker_id: &str, result: String) -> bool {
        let Some(&index) = self.index.get(task_id) else {
            return false;
        };
        let task = &mut self.tasks[index];
        if task.status != BoardTaskStatus::Leased || task.assignee.as_deref() != Some(worker_id) {
            return false;
        }
        task.status = BoardTaskStatus::Done;
        task.assignee = None;
        task.lease_expires_at_ms = None;
        task.result = Some(result);
        true
    }

    /// Reports a failure for `task_id` if it is leased by `worker_id`.
    ///
    /// If the task still has attempts remaining it returns to `Pending` so a
    /// worker can retry it; otherwise it becomes `Failed` permanently. The
    /// failure `reason` is recorded on the task's `result`.
    pub fn fail(&mut self, task_id: &str, worker_id: &str, reason: String) -> bool {
        let Some(&index) = self.index.get(task_id) else {
            return false;
        };
        let task = &mut self.tasks[index];
        if task.status != BoardTaskStatus::Leased || task.assignee.as_deref() != Some(worker_id) {
            return false;
        }
        task.assignee = None;
        task.lease_expires_at_ms = None;
        task.result = Some(reason);
        if task.attempts >= task.max_attempts {
            task.status = BoardTaskStatus::Failed;
        } else {
            task.status = BoardTaskStatus::Pending;
        }
        true
    }

    /// Reclaims every `Leased` task whose lease has expired at `now_ms`.
    ///
    /// Expired tasks return to `Pending` for another worker, or become `Failed`
    /// if they have no attempts left. Returns the reclaimed task ids in board
    /// order. This is the starvation/deadlock watchdog: a worker that dies
    /// holding a lease cannot block its dependents forever.
    pub fn reclaim_stale_leases(&mut self, now_ms: u64) -> Vec<String> {
        let mut reclaimed = Vec::new();
        for task in &mut self.tasks {
            if task.status != BoardTaskStatus::Leased {
                continue;
            }
            let Some(expires_at) = task.lease_expires_at_ms else {
                continue;
            };
            if expires_at > now_ms {
                continue;
            }
            task.assignee = None;
            task.lease_expires_at_ms = None;
            if task.attempts >= task.max_attempts {
                task.status = BoardTaskStatus::Failed;
                task.result
                    .get_or_insert_with(|| "lease expired after final attempt".to_string());
            } else {
                task.status = BoardTaskStatus::Pending;
            }
            reclaimed.push(task.id.clone());
        }
        reclaimed
    }

    /// Returns the ids of `Pending` tasks that can never become ready.
    ///
    /// A task is blocked if any dependency is `Failed` or missing from the
    /// board, or if it depends (directly or transitively) on a dependency
    /// cycle. `Pending` tasks that are merely waiting on `Leased` or `Done`
    /// work are not deadlocked.
    pub fn detect_deadlocked_tasks(&self) -> Vec<String> {
        let failed: HashSet<&str> = self
            .tasks
            .iter()
            .filter(|task| task.status == BoardTaskStatus::Failed)
            .map(|task| task.id.as_str())
            .collect();

        // Bad direct dependencies make a Pending task immediately blocked.
        let mut deadlocked: HashSet<usize> = HashSet::new();
        for (position, task) in self.tasks.iter().enumerate() {
            if task.status != BoardTaskStatus::Pending {
                continue;
            }
            if task
                .depends_on
                .iter()
                .any(|dep| failed.contains(dep.as_str()) || !self.index.contains_key(dep))
            {
                deadlocked.insert(position);
            }
        }

        // Edges between Pending tasks: dependency -> dependent.
        let nodes: Vec<usize> = self
            .tasks
            .iter()
            .enumerate()
            .filter(|(_, task)| task.status == BoardTaskStatus::Pending)
            .map(|(position, _)| position)
            .collect();
        let mut indegree: HashMap<usize, usize> = HashMap::new();
        let mut dependents: HashMap<usize, Vec<usize>> = HashMap::new();
        for &position in &nodes {
            indegree.insert(position, 0);
        }
        for &position in &nodes {
            let task = &self.tasks[position];
            for dep in &task.depends_on {
                let Some(&dep_position) = self.index.get(dep) else {
                    continue;
                };
                if self.tasks[dep_position].status != BoardTaskStatus::Pending {
                    continue;
                }
                *indegree.get_mut(&position).expect("pending node") += 1;
                dependents.entry(dep_position).or_default().push(position);
            }
        }

        // Kahn's algorithm peels off every task not on a cycle.
        let mut ready: VecDeque<usize> = indegree
            .iter()
            .filter(|&(_, &degree)| degree == 0)
            .map(|(&position, _)| position)
            .collect();
        let mut peeled: HashSet<usize> = HashSet::new();
        while let Some(position) = ready.pop_front() {
            peeled.insert(position);
            if let Some(children) = dependents.get(&position) {
                for &child in children {
                    let degree = indegree.get_mut(&child).expect("pending node");
                    *degree = degree.saturating_sub(1);
                    if *degree == 0 {
                        ready.push_back(child);
                    }
                }
            }
        }

        // Anything that the peel could not remove is on a cycle.
        let cycle_nodes: HashSet<usize> = nodes
            .iter()
            .copied()
            .filter(|position| !peeled.contains(position))
            .collect();

        // Propagate deadlock to every Pending descendant of a cycle or a
        // directly blocked task.
        let mut queue: VecDeque<usize> = cycle_nodes
            .iter()
            .copied()
            .chain(deadlocked.iter().copied())
            .collect();
        while let Some(position) = queue.pop_front() {
            if let Some(children) = dependents.get(&position) {
                for &child in children {
                    if deadlocked.insert(child) {
                        queue.push_back(child);
                    }
                }
            }
        }
        deadlocked.extend(cycle_nodes);

        let mut ids: Vec<String> = nodes
            .into_iter()
            .filter(|position| deadlocked.contains(position))
            .map(|position| self.tasks[position].id.clone())
            .collect();
        ids.sort();
        ids.dedup();
        ids
    }
}

/// A thread-safe wrapper around [`TaskBoard`].
#[derive(Debug, Default, Clone)]
pub struct SharedTaskBoard {
    board: Arc<Mutex<TaskBoard>>,
}

impl SharedTaskBoard {
    /// Creates an empty shared board.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a task, rejecting duplicate ids.
    pub fn add_task(&self, task: BoardTask) -> Result<(), String> {
        self.board
            .lock()
            .expect("task board mutex poisoned")
            .add_task(task)
    }

    /// Claims the next ready task for `worker_id`.
    pub fn claim_next(&self, worker_id: &str, now_ms: u64, lease_ttl_ms: u64) -> Option<BoardTask> {
        self.board
            .lock()
            .expect("task board mutex poisoned")
            .claim_next(worker_id, now_ms, lease_ttl_ms)
    }

    /// Extends the lease on `task_id` if held by `worker_id`.
    pub fn heartbeat(
        &self,
        task_id: &str,
        worker_id: &str,
        now_ms: u64,
        lease_ttl_ms: u64,
    ) -> bool {
        self.board
            .lock()
            .expect("task board mutex poisoned")
            .heartbeat(task_id, worker_id, now_ms, lease_ttl_ms)
    }

    /// Marks `task_id` done if leased by `worker_id`.
    pub fn complete(&self, task_id: &str, worker_id: &str, result: String) -> bool {
        self.board
            .lock()
            .expect("task board mutex poisoned")
            .complete(task_id, worker_id, result)
    }

    /// Reports failure on `task_id` if leased by `worker_id`.
    pub fn fail(&self, task_id: &str, worker_id: &str, reason: String) -> bool {
        self.board
            .lock()
            .expect("task board mutex poisoned")
            .fail(task_id, worker_id, reason)
    }

    /// Reclaims stale leases at `now_ms`.
    pub fn reclaim_stale_leases(&self, now_ms: u64) -> Vec<String> {
        self.board
            .lock()
            .expect("task board mutex poisoned")
            .reclaim_stale_leases(now_ms)
    }

    /// Returns the ids of deadlocked tasks.
    pub fn detect_deadlocked_tasks(&self) -> Vec<String> {
        self.board
            .lock()
            .expect("task board mutex poisoned")
            .detect_deadlocked_tasks()
    }

    /// Returns the current lifecycle status of `task_id`, or `None` when the
    /// id is not registered.
    pub fn task_status(&self, task_id: &str) -> Option<BoardTaskStatus> {
        self.board
            .lock()
            .expect("task board mutex poisoned")
            .get(task_id)
            .map(|task| task.status)
    }

    /// Returns the recorded result text of `task_id`, if any.
    pub fn get_result(&self, task_id: &str) -> Option<String> {
        self.board
            .lock()
            .expect("task board mutex poisoned")
            .get(task_id)
            .and_then(|task| task.result.clone())
    }

    /// Returns a snapshot of every task.
    pub fn tasks(&self) -> Vec<BoardTask> {
        self.board
            .lock()
            .expect("task board mutex poisoned")
            .tasks
            .clone()
    }
}

/// Bounds how deep recursive subagent spawning may go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecursiveDepthGuard {
    /// Current recursion depth.
    pub current_depth: usize,
    /// Maximum allowed recursion depth.
    pub max_depth: usize,
}

impl RecursiveDepthGuard {
    /// Creates a guard at depth 0.
    pub fn new(max_depth: usize) -> Self {
        Self {
            current_depth: 0,
            max_depth,
        }
    }

    /// Returns whether another child may be spawned
    /// (`current_depth < max_depth`).
    pub fn can_spawn(&self) -> bool {
        self.current_depth < self.max_depth
    }

    /// Returns a guard one level deeper, or `None` if the limit is reached.
    pub fn descend(&self) -> Option<Self> {
        if !self.can_spawn() {
            return None;
        }
        Some(Self {
            current_depth: self.current_depth + 1,
            max_depth: self.max_depth,
        })
    }
}

/// Physical memory layout of the host's accelerator, which changes how a
/// swarm's concurrency should be sized.
///
/// * [`AcceleratorProfile::AppleUnified`] — CPU and GPU share one unified
///   memory pool, so every concurrent local worker competes with the OS and
///   the model for that same pool.
/// * [`AcceleratorProfile::NvidiaCuda`] — dedicated VRAM is decoupled from
///   host system RAM, so host-RAM worktree concurrency and VRAM-resident GPU
///   workers scale independently.
/// * [`AcceleratorProfile::CpuOnly`] — no local accelerator; everything competes
///   for host CPU and RAM.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AcceleratorProfile {
    /// Apple Silicon unified memory shared by CPU and GPU.
    AppleUnified { unified_memory_gb: f64 },
    /// Discrete NVIDIA GPU: dedicated VRAM separate from host system RAM.
    NvidiaCuda { vram_gb: f64, system_ram_gb: f64 },
    /// No local accelerator.
    CpuOnly { system_ram_gb: f64 },
}

/// Observed local infrastructure used to size a swarm.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HardwareHint {
    /// Logical CPU cores available.
    pub cpu_cores: usize,
    /// Available memory in gigabytes.
    pub available_memory_gb: f64,
    /// Local workers already busy with other work.
    pub active_local_workers: usize,
    /// Hard cap on concurrent remote API calls.
    pub remote_api_concurrency_cap: usize,
    /// Optional accelerator memory layout. `None` falls back to
    /// [`AcceleratorProfile::CpuOnly`] using `available_memory_gb`.
    #[serde(default)]
    pub accelerator: Option<AcceleratorProfile>,
}

/// The concrete plan [`plan_swarm`] produces.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SwarmSchedulePlan {
    /// Coordination shape chosen for the swarm.
    pub topology: SwarmTopologyKind,
    /// Execution mode recommended for the goal.
    pub mode: ExecutionMode,
    /// Maximum workers allowed to run concurrently.
    pub max_concurrency: usize,
    /// Whether each worker gets an isolated worktree.
    pub use_worktree_isolation: bool,
    /// Whether static prefix caching can be shared across workers.
    pub share_static_prefix: bool,
    /// Label of the physical scheduling model applied:
    /// `"apple_unified_metal"`, `"nvidia_cuda_discrete"`, or `"cpu_only"`.
    pub optimization_profile: String,
    /// Human-readable notes explaining the scheduling decisions and any
    /// hardware-specific tradeoffs.
    pub scheduling_notes: Vec<String>,
}

impl AcceleratorProfile {
    /// Stable label describing the scheduling profile for this layout.
    pub fn optimization_profile(&self) -> &'static str {
        match self {
            Self::AppleUnified { .. } => "apple_unified_metal",
            Self::NvidiaCuda { .. } => "nvidia_cuda_discrete",
            Self::CpuOnly { .. } => "cpu_only",
        }
    }
}

/// Plans a swarm schedule from the goal and observed hardware.
///
/// Sizing is accelerator-aware:
///
/// * **Apple unified memory** — the CPU and GPU share one pool, so the plan
///   reserves `active_local_workers * 2.5 GB + 4 GB` OS headroom from the
///   unified pool, allows one concurrent swarm slot per ~3.5 GB remaining
///   unified memory, and caps the result by free CPU cores and the remote API
///   cap (floor 1).
/// * **NVIDIA CUDA** — dedicated VRAM is decoupled from host RAM. Host-RAM
///   worktree concurrency scales from `system_ram_gb / 3.0` capped by free
///   CPU cores; the dedicated VRAM headroom is reported so local CUDA/vLLM
///   Automatic Prefix Caching is noted when `vram_gb >= 12.0` without
///   penalizing host-RAM concurrency.
/// * **CPU only** — a conservative
///   `min(free_cpus, system_ram_gb / 4.0)` budget.
///
/// In every case the result is capped by `remote_api_concurrency_cap` and
/// floored at 1. Worktree isolation is enabled for
/// [`ExecutionMode::LinearCodingWorktree`], and static prefix sharing is
/// enabled whenever more than one worker runs concurrently.
pub fn plan_swarm(
    goal: &str,
    preferred_topology: Option<SwarmTopologyKind>,
    hw: &HardwareHint,
) -> SwarmSchedulePlan {
    let mode = recommend_execution_mode(goal);
    let topology = preferred_topology.unwrap_or(match mode {
        ExecutionMode::ResearchSwarm => SwarmTopologyKind::OrchestratorDag,
        ExecutionMode::LinearCodingWorktree => SwarmTopologyKind::TaskBoard,
    });

    let accelerator = hw
        .accelerator
        .clone()
        .unwrap_or(AcceleratorProfile::CpuOnly {
            system_ram_gb: hw.available_memory_gb,
        });
    let free_cpus = hw.cpu_cores.saturating_sub(hw.active_local_workers);
    let mut notes: Vec<String> = Vec::new();

    let budget: usize = match &accelerator {
        AcceleratorProfile::AppleUnified { unified_memory_gb } => {
            let unified = unified_memory_gb.max(0.0);
            let reserved_local = (hw.active_local_workers as f64) * 2.5;
            let os_headroom = 4.0;
            let remaining = (unified - reserved_local - os_headroom).max(0.0);
            let memory_slots = (remaining / 3.5).floor() as usize;
            notes.push(format!(
                "Apple unified memory: {unified:.1} GB shared by CPU+GPU; reserved \
                 {reserved_local:.1} GB for {} active local worker(s) and {os_headroom:.1} GB OS \
                 headroom leaves {remaining:.1} GB (~{memory_slots} slot(s) at 3.5 GB each)",
                hw.active_local_workers
            ));
            notes.push(
                "Unified-pool contention: local Metal/MLX workers draw from the same memory as \
                 the OS and each other; Metal/MLX shares a prefix KV cache across co-resident \
                 workers on the same Metal device"
                    .to_string(),
            );
            free_cpus.min(memory_slots)
        }
        AcceleratorProfile::NvidiaCuda {
            vram_gb,
            system_ram_gb,
        } => {
            let vram = vram_gb.max(0.0);
            let ram_slots = (system_ram_gb.max(0.0) / 3.0).floor() as usize;
            let host_budget = free_cpus.min(ram_slots);
            notes.push(format!(
                "NVIDIA CUDA discrete: dedicated {vram:.1} GB VRAM decoupled from \
                 {system_ram_gb:.1} GB host RAM; host-RAM worktree concurrency scales as \
                 {system_ram_gb:.1}/3.0 (~{ram_slots} slot(s)) capped by {free_cpus} free CPU \
                 core(s) -> {host_budget} slot(s)"
            ));
            if vram >= 12.0 {
                notes.push(format!(
                    "Dedicated VRAM headroom ({vram:.1} GB) available for local CUDA/vLLM \
                     Automatic Prefix Caching without reducing host-RAM worktree concurrency"
                ));
            } else {
                notes.push(format!(
                    "Dedicated VRAM ({vram:.1} GB) is below the 12 GB APC threshold; local \
                     CUDA/vLLM prefix caching stays off, cloud worktree concurrency unaffected"
                ));
            }
            host_budget
        }
        AcceleratorProfile::CpuOnly { system_ram_gb } => {
            let ram_slots = (system_ram_gb.max(0.0) / 4.0).floor() as usize;
            let host_budget = free_cpus.min(ram_slots);
            notes.push(format!(
                "CPU-only: {free_cpus} free core(s) and {system_ram_gb:.1} GB RAM \
                 ({system_ram_gb:.1}/4.0 ~{ram_slots} slot(s)) -> {host_budget} slot(s)"
            ));
            host_budget
        }
    };

    let capped = budget.min(hw.remote_api_concurrency_cap);
    let max_concurrency = capped.max(1);
    if hw.remote_api_concurrency_cap < budget {
        notes.push(format!(
            "Remote API concurrency cap ({}) limits slots from {budget} to {max_concurrency}",
            hw.remote_api_concurrency_cap
        ));
    }
    if max_concurrency > 1 {
        notes.push(format!(
            "Static prefix sharing enabled across {max_concurrency} concurrent workers"
        ));
    }

    SwarmSchedulePlan {
        topology,
        mode,
        max_concurrency,
        use_worktree_isolation: mode == ExecutionMode::LinearCodingWorktree,
        share_static_prefix: max_concurrency > 1,
        optimization_profile: accelerator.optimization_profile().to_string(),
        scheduling_notes: notes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn board_with(tasks: Vec<BoardTask>) -> TaskBoard {
        let mut board = TaskBoard::new();
        for task in tasks {
            board.add_task(task).expect("unique task id");
        }
        board
    }

    #[test]
    fn recommend_mode_routes_research_goals_to_research_swarm() {
        for goal in [
            "Research the codebase to understand how auth works",
            "Investigate this bug and find the root cause",
            "Security audit of the HTTP layer",
            "Analyze the logs and documentation for anomalies",
        ] {
            assert_eq!(
                recommend_execution_mode(goal),
                ExecutionMode::ResearchSwarm,
                "goal: {goal}"
            );
        }
    }

    #[test]
    fn recommend_mode_routes_implementation_goals_to_coding_worktree() {
        for goal in [
            "Implement a rate limiter middleware",
            "Refactor the parser and add tests",
            "Build the new feature flag system",
            "Fix the off-by-one bug and patch it",
        ] {
            assert_eq!(
                recommend_execution_mode(goal),
                ExecutionMode::LinearCodingWorktree,
                "goal: {goal}"
            );
        }
    }

    #[test]
    fn add_task_rejects_duplicate_ids() {
        let mut board = board_with(vec![BoardTask::new("a", "t", "d")]);
        let err = board
            .add_task(BoardTask::new("a", "t2", "d2"))
            .expect_err("duplicate id must be rejected");
        assert!(err.contains('a'));
        assert_eq!(board.tasks().len(), 1);
    }

    #[test]
    fn claim_respects_dependency_order_and_marks_done() {
        let mut board = board_with(vec![
            BoardTask::new("a", "first", "d"),
            BoardTask::new("b", "second", "d").with_depends_on(["a"]),
        ]);

        let first = board.claim_next("w1", 1_000, 500).expect("a claimable");
        assert_eq!(first.id, "a");
        assert_eq!(first.status, BoardTaskStatus::Leased);
        assert_eq!(first.assignee.as_deref(), Some("w1"));
        assert_eq!(first.lease_expires_at_ms, Some(1_500));
        assert_eq!(first.attempts, 1);

        // `b` is blocked until `a` is Done.
        assert!(board.claim_next("w1", 1_001, 500).is_none());

        assert!(board.complete("a", "w1", "ok".to_string()));
        assert_eq!(board.get("a").unwrap().status, BoardTaskStatus::Done);

        let second = board.claim_next("w1", 1_002, 500).expect("b claimable");
        assert_eq!(second.id, "b");
    }

    #[test]
    fn heartbeat_extends_lease_only_for_holder() {
        let mut board = board_with(vec![BoardTask::new("a", "t", "d")]);
        let claimed = board.claim_next("w1", 1_000, 500).unwrap();
        assert_eq!(claimed.lease_expires_at_ms, Some(1_500));

        assert!(!board.heartbeat("a", "w2", 1_200, 500));
        assert!(board.heartbeat("a", "w1", 1_400, 500));
        assert_eq!(board.get("a").unwrap().lease_expires_at_ms, Some(1_900));

        // Extended lease has not expired at 1_800.
        assert!(board.reclaim_stale_leases(1_800).is_empty());
    }

    #[test]
    fn stale_lease_is_reclaimed_and_reclaimed_then_reclaimable() {
        let mut board = board_with(vec![
            BoardTask::new("a", "t", "d").with_max_attempts(2),
            BoardTask::new("b", "t", "d").with_depends_on(["a"]),
        ]);
        let claimed = board.claim_next("w1", 1_000, 500).unwrap();
        assert_eq!(claimed.id, "a");

        // Before expiry nothing is reclaimed.
        assert!(board.reclaim_stale_leases(1_499).is_empty());

        // At expiry the dead worker's lease is taken back.
        assert_eq!(board.reclaim_stale_leases(1_500), vec!["a".to_string()]);
        let task = board.get("a").unwrap();
        assert_eq!(task.status, BoardTaskStatus::Pending);
        assert!(task.assignee.is_none());
        assert!(task.lease_expires_at_ms.is_none());

        // Another worker can claim it; attempts increments from 1 to 2.
        let reclaim_claim = board.claim_next("w2", 1_600, 500).unwrap();
        assert_eq!(reclaim_claim.id, "a");
        assert_eq!(reclaim_claim.attempts, 2);

        // With max_attempts(2) exhausted, the next expiry fails permanently.
        assert_eq!(board.reclaim_stale_leases(2_100), vec!["a".to_string()]);
        assert_eq!(board.get("a").unwrap().status, BoardTaskStatus::Failed);
        assert!(board.detect_deadlocked_tasks().contains(&"b".to_string()));
    }

    #[test]
    fn fail_retries_until_max_attempts_then_permanently_fails() {
        let mut board = board_with(vec![
            BoardTask::new("a", "t", "d").with_max_attempts(2),
            BoardTask::new("b", "t", "d").with_depends_on(["a"]),
        ]);

        // Attempt 1 fails -> back to Pending.
        board.claim_next("w1", 1_000, 500).unwrap();
        assert!(board.fail("a", "w1", "boom".to_string()));
        assert_eq!(board.get("a").unwrap().status, BoardTaskStatus::Pending);
        assert_eq!(board.get("a").unwrap().result.as_deref(), Some("boom"));

        // Attempt 2 fails -> permanent Failed.
        board.claim_next("w1", 1_100, 500).unwrap();
        assert!(board.fail("a", "w1", "boom again".to_string()));
        assert_eq!(board.get("a").unwrap().status, BoardTaskStatus::Failed);

        // `b` can no longer be claimed and is reported deadlocked.
        assert!(board.claim_next("w1", 1_200, 500).is_none());
        assert_eq!(board.detect_deadlocked_tasks(), vec!["b".to_string()]);
    }

    #[test]
    fn completion_and_failure_require_current_lease_holder() {
        let mut board = board_with(vec![BoardTask::new("a", "t", "d")]);
        board.claim_next("w1", 1_000, 500).unwrap();

        assert!(!board.complete("a", "w2", "nope".to_string()));
        assert!(!board.fail("a", "w2", "nope".to_string()));
        assert_eq!(board.get("a").unwrap().status, BoardTaskStatus::Leased);

        assert!(board.fail("a", "w1", "ok".to_string()));
    }

    #[test]
    fn detect_deadlocked_tasks_finds_cycles_and_their_dependents() {
        let mut board = board_with(vec![
            BoardTask::new("x", "t", "d").with_depends_on(["y"]),
            BoardTask::new("y", "t", "d").with_depends_on(["x"]),
            BoardTask::new("z", "t", "d").with_depends_on(["y"]),
            BoardTask::new("ok", "t", "d"),
        ]);

        let deadlocked = board.detect_deadlocked_tasks();
        assert_eq!(
            deadlocked,
            vec!["x".to_string(), "y".to_string(), "z".to_string()]
        );

        // A healthy independent task is still claimable.
        let claimed = board.claim_next("w1", 1_000, 500).unwrap();
        assert_eq!(claimed.id, "ok");
        assert!(board.claim_next("w1", 1_100, 500).is_none());
    }

    #[test]
    fn leased_and_done_dependencies_are_not_reported_deadlocked() {
        let mut board = board_with(vec![
            BoardTask::new("a", "t", "d"),
            BoardTask::new("b", "t", "d").with_depends_on(["a"]),
        ]);
        board.claim_next("w1", 1_000, 500).unwrap();
        assert!(board.detect_deadlocked_tasks().is_empty());

        board.complete("a", "w1", "ok".to_string());
        assert!(board.detect_deadlocked_tasks().is_empty());
    }

    #[test]
    fn missing_dependency_is_detected_as_deadlocked() {
        let board = board_with(vec![
            BoardTask::new("a", "t", "d").with_depends_on(["ghost"]),
        ]);
        assert_eq!(board.detect_deadlocked_tasks(), vec!["a".to_string()]);
    }

    #[test]
    fn recursive_depth_guard_stops_at_max_depth() {
        let root = RecursiveDepthGuard::new(3);
        assert!(root.can_spawn());

        let level1 = root.descend().expect("depth 1");
        assert_eq!(level1.current_depth, 1);
        let level2 = level1.descend().expect("depth 2");
        let level3 = level2.descend().expect("depth 3");

        assert!(!level3.can_spawn());
        assert!(level3.descend().is_none());

        let zero = RecursiveDepthGuard::new(0);
        assert!(!zero.can_spawn());
        assert!(zero.descend().is_none());
    }

    #[test]
    fn plan_swarm_scales_concurrency_with_hardware() {
        let hw = HardwareHint {
            cpu_cores: 8,
            available_memory_gb: 16.0,
            active_local_workers: 1,
            remote_api_concurrency_cap: 10,
            accelerator: None,
        };
        let plan = plan_swarm("Research the codebase", None, &hw);
        assert_eq!(plan.mode, ExecutionMode::ResearchSwarm);
        // CpuOnly fallback: 8 cores - 1 active = 7 free, 16/4.0 = 4 slots,
        // cap 10 -> 4.
        assert_eq!(plan.max_concurrency, 4);
        assert_eq!(plan.optimization_profile, "cpu_only");
        assert!(!plan.use_worktree_isolation);
        assert!(plan.share_static_prefix);
    }

    #[test]
    fn plan_swarm_respects_remote_api_cap_and_memory() {
        let capped = HardwareHint {
            cpu_cores: 32,
            available_memory_gb: 64.0,
            active_local_workers: 0,
            remote_api_concurrency_cap: 3,
            accelerator: None,
        };
        let plan = plan_swarm("Research and audit", None, &capped);
        assert_eq!(plan.max_concurrency, 3);
        assert!(
            plan.scheduling_notes
                .iter()
                .any(|note| note.contains("Remote API concurrency cap"))
        );

        let memory_bound = HardwareHint {
            cpu_cores: 32,
            available_memory_gb: 2.4,
            active_local_workers: 0,
            remote_api_concurrency_cap: 100,
            accelerator: None,
        };
        let plan = plan_swarm("Research and audit", None, &memory_bound);
        // 2.4/4.0 = 0 memory slots, floored at 1.
        assert_eq!(plan.max_concurrency, 1);
        assert!(
            plan.scheduling_notes
                .iter()
                .any(|note| note.contains("CPU-only"))
        );
    }

    #[test]
    fn plan_swarm_always_allows_at_least_one_worker_and_disables_prefix_when_single() {
        let busy = HardwareHint {
            cpu_cores: 4,
            available_memory_gb: 8.0,
            active_local_workers: 100,
            remote_api_concurrency_cap: 0,
            accelerator: None,
        };
        let plan = plan_swarm(
            "Implement a feature",
            Some(SwarmTopologyKind::RecursiveSubagent),
            &busy,
        );
        assert_eq!(plan.mode, ExecutionMode::LinearCodingWorktree);
        assert_eq!(plan.topology, SwarmTopologyKind::RecursiveSubagent);
        assert_eq!(plan.max_concurrency, 1);
        assert!(plan.use_worktree_isolation);
        assert!(!plan.share_static_prefix);
    }

    #[test]
    fn plan_swarm_uses_default_topology_and_worktree_for_coding() {
        let hw = HardwareHint {
            cpu_cores: 8,
            available_memory_gb: 8.0,
            active_local_workers: 0,
            remote_api_concurrency_cap: 4,
            accelerator: None,
        };
        let plan = plan_swarm("Implement the parser refactor", None, &hw);
        assert_eq!(plan.mode, ExecutionMode::LinearCodingWorktree);
        assert_eq!(plan.topology, SwarmTopologyKind::TaskBoard);
        // 8/4.0 = 2 memory slots, cap 4 -> 2.
        assert_eq!(plan.max_concurrency, 2);
        assert!(plan.use_worktree_isolation);
        assert!(plan.share_static_prefix);
    }

    #[test]
    fn plan_swarm_applies_distinct_apple_unified_vs_nvidia_discrete_rules() {
        // Apple M5: 10 cores, 32 GB unified memory, 2 active local workers.
        let apple = HardwareHint {
            cpu_cores: 10,
            available_memory_gb: 32.0,
            active_local_workers: 2,
            remote_api_concurrency_cap: 10,
            accelerator: Some(AcceleratorProfile::AppleUnified {
                unified_memory_gb: 32.0,
            }),
        };
        // Windows RTX 5070 Ti: 16 cores, 16 GB dedicated VRAM + 64 GB system RAM.
        let nvidia = HardwareHint {
            cpu_cores: 16,
            available_memory_gb: 64.0,
            active_local_workers: 2,
            remote_api_concurrency_cap: 10,
            accelerator: Some(AcceleratorProfile::NvidiaCuda {
                vram_gb: 16.0,
                system_ram_gb: 64.0,
            }),
        };

        let apple_plan = plan_swarm("Research the codebase", None, &apple);
        let nvidia_plan = plan_swarm("Research the codebase", None, &nvidia);

        assert_eq!(apple_plan.optimization_profile, "apple_unified_metal");
        assert_eq!(nvidia_plan.optimization_profile, "nvidia_cuda_discrete");

        // Apple: 32 - 2*2.5 - 4.0 = 23.0 GB remaining; 23.0/3.5 = 6 slots;
        // free cpus = 10-2 = 8; cap 10 -> 6.
        assert_eq!(apple_plan.max_concurrency, 6);
        assert!(
            apple_plan
                .scheduling_notes
                .iter()
                .any(|note| note.contains("Unified-pool contention")),
            "notes: {:?}",
            apple_plan.scheduling_notes
        );
        assert!(
            apple_plan
                .scheduling_notes
                .iter()
                .any(|note| note.contains("Metal/MLX"))
        );

        // NVIDIA: host RAM 64/3.0 = 21 slots, free cpus = 16-2 = 14, cap 10 -> 10;
        // dedicated 16 GB VRAM (>= 12 GB) enables local CUDA/vLLM APC without
        // penalizing host-RAM worktree concurrency.
        assert_eq!(nvidia_plan.max_concurrency, 10);
        assert!(
            nvidia_plan
                .scheduling_notes
                .iter()
                .any(|note| note.contains("Automatic Prefix Caching"))
        );
        assert!(
            nvidia_plan
                .scheduling_notes
                .iter()
                .any(|note| note.contains("VRAM") && note.contains("host RAM"))
        );

        // The two schedules must be observably distinct.
        assert_ne!(
            apple_plan.optimization_profile,
            nvidia_plan.optimization_profile
        );
        assert_ne!(apple_plan.max_concurrency, nvidia_plan.max_concurrency);
        assert_ne!(apple_plan.scheduling_notes, nvidia_plan.scheduling_notes);
    }

    #[test]
    fn plan_swarm_apple_unified_floors_when_memory_exhausted() {
        let tight = HardwareHint {
            cpu_cores: 10,
            available_memory_gb: 16.0,
            active_local_workers: 2,
            remote_api_concurrency_cap: 8,
            accelerator: Some(AcceleratorProfile::AppleUnified {
                unified_memory_gb: 12.0,
            }),
        };
        let plan = plan_swarm("Research the codebase", None, &tight);
        assert_eq!(plan.optimization_profile, "apple_unified_metal");
        // 12 - 5 - 4 = 3.0 GB remaining -> 0 slots -> floor 1.
        assert_eq!(plan.max_concurrency, 1);
        assert!(!plan.share_static_prefix);
    }

    #[test]
    fn plan_swarm_nvidia_below_apc_threshold_notes_apc_off() {
        let small = HardwareHint {
            cpu_cores: 8,
            available_memory_gb: 32.0,
            active_local_workers: 0,
            remote_api_concurrency_cap: 8,
            accelerator: Some(AcceleratorProfile::NvidiaCuda {
                vram_gb: 8.0,
                system_ram_gb: 32.0,
            }),
        };
        let plan = plan_swarm("Research the codebase", None, &small);
        assert_eq!(plan.optimization_profile, "nvidia_cuda_discrete");
        // 32/3.0 = 10 slots, free cpus 8, cap 8 -> 8.
        assert_eq!(plan.max_concurrency, 8);
        assert!(
            plan.scheduling_notes
                .iter()
                .any(|note| note.contains("below the 12 GB APC threshold"))
        );
    }

    #[test]
    fn accelerator_profile_serde_is_tagged_snake_case() {
        let apple = AcceleratorProfile::AppleUnified {
            unified_memory_gb: 32.0,
        };
        let json = serde_json::to_string(&apple).unwrap();
        assert_eq!(json, r#"{"kind":"apple_unified","unified_memory_gb":32.0}"#);
        assert_eq!(
            serde_json::from_str::<AcceleratorProfile>(&json).unwrap(),
            apple
        );

        let nvidia = AcceleratorProfile::NvidiaCuda {
            vram_gb: 16.0,
            system_ram_gb: 64.0,
        };
        let json = serde_json::to_string(&nvidia).unwrap();
        assert_eq!(
            json,
            r#"{"kind":"nvidia_cuda","vram_gb":16.0,"system_ram_gb":64.0}"#
        );
        assert_eq!(
            serde_json::from_str::<AcceleratorProfile>(&json).unwrap(),
            nvidia
        );

        let cpu = AcceleratorProfile::CpuOnly { system_ram_gb: 8.0 };
        let json = serde_json::to_string(&cpu).unwrap();
        assert_eq!(json, r#"{"kind":"cpu_only","system_ram_gb":8.0}"#);
        assert_eq!(
            serde_json::from_str::<AcceleratorProfile>(&json).unwrap(),
            cpu
        );
    }

    #[test]
    fn shared_task_board_is_thread_safe() {
        let board = SharedTaskBoard::new();
        for index in 0..6 {
            board
                .add_task(BoardTask::new(format!("t{index}"), "t", "d"))
                .unwrap();
        }
        let handles: Vec<_> = (0..4)
            .map(|worker| {
                let board = board.clone();
                std::thread::spawn(move || {
                    let mut claimed = 0;
                    while let Some(task) = board.claim_next(&format!("w{worker}"), 1_000, 500) {
                        assert!(board.complete(
                            &task.id,
                            &format!("w{worker}"),
                            "done".to_string()
                        ));
                        claimed += 1;
                    }
                    claimed
                })
            })
            .collect();
        let total: usize = handles.into_iter().map(|h| h.join().unwrap()).sum();
        assert_eq!(total, 6);
        assert!(
            board
                .tasks()
                .iter()
                .all(|t| t.status == BoardTaskStatus::Done)
        );
    }

    #[test]
    fn topology_and_mode_serde_use_snake_case() {
        assert_eq!(
            serde_json::to_string(&SwarmTopologyKind::TaskBoard).unwrap(),
            "\"task_board\""
        );
        assert_eq!(
            serde_json::to_string(&SwarmTopologyKind::OrchestratorDag).unwrap(),
            "\"orchestrator_dag\""
        );
        assert_eq!(
            serde_json::to_string(&SwarmTopologyKind::RecursiveSubagent).unwrap(),
            "\"recursive_subagent\""
        );
        assert_eq!(
            serde_json::to_string(&ExecutionMode::ResearchSwarm).unwrap(),
            "\"research_swarm\""
        );
        assert_eq!(
            serde_json::to_string(&ExecutionMode::LinearCodingWorktree).unwrap(),
            "\"linear_coding_worktree\""
        );
    }
}
