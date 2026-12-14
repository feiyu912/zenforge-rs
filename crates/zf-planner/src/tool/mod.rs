//! The `todo` model tool: one JSON `action` over a shared [`Manager`].

mod args;

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use zf_core::{Result, ZfError};
use zf_tools::Tool;

use crate::error::PlanError;
use crate::format::format_todos;
use crate::manager::Manager;
use crate::todo::Todo;
use args::{Action, Request};

/// Model-facing todo tool bound to one run id.
pub struct TodoTool {
    run_id: String,
    manager: Arc<dyn Manager>,
}

impl TodoTool {
    /// Bind the tool to `run_id`, reading and writing through `manager`.
    pub fn new(run_id: impl Into<String>, manager: Arc<dyn Manager>) -> Self {
        Self {
            run_id: run_id.into(),
            manager,
        }
    }

    /// The run whose list this tool manages.
    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    async fn dispatch(&self, request: Request) -> Result<String> {
        let todos = match request.action {
            Action::List => self.manager.list(&self.run_id).await?,
            Action::Replace => {
                let todos: Vec<Todo> = request.into_todos();
                self.manager.replace(&self.run_id, todos).await?
            }
            Action::Add => {
                let mut todos = self.manager.list(&self.run_id).await?;
                todos.extend(request.into_todos());
                self.manager.replace(&self.run_id, todos).await?
            }
            Action::Update => {
                let id = request.id.clone().ok_or(PlanError::TodoIdRequired)?;
                let patch = request.patch();
                self.manager.update(&self.run_id, &id, patch).await?
            }
        };
        Ok(format_todos(&todos))
    }
}

#[async_trait]
impl Tool for TodoTool {
    fn name(&self) -> &str {
        "todo"
    }

    fn description(&self) -> &str {
        "Read and mutate the run's todo plan. `action` selects the operation: \
         `add` appends `todos`, `update` patches the todo named by `id`, \
         `replace` overwrites the whole list with `todos`, and `list` returns \
         the current plan. Every action returns the rendered Markdown plan."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["add", "update", "replace", "list"],
                    "description": "Operation to perform"
                },
                "id": {
                    "type": "string",
                    "description": "Todo id to patch; required for `update`"
                },
                "todos": {
                    "type": "array",
                    "description": "Todos for `add` and `replace`",
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": { "type": "string", "description": "Optional id; generated when blank" },
                            "content": { "type": "string", "description": "What the step must achieve" },
                            "status": {
                                "type": "string",
                                "enum": ["pending", "in_progress", "done", "failed", "cancelled"]
                            },
                            "notes": { "type": "string" },
                            "meta": { "type": "object" }
                        },
                        "required": ["content"]
                    }
                },
                "content": { "type": "string", "description": "Replacement content for `update`" },
                "status": {
                    "type": "string",
                    "enum": ["pending", "in_progress", "done", "failed", "cancelled"],
                    "description": "Replacement status for `update`"
                },
                "notes": { "type": "string", "description": "Replacement notes for `update`" },
                "meta": { "type": "object", "description": "Replacement metadata for `update`" }
            },
            "required": ["action"]
        })
    }

    async fn call(&self, args: Value) -> Result<String> {
        let request: Request = serde_json::from_value(args).map_err(ZfError::Serde)?;
        self.dispatch(request).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::MemoryManager;

    fn tool() -> TodoTool {
        TodoTool::new("run-1", Arc::new(MemoryManager::default()))
    }

    #[tokio::test]
    async fn add_list_update_round_trip() {
        let tool = tool();
        let added = tool
            .call(json!({ "action": "add", "todos": [{ "content": "first" }, { "content": "second" }] }))
            .await
            .unwrap();
        assert_eq!(
            added,
            "- [pending] todo_1: first\n- [pending] todo_2: second"
        );

        let listed = tool.call(json!({ "action": "list" })).await.unwrap();
        assert_eq!(listed, added);

        let updated = tool
            .call(json!({ "action": "update", "id": "todo_1", "status": "done", "notes": "ok" }))
            .await
            .unwrap();
        assert_eq!(
            updated,
            "- [done] todo_1: first (ok)\n- [pending] todo_2: second"
        );
    }

    #[tokio::test]
    async fn replace_overwrites_the_whole_list() {
        let tool = tool();
        tool.call(json!({ "action": "add", "todos": [{ "content": "old" }] }))
            .await
            .unwrap();
        let replaced = tool
            .call(json!({ "action": "replace", "todos": [{ "content": "new" }] }))
            .await
            .unwrap();
        assert_eq!(replaced, "- [pending] todo_1: new");
    }

    #[tokio::test]
    async fn rejects_missing_id_unknown_action_and_bad_arguments() {
        let tool = tool();
        assert!(tool.call(json!({ "action": "update" })).await.is_err());
        assert!(tool.call(json!({ "action": "explode" })).await.is_err());
        assert!(
            tool.call(json!({ "action": "list", "todos": "nope" }))
                .await
                .is_err()
        );
    }

    #[test]
    fn schema_documents_every_action() {
        let tool = tool();
        assert_eq!(tool.run_id(), "run-1");
        assert_eq!(tool.name(), "todo");
        let schema = tool.parameters_schema();
        assert_eq!(schema["required"][0], "action");
        assert_eq!(schema["properties"]["action"]["enum"][2], "replace");
    }
}
