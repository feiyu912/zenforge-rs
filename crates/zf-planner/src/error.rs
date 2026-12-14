//! Errors raised by the todo state machine and the tool surface.

use thiserror::Error;

/// Failure modes of plan normalization, storage and tool dispatch.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PlanError {
    #[error("todo list cannot be empty")]
    EmptyList,
    #[error("duplicate todo id {0:?}")]
    DuplicateId(String),
    #[error("todo {0:?} content is required")]
    ContentRequired(String),
    #[error("invalid todo status {0:?}")]
    InvalidStatus(String),
    #[error("runID is required")]
    RunIdRequired,
    #[error("todo id is required")]
    TodoIdRequired,
    #[error("todo patch cannot be empty")]
    EmptyPatch,
    #[error("todo {0:?} not found")]
    NotFound(String),
    #[error("unknown todo action {0:?}")]
    UnknownAction(String),
    #[error("todo store is unavailable: {0}")]
    State(String),
}

/// Result alias for planner operations.
pub type PlanResult<T> = std::result::Result<T, PlanError>;

impl From<PlanError> for zf_core::ZfError {
    fn from(err: PlanError) -> Self {
        zf_core::ZfError::Tool(err.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_name_the_offending_value() {
        assert_eq!(
            PlanError::DuplicateId("todo_1".into()).to_string(),
            "duplicate todo id \"todo_1\""
        );
        assert_eq!(
            PlanError::InvalidStatus("nope".into()).to_string(),
            "invalid todo status \"nope\""
        );
    }

    #[test]
    fn converts_into_a_tool_error() {
        let err: zf_core::ZfError = PlanError::EmptyList.into();
        assert!(matches!(err, zf_core::ZfError::Tool(_)));
        assert!(err.to_string().contains("todo list cannot be empty"));
    }
}
