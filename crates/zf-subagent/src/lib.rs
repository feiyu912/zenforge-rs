//! Subagent orchestration.
//!
//! A [`SubagentTask`] pairs a reusable [`SubagentSpec`] (name, system prompt,
//! allowed tools) with one task string. [`SubagentOrchestrator`] runs each
//! task in its own [`zf_runtime::Runner`] whose tool registry is filtered down
//! to the names the spec allows, and returns a [`SubagentResult`] carrying the
//! child run id and final output.
//!
//! Out of scope for M8: nested subagents, per-subagent model overrides, and
//! result aggregation strategies.

mod orchestrator;
mod types;

pub use orchestrator::{SubagentOrchestrator, filter_tools};
pub use types::{SubagentResult, SubagentSpec, SubagentTask};
