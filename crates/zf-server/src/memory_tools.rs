//! Built-in tools exposing durable cross-conversation memory (`zf-memory`)
//! directly to the model.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use serde_json::{Value, json};
use zf_core::{Result, ZfError};
use zf_memory::{Entry, FileStore, Scope, Store, parse_scope};
use zf_tools::Tool;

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
        let scope = parse_scope(scope_raw).map_err(|e| ZfError::Tool(e.to_string()))?;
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

        let id = zf_memory::id(scope, "", text);
        let entry = Entry {
            id: id.clone(),
            scope,
            project: String::new(),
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
                }
            }
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn call(&self, args: Value) -> Result<String> {
        let scope_raw = args.get("scope").and_then(Value::as_str).unwrap_or("user");
        let scope = parse_scope(scope_raw).map_err(|e| ZfError::Tool(e.to_string()))?;
        let query = args
            .get("query")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty());

        let mut entries = self
            .store
            .list(scope, "")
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
