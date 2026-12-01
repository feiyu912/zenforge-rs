//! What a reviewer is shown about a finished run.

use serde::{Deserialize, Serialize};

/// The run under review: the work asked for, the work done, and the evidence
/// a reviewer needs to judge it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    /// Identifier of the reviewed run, for logs and events.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub run_id: String,
    /// The task the run was given.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub task: String,
    /// The run's final answer.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub output: String,
    /// Files the run changed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// The diff of the changed files.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub diff: String,
    /// Commands the run executed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<String>,
    /// Failures the run observed, including ones it worked around.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<String>,
}

impl Request {
    /// A request carrying only the task text.
    pub fn new(task: impl Into<String>) -> Self {
        Self {
            task: task.into(),
            ..Self::default()
        }
    }

    /// Whether the request carries nothing a reviewer could judge.
    pub fn is_empty(&self) -> bool {
        self.task.is_empty()
            && self.output.is_empty()
            && self.diff.is_empty()
            && self.files.is_empty()
            && self.commands.is_empty()
            && self.failures.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_carries_only_the_task() {
        let request = Request::new("fix the build");
        assert_eq!(request.task, "fix the build");
        assert!(request.files.is_empty());
        assert!(!request.is_empty());
        assert!(Request::default().is_empty());
    }

    #[test]
    fn empty_fields_are_skipped_on_the_wire() {
        let request = Request {
            run_id: "run-1".into(),
            task: "t".into(),
            output: "o".into(),
            files: vec!["a.rs".into()],
            ..Request::default()
        };
        let json = serde_json::to_string(&request).unwrap();
        assert!(!json.contains("diff"));
        assert!(!json.contains("failures"));
        let back: Request = serde_json::from_str(&json).unwrap();
        assert_eq!(back, request);
    }
}
