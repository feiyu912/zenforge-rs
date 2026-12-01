//! Lifecycle states of a single todo.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::PlanError;

/// Status of one todo, mirroring the Go `TodoStatus` variants.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    /// The todo has not been started.
    #[default]
    Pending,
    /// The todo is actively being worked on.
    InProgress,
    /// The todo finished successfully.
    Done,
    /// The todo finished unsuccessfully.
    Failed,
    /// The todo was abandoned without an outcome.
    Cancelled,
}

impl TodoStatus {
    /// Every valid status, in declaration order.
    pub const ALL: [Self; 5] = [
        Self::Pending,
        Self::InProgress,
        Self::Done,
        Self::Failed,
        Self::Cancelled,
    ];

    /// Wire form used by the Go implementation (`pending`, `in_progress`, ...).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Whether this value is one of [`TodoStatus::ALL`].
    pub fn is_valid(self) -> bool {
        Self::ALL.contains(&self)
    }

    /// Whether the todo will never move again without an explicit patch.
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Cancelled)
    }

    /// Parse a wire-form status, rejecting unknown spellings.
    pub fn parse(raw: &str) -> Result<Self, PlanError> {
        raw.parse()
    }
}

impl FromStr for TodoStatus {
    type Err = PlanError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|status| status.as_str() == raw)
            .ok_or_else(|| PlanError::InvalidStatus(raw.to_string()))
    }
}

impl fmt::Display for TodoStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_variant_is_valid() {
        for status in TodoStatus::ALL {
            assert!(status.is_valid(), "{status} should be valid");
        }
    }

    #[test]
    fn terminal_states_are_exactly_done_failed_cancelled() {
        let terminal: Vec<_> = TodoStatus::ALL
            .into_iter()
            .filter(|status| status.is_terminal())
            .collect();
        assert_eq!(
            terminal,
            vec![TodoStatus::Done, TodoStatus::Failed, TodoStatus::Cancelled]
        );
        assert!(!TodoStatus::Pending.is_terminal());
        assert!(!TodoStatus::InProgress.is_terminal());
    }

    #[test]
    fn parses_and_rejects_wire_forms() {
        assert_eq!(
            TodoStatus::parse("in_progress").unwrap(),
            TodoStatus::InProgress
        );
        assert_eq!("done".parse::<TodoStatus>().unwrap(), TodoStatus::Done);
        assert!(matches!(
            TodoStatus::parse("completed"),
            Err(PlanError::InvalidStatus(_))
        ));
    }

    #[test]
    fn serde_uses_snake_case() {
        let json = serde_json::to_string(&TodoStatus::InProgress).unwrap();
        assert_eq!(json, "\"in_progress\"");
        let back: TodoStatus = serde_json::from_str("\"cancelled\"").unwrap();
        assert_eq!(back, TodoStatus::Cancelled);
        assert!(serde_json::from_str::<TodoStatus>("\"bogus\"").is_err());
    }

    #[test]
    fn default_is_pending() {
        assert_eq!(TodoStatus::default(), TodoStatus::Pending);
    }
}
