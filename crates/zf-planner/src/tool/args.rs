//! Argument shapes accepted by the `todo` tool.

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::status::TodoStatus;
use crate::todo::{Patch, Todo};

/// Operations the model may request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Action {
    Add,
    Update,
    Replace,
    List,
}

/// One todo supplied to `add` / `replace`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TodoInput {
    #[serde(default)]
    pub(crate) id: String,
    pub(crate) content: String,
    #[serde(default)]
    pub(crate) status: TodoStatus,
    #[serde(default)]
    pub(crate) notes: String,
    #[serde(default)]
    pub(crate) meta: Option<Map<String, Value>>,
}

impl From<TodoInput> for Todo {
    fn from(input: TodoInput) -> Self {
        Self {
            id: input.id,
            content: input.content,
            status: input.status,
            notes: input.notes,
            created_at: None,
            updated_at: None,
            meta: input.meta,
        }
    }
}

/// Flat argument object covering every action.
#[derive(Debug, Deserialize)]
pub(crate) struct Request {
    pub(crate) action: Action,
    #[serde(default)]
    pub(crate) id: Option<String>,
    #[serde(default)]
    pub(crate) todos: Vec<TodoInput>,
    #[serde(default)]
    pub(crate) content: Option<String>,
    #[serde(default)]
    pub(crate) status: Option<TodoStatus>,
    #[serde(default)]
    pub(crate) notes: Option<String>,
    #[serde(default)]
    pub(crate) meta: Option<Map<String, Value>>,
}

impl Request {
    /// Inline update fields as a patch.
    pub(crate) fn patch(&self) -> Patch {
        Patch {
            content: self.content.clone(),
            status: self.status,
            notes: self.notes.clone(),
            meta: self.meta.clone(),
        }
    }

    /// Consume the request's todos as records ready for normalization.
    pub(crate) fn into_todos(self) -> Vec<Todo> {
        self.todos.into_iter().map(Todo::from).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(value: Value) -> Request {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn parses_every_action() {
        for (raw, expected) in [
            ("add", Action::Add),
            ("update", Action::Update),
            ("replace", Action::Replace),
            ("list", Action::List),
        ] {
            assert_eq!(parse(json!({ "action": raw })).action, expected);
        }
    }

    #[test]
    fn rejects_unknown_actions_and_missing_content() {
        assert!(serde_json::from_value::<Request>(json!({ "action": "explode" })).is_err());
        assert!(
            serde_json::from_value::<Request>(json!({ "action": "add", "todos": [{}] })).is_err()
        );
    }

    #[test]
    fn collects_patch_and_todos() {
        let request = parse(json!({
            "action": "update",
            "id": "todo_1",
            "status": "done",
            "notes": "n"
        }));
        let patch = request.patch();
        assert_eq!(patch.status, Some(TodoStatus::Done));
        assert_eq!(patch.notes.as_deref(), Some("n"));
        assert!(patch.content.is_none());

        let request = parse(json!({ "action": "add", "todos": [{ "content": "a" }] }));
        let todos = request.into_todos();
        assert_eq!(todos.len(), 1);
        assert_eq!(todos[0].status, TodoStatus::Pending);
    }
}
