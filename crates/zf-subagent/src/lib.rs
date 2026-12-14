//! Subagent orchestration.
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
//! Out of scope for M8: nested subagents, per-subagent model overrides, and
//! result aggregation strategies.

mod orchestrator;
mod task_tool;
mod types;

pub use orchestrator::{SubagentOrchestrator, filter_tools};
pub use task_tool::{TASK_TOOL_NAME, TaskTool};
pub use types::{SubagentResult, SubagentSpec, SubagentTask};
