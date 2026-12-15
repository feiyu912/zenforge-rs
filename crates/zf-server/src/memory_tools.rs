//! Built-in tools exposing durable cross-conversation memory (`zf-memory`)
//! directly to the model.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use serde_json::{Value, json};
use zf_core::{Result, ZfError};
use zf_memory::{Entry, FileStore, Scope, Store, parse_scope};
use zf_tools::Tool;

tokio::task_local! {
    /// When set, every memory read/write is forcibly pinned to this
    /// namespace: the model may not escape a bot's own long-term memory.
    pub static SCOPED_MEMORY_NAMESPACE: String;
}

/// Resolves the effective scope and project for one memory tool call.
///
/// A scoped namespace wins over whatever the model asked for: it forces
/// `Scope::Project` and `project = ns`, so one bot can never read or write
/// another bot's (or the user's) memories.
fn effective_scope(requested: Scope, requested_project: &str) -> (Scope, String) {
    match SCOPED_MEMORY_NAMESPACE.try_with(Clone::clone) {
        Ok(ns) => (Scope::Project, ns),
        Err(_) => (requested, requested_project.to_string()),
    }
}

/// Saves a durable cross-conversation memory entry.
pub struct SaveMemoryTool {
    store: Arc<FileStore>,
}

impl SaveMemoryTool {
    pub fn new(store: Arc<FileStore>) -> Self {
        Self { store }
    }
}

#[async_trait]
impl Tool for SaveMemoryTool {
    fn name(&self) -> &str {
        "save_memory"
    }

    fn description(&self) -> &str {
        "Save a durable cross-conversation memory (user preference, project fact, or decision) that persists across future conversations."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "text": {
                    "type": "string",
                    "description": "Concise fact or preference to remember across conversations"
                },
                "scope": {
                    "type": "string",
                    "enum": ["user", "project"],
                    "description": "Memory scope (default: user)"
                },
                "project": {
                    "type": "string",
                    "description": "Project namespace for project-scoped memories (ignored inside a bot's scoped namespace)"
                },
                "tags": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional short tags for later search"
                }
            },
            "required": ["text"]
        })
    }

    async fn call(&self, args: Value) -> Result<String> {
        let text = args
            .get("text")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ZfError::Tool("missing non-empty string field `text`".into()))?;
        let scope_raw = args.get("scope").and_then(Value::as_str).unwrap_or("user");
        let requested = parse_scope(scope_raw).map_err(|e| ZfError::Tool(e.to_string()))?;
        let requested_project = args.get("project").and_then(Value::as_str).unwrap_or("");
        let (scope, project) = effective_scope(requested, requested_project);
        let tags: Vec<String> = args
            .get("tags")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default();

        let id = zf_memory::id(scope, &project, text);
        let entry = Entry {
            id: id.clone(),
            scope,
            project,
            text: text.to_string(),
            tags,
            created_at: Utc::now(),
            run_id: String::new(),
            source: "agent".to_string(),
            citations: Vec::new(),
        };
        let added = self
            .store
            .append(vec![entry])
            .await
            .map_err(|e| ZfError::Tool(format!("save memory failed: {e}")))?;
        if added == 0 {
            Ok(format!("memory already stored (id: {id})"))
        } else {
            Ok(format!("saved memory (id: {id}): {text}"))
        }
    }
}

/// Searches or lists durable cross-conversation memories.
pub struct SearchMemoryTool {
    store: Arc<FileStore>,
}

impl SearchMemoryTool {
    pub fn new(store: Arc<FileStore>) -> Self {
        Self { store }
    }
}

#[async_trait]
impl Tool for SearchMemoryTool {
    fn name(&self) -> &str {
        "search_memory"
    }

    fn description(&self) -> &str {
        "Search or list durable cross-conversation memories previously saved for the user or project."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Optional case-insensitive substring to filter memories; omit to list all"
                },
                "scope": {
                    "type": "string",
                    "enum": ["user", "project"],
                    "description": "Memory scope (default: user)"
                },
                "project": {
                    "type": "string",
                    "description": "Project namespace for project-scoped memories (ignored inside a bot's scoped namespace)"
                }
            }
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn call(&self, args: Value) -> Result<String> {
        let scope_raw = args.get("scope").and_then(Value::as_str).unwrap_or("user");
        let requested = parse_scope(scope_raw).map_err(|e| ZfError::Tool(e.to_string()))?;
        let requested_project = args.get("project").and_then(Value::as_str).unwrap_or("");
        let (scope, project) = effective_scope(requested, requested_project);
        let query = args
            .get("query")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty());

        let mut entries = self
            .store
            .list(scope, &project)
            .await
            .map_err(|e| ZfError::Tool(format!("read memory failed: {e}")))?;
        if scope == Scope::User
            && let Ok(project_entries) = self.store.list(Scope::Project, "").await
        {
            entries.extend(project_entries);
        }

        let matched: Vec<&Entry> = match &query {
            None => entries.iter().collect(),
            Some(q) => entries
                .iter()
                .filter(|e| {
                    e.text.to_lowercase().contains(q)
                        || e.tags.iter().any(|t| t.to_lowercase().contains(q))
                })
                .collect(),
        };

        if matched.is_empty() {
            return Ok("No stored memories found.".to_string());
        }
        let lines: Vec<String> = matched
            .into_iter()
            .map(|e| format!("- [{}] {}", e.scope.as_str(), e.text))
            .collect();
        Ok(lines.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zf_memory::Store;

    #[tokio::test]
    async fn scoped_namespace_forcibly_isolates_save_and_search() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(FileStore::new(dir.path().join("memories")));
        let save = SaveMemoryTool::new(Arc::clone(&store));
        let search = SearchMemoryTool::new(Arc::clone(&store));

        SCOPED_MEMORY_NAMESPACE
            .scope(String::from("bot-alpha"), async {
                // The model asks for user scope and another bot's project;
                // both must be overridden to the scoped namespace.
                save.call(json!({
                    "text": "alpha secret",
                    "scope": "user",
                    "project": "other-bot"
                }))
                .await
                .unwrap();
                let found = search
                    .call(json!({ "query": "alpha", "scope": "user", "project": "other-bot" }))
                    .await
                    .unwrap();
                assert!(found.contains("alpha secret"), "{found}");
            })
            .await;

        // Outside any scope, a user search cannot see the bot's project entry.
        let unscoped = search
            .call(json!({ "query": "alpha", "scope": "user" }))
            .await
            .unwrap();
        assert_eq!(unscoped, "No stored memories found.");

        // Another bot's namespace cannot read bot-alpha's entry, even when it
        // passes bot-alpha explicitly.
        let other = SCOPED_MEMORY_NAMESPACE
            .scope(String::from("bot-beta"), async {
                search
                    .call(json!({ "query": "alpha", "scope": "project", "project": "bot-alpha" }))
                    .await
                    .unwrap()
            })
            .await;
        assert_eq!(other, "No stored memories found.");

        // The entry is stored under project scope for bot-alpha.
        let entries = store.list(Scope::Project, "bot-alpha").await.unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].project, "bot-alpha");
        assert_eq!(entries[0].scope, Scope::Project);
        assert_eq!(entries[0].text, "alpha secret");
    }
}
