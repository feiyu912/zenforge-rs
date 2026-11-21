use thiserror::Error;

use crate::types::GoalId;

/// Errors raised by goal storage.
#[derive(Debug, Error)]
pub enum GoalError {
    /// An operation named a goal that does not exist.
    #[error("goal {0} not found")]
    NotFound(GoalId),
    /// The objective was empty after trimming.
    #[error("goal objective must not be empty")]
    EmptyObjective,
    /// The event log could not be folded into a consistent state.
    #[error("goal log corrupted: {0}")]
    Corrupt(String),
    /// Reading or appending the goal log failed.
    #[error("goal io error: {0}")]
    Io(#[from] std::io::Error),
    /// An event could not be encoded or decoded.
    #[error("goal serialization error: {0}")]
    Serde(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, GoalError>;
