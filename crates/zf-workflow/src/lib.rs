//! Declarative workflow execution.
//!
//! A [`WorkflowDef`] lists steps by id, names the tool each step calls, and
//! declares dependencies with `depends_on`. [`WorkflowEngine`] orders the
//! steps with Kahn's algorithm and executes them sequentially, substituting
//! `{{<step_id>.output}}` placeholders in a step's arguments with an earlier
//! step's output.
//!
//! Failure is contained per step: an unknown tool, a tool error or an
//! unresolvable template marks that step [`StepStatus::Failed`], its
//! dependents [`StepStatus::Skipped`], and every independent branch still
//! runs. Only a definition that cannot be read or ordered is a
//! [`WorkflowError`].
//!
//! Deliberate limitations for this milestone: execution is sequential (no
//! concurrency), there are no conditional branches or loops, and the
//! definition format is JSON only (no YAML).

mod engine;
mod error;
mod template;
mod types;

pub use engine::WorkflowEngine;
pub use error::WorkflowError;
pub use types::{StepDef, StepOutcome, StepStatus, WorkflowDef, WorkflowOutcome, WorkflowStatus};
