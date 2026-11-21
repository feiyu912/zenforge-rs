//! Goal tracking: a persisted objective per goal, its lifecycle status, and
//! the append-only event log the latest state is materialized from.

mod error;
mod jsonl;
mod store;
mod types;

pub use error::{GoalError, Result};
pub use jsonl::JsonlGoalStore;
pub use store::{GoalStore, MemoryGoalStore};
pub use types::{Goal, GoalEvent, GoalId, GoalStatus};
