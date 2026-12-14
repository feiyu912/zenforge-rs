//! Structured plans and the todo state machine, exposed as model tools.
//!
//! The crate ports the Go `planner` package: a [`TodoStatus`] state machine, a
//! [`normalize`] pass that fills ids and timestamps, Markdown rendering via
//! [`format_todos`], a per-run [`Manager`] with an in-memory implementation and
//! the [`TodoTool`] that lets a model drive a plan through tool calls.

pub mod apply;
pub mod error;
pub mod format;
pub mod manager;
pub mod memory;
pub mod model;
pub mod preset;
pub mod status;
pub mod todo;
pub mod tool;
mod update;

pub use apply::apply_patch;
pub use error::{PlanError, PlanResult};
pub use format::format_todos;
pub use manager::{Event, EventSink, EventType, Manager};
pub use memory::{Clock, MemoryConfig, MemoryManager};
pub use model::{all_terminal, first_non_terminal, normalize};
pub use preset::{
    PLAN_PROMPT, SUMMARY_PROMPT_TEMPLATE, TASK_PROMPT_TEMPLATE, summary_prompt, task_prompt,
};
pub use status::TodoStatus;
pub use todo::{Patch, Todo, clone_todos};
pub use tool::TodoTool;
