//! Subagent and team orchestration.
//!
//! A [`SubagentTask`] pairs a reusable [`SubagentSpec`] (name, system prompt,
//! allowed tools) with one task string. [`SubagentOrchestrator`] runs each
//! task in its own [`zf_runtime::Runner`] whose tool registry is filtered down
//! to the names the spec allows, and returns a [`SubagentResult`] carrying the
//! child run id and final output.
//!
//! [`TaskTool`] hands that same orchestrator to a parent run as the built-in
//! `task` tool, so delegation travels the ordinary tool pipeline (policy and
//! approval gates included) instead of a side channel.
//!
//! Multi-agent teams live alongside it: [`MessageBoard`] is the shared
//! append-only log that workers communicate through, [`WorktreeManager`]
//! leases isolated checkouts to write-capable members, and
//! [`TeamOrchestrator`] runs a [`TaskSpec`] DAG with bounded concurrency and a
//! shared token budget.
//!
//! Out of scope for M8: nested subagents, per-subagent model overrides, and
//! result aggregation strategies.

pub mod board;
mod builtin;
mod orchestrator;
mod task_tool;
pub mod team;
mod team_tool;
pub mod topology;
mod types;
pub mod worktree;

pub use board::{
    BOARD_POST_TOOL_NAME, BOARD_READ_TOOL_NAME, BoardMessage, BoardPostTool, BoardReadTool,
    MessageBoard, MessageKind,
};
pub use builtin::{builtin_specs, spec_for_role};
pub use orchestrator::{ChildFinishedHook, ChildSpawnedHook, SubagentOrchestrator, filter_tools};
pub use task_tool::{TASK_TOOL_NAME, TaskTool};
pub use team::{
    TaskExecution, TaskGraph, TaskRequest, TaskResult, TaskSpec, TaskStatus, TeamOrchestrator,
    TeamOutcome, TeamSpec,
};
pub use team_tool::{TEAM_RUN_TOOL_NAME, TeamRunTool};
pub use topology::{
    AcceleratorProfile, BoardTask, BoardTaskStatus, ExecutionMode, HardwareHint,
    RecursiveDepthGuard, SharedTaskBoard, SwarmSchedulePlan, SwarmTopologyKind, TaskBoard,
    plan_swarm, recommend_execution_mode,
};
pub use types::{SubagentResult, SubagentSpec, SubagentTask};
pub use worktree::{WorktreeLease, WorktreeManager, detect_repo_root, short_id};
