//! The todo record and its update patch.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::status::TodoStatus;

/// One step of a plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Todo {
    /// Stable identifier; filled in by [`crate::normalize`] when blank.
    #[serde(default)]
    pub id: String,
    /// Human-readable description of the step.
    pub content: String,
    /// Current lifecycle state.
    #[serde(default)]
    pub status: TodoStatus,
    /// Free-form progress note appended by the runner.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub notes: String,
    /// Creation timestamp; empty when not yet normalized.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<DateTime<Utc>>,
    /// Last mutation timestamp; refreshed by every write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<DateTime<Utc>>,
    /// Structured extras carried through untouched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<Map<String, Value>>,
}

impl Todo {
    /// A pending todo with no id; normalization assigns one.
    pub fn new(content: impl Into<String>) -> Self {
        Self {
            id: String::new(),
            content: content.into(),
            status: TodoStatus::Pending,
            notes: String::new(),
            created_at: None,
            updated_at: None,
            meta: None,
        }
    }

    /// Terminal iff [`TodoStatus::is_terminal`] holds for the current status.
    pub fn is_terminal(&self) -> bool {
        self.status.is_terminal()
    }

    /// Whether the todo carries notes worth rendering.
    pub fn has_notes(&self) -> bool {
        !self.notes.is_empty()
    }
}

/// A partial update applied to one todo by id.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Patch {
    /// Replacement content; trimmed and required non-empty when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// Replacement status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<TodoStatus>,
    /// Replacement notes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// Replacement metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<Map<String, Value>>,
}

impl Patch {
    /// Whether the patch would change nothing.
    pub fn is_empty(&self) -> bool {
        self.content.is_none()
            && self.status.is_none()
            && self.notes.is_none()
            && self.meta.is_none()
    }
}

/// Deep-copy a todo list; values are owned so this is a plain clone.
pub fn clone_todos(todos: &[Todo]) -> Vec<Todo> {
    todos.to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_todo_is_pending_and_unnormalized() {
        let todo = Todo::new("write code");
        assert_eq!(todo.status, TodoStatus::Pending);
        assert!(todo.id.is_empty());
        assert!(todo.created_at.is_none());
        assert!(!todo.is_terminal());
    }

    #[test]
    fn meta_round_trips_through_json() {
        let mut todo = Todo::new("ship");
        todo.id = "todo_1".into();
        todo.meta = Some(Map::from_iter([("k".to_string(), Value::from(1))]));
        let encoded = serde_json::to_value(&todo).unwrap();
        assert_eq!(encoded["meta"]["k"], 1);
        assert!(encoded.get("notes").is_none(), "empty notes are omitted");
        let decoded: Todo = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, todo);
    }

    #[test]
    fn patch_emptiness_tracks_every_field() {
        assert!(Patch::default().is_empty());
        let patch = Patch {
            status: Some(TodoStatus::Done),
            ..Patch::default()
        };
        assert!(!patch.is_empty());
    }

    #[test]
    fn clone_todos_preserves_values() {
        let todos = vec![Todo::new("a"), Todo::new("b")];
        assert_eq!(clone_todos(&todos), todos);
    }
}
