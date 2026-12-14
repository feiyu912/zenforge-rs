//! Storage abstraction for per-run todo lists plus the update event it emits.

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::error::PlanResult;
use crate::todo::{Patch, Todo};

/// Kind of change a [`Manager`] reports to its [`EventSink`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EventType {
    /// The whole list was replaced or one todo was patched.
    #[serde(rename = "todo.updated")]
    TodoUpdated,
}

impl EventType {
    /// Wire form used by the Go implementation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TodoUpdated => "todo.updated",
        }
    }
}

impl fmt::Display for EventType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A committed todo-list change, delivered after the store has been updated.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    /// What happened.
    #[serde(rename = "type")]
    pub event_type: EventType,
    /// Run whose list changed.
    pub run_id: String,
    /// Full list after the change.
    pub todos: Vec<Todo>,
}

/// Callback invoked after every successful write.
pub type EventSink = Arc<dyn Fn(Event) + Send + Sync>;

/// Per-run storage for todo lists.
#[async_trait]
pub trait Manager: Send + Sync {
    /// Current list for `run_id`; empty when the run has no plan yet.
    async fn list(&self, run_id: &str) -> PlanResult<Vec<Todo>>;
    /// Normalize and store `todos` as the complete list for `run_id`.
    async fn replace(&self, run_id: &str, todos: Vec<Todo>) -> PlanResult<Vec<Todo>>;
    /// Apply `patch` to the todo `id` inside `run_id`.
    async fn update(&self, run_id: &str, id: &str, patch: Patch) -> PlanResult<Vec<Todo>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Minimal in-test manager proving the trait is object safe.
    struct EchoManager;

    #[async_trait]
    impl Manager for EchoManager {
        async fn list(&self, run_id: &str) -> PlanResult<Vec<Todo>> {
            Ok(vec![Todo::new(run_id)])
        }

        async fn replace(&self, _run_id: &str, todos: Vec<Todo>) -> PlanResult<Vec<Todo>> {
            Ok(todos)
        }

        async fn update(&self, run_id: &str, id: &str, _patch: Patch) -> PlanResult<Vec<Todo>> {
            Ok(vec![Todo::new(format!("{run_id}/{id}"))])
        }
    }

    #[tokio::test]
    async fn manager_is_object_safe_behind_arc() {
        let manager: Arc<dyn Manager> = Arc::new(EchoManager);
        let listed = manager.list("run-1").await.unwrap();
        assert_eq!(listed[0].content, "run-1");
        let patched = manager
            .update("run-1", "todo_1", Patch::default())
            .await
            .unwrap();
        assert_eq!(patched[0].content, "run-1/todo_1");
    }

    #[test]
    fn event_type_serializes_as_dotted_name() {
        let event = Event {
            event_type: EventType::TodoUpdated,
            run_id: "run-1".into(),
            todos: vec![],
        };
        let value = serde_json::to_value(&event).unwrap();
        assert_eq!(value["type"], "todo.updated");
        assert_eq!(value["runId"], "run-1");
        assert_eq!(EventType::TodoUpdated.to_string(), "todo.updated");
    }
}
