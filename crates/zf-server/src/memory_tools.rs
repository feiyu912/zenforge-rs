//! Built-in tools exposing durable cross-conversation memory (`zf-memory`)
//! directly to the model.
//!
//! Every tool respects the live [`MemoryPolicy`] from the runtime
//! configuration: `Off` refuses every memory operation with a clear message,
//! `ExplicitOnly` (the default) relies on prompt instructions plus the tool
//! descriptions to keep the model from saving casually, and `Auto` lets it
//! save durable facts while still forbidding ephemeral chat. Project-scoped
//! memories default to the current `workspace_root` when no `project` is
//! supplied.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use zf_core::{Result, ZfError};
use zf_memory::{Entry, FileStore, Scope, Store, parse_scope};
use zf_tools::Tool;

use crate::runtime_config::{MemoryPolicy, RuntimeConfigManager};

tokio::task_local! {
    /// When set, every memory read/write is forcibly pinned to this
    /// namespace: the model may not escape a bot's own long-term memory.
    pub static SCOPED_MEMORY_NAMESPACE: String;
}

/// Shared backing for the memory tools: the durable store, the live policy
/// and the current workspace used as the default project namespace.
#[derive(Clone)]
pub struct MemoryToolContext {
    store: Arc<FileStore>,
    runtime_config: Option<RuntimeConfigManager>,
    default_project: String,
}

impl MemoryToolContext {
    /// Builds a context over `store` with no live runtime config.
    pub fn new(store: Arc<FileStore>) -> Self {
        Self {
            store,
            runtime_config: None,
            default_project: String::new(),
        }
    }

    /// Attaches the live runtime configuration that carries the memory policy
    /// and workspace root.
    pub fn with_runtime_config(mut self, manager: RuntimeConfigManager) -> Self {
        self.runtime_config = Some(manager);
        self
    }

    /// Sets the fallback project namespace used when `workspace_root` is
    /// unavailable.
    pub fn with_default_project(mut self, project: impl Into<String>) -> Self {
        self.default_project = project.into();
        self
    }

    pub fn store(&self) -> Arc<FileStore> {
        Arc::clone(&self.store)
    }

    /// The live memory policy; `ExplicitOnly` when unmanaged.
    pub fn policy(&self) -> MemoryPolicy {
        self.runtime_config
            .as_ref()
            .map(|manager| manager.snapshot().memory_policy)
            .unwrap_or_default()
    }

    /// The current workspace root: live config first, then the bound default.
    fn workspace(&self) -> String {
        if let Some(manager) = &self.runtime_config {
            let root = manager.snapshot().workspace_root;
            if !root.trim().is_empty() {
                return root;
            }
        }
        self.default_project.clone()
    }

    /// Resolves the effective scope and project for one memory tool call.
    ///
    /// A scoped namespace wins over whatever the model asked for: it forces
    /// `Scope::Project` and `project = ns`, so one bot can never read or write
    /// another bot's (or the user's) memories. Otherwise project-scoped calls
    /// without an explicit project default to the current workspace root.
    fn effective(&self, requested: Scope, requested_project: &str) -> (Scope, String) {
        if let Ok(ns) = SCOPED_MEMORY_NAMESPACE.try_with(Clone::clone) {
            return (Scope::Project, ns);
        }
        let requested_project = requested_project.trim();
        if requested_project.is_empty() && requested == Scope::Project {
            (Scope::Project, self.workspace())
        } else {
            (requested, requested_project.to_string())
        }
    }
}

/// Error raised when memory is disabled by configuration.
fn memory_disabled_error() -> ZfError {
    ZfError::Tool("Memory is currently disabled in settings.".into())
}

/// Saves a durable cross-conversation memory entry, deduplicating re-saves.
pub struct SaveMemoryTool {
    ctx: MemoryToolContext,
}

impl SaveMemoryTool {
    pub fn new(store: Arc<FileStore>) -> Self {
        Self {
            ctx: MemoryToolContext::new(store),
        }
    }

    pub fn with_context(ctx: MemoryToolContext) -> Self {
        Self { ctx }
    }
}

#[async_trait]
impl Tool for SaveMemoryTool {
    fn name(&self) -> &str {
        "save_memory"
    }

    fn description(&self) -> &str {
        "Save ONE durable fact that stays true across future conversations (a stable user \
         preference, project convention, or architectural decision). Do NOT call this for \
         casual chat, ephemeral task details, one-off numbers, or temporary test inputs. \
         Re-saving the same text updates the existing memory instead of duplicating it."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "text": {
                    "type": "string",
                    "description": "Concise, self-contained fact or preference to remember across conversations"
                },
                "scope": {
                    "type": "string",
                    "enum": ["user", "project"],
                    "description": "Memory scope (default: user)"
                },
                "project": {
                    "type": "string",
                    "description": "Project namespace for project-scoped memories; defaults to the current workspace (ignored inside a bot's scoped namespace)"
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
        if self.ctx.policy() == MemoryPolicy::Off {
            return Err(memory_disabled_error());
        }
        let text = args
            .get("text")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ZfError::Tool("missing non-empty string field `text`".into()))?;
        let scope_raw = args.get("scope").and_then(Value::as_str).unwrap_or("user");
        let requested = parse_scope(scope_raw).map_err(|e| ZfError::Tool(e.to_string()))?;
        let requested_project = args.get("project").and_then(Value::as_str).unwrap_or("");
        let (scope, project) = self.ctx.effective(requested, requested_project);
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

        let entry = Entry {
            scope,
            project,
            text: text.to_string(),
            tags,
            source: "agent".to_string(),
            ..Entry::new(scope, text)
        };
        let (id, created) = self
            .ctx
            .store()
            .save_deduped(entry)
            .await
            .map_err(|e| ZfError::Tool(format!("save memory failed: {e}")))?;
        if created {
            Ok(format!("saved memory (id: {id}): {text}"))
        } else {
            Ok(format!("updated existing memory (id: {id}): {text}"))
        }
    }
}

/// Searches or lists durable cross-conversation memories.
pub struct SearchMemoryTool {
    ctx: MemoryToolContext,
}

impl SearchMemoryTool {
    pub fn new(store: Arc<FileStore>) -> Self {
        Self {
            ctx: MemoryToolContext::new(store),
        }
    }

    pub fn with_context(ctx: MemoryToolContext) -> Self {
        Self { ctx }
    }
}

#[async_trait]
impl Tool for SearchMemoryTool {
    fn name(&self) -> &str {
        "search_memory"
    }

    fn description(&self) -> &str {
        "Search or list durable cross-conversation memories previously saved for the user or \
         project. Do NOT call this when the answer is already in the current conversation or \
         in the injected memory digest."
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
                    "description": "Project namespace for project-scoped memories; defaults to the current workspace (ignored inside a bot's scoped namespace)"
                }
            }
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn call(&self, args: Value) -> Result<String> {
        if self.ctx.policy() == MemoryPolicy::Off {
            return Err(memory_disabled_error());
        }
        let scope_raw = args.get("scope").and_then(Value::as_str).unwrap_or("user");
        let requested = parse_scope(scope_raw).map_err(|e| ZfError::Tool(e.to_string()))?;
        let requested_project = args.get("project").and_then(Value::as_str).unwrap_or("");
        let (scope, project) = self.ctx.effective(requested, requested_project);
        let query = args
            .get("query")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty());
        let store = self.ctx.store();

        let mut entries = store
            .list(scope, &project)
            .await
            .map_err(|e| ZfError::Tool(format!("read memory failed: {e}")))?;
        if scope == Scope::Project && !project.is_empty() {
            // Include user-scoped preferences alongside project facts so one
            // search answers both, matching what the prompt digest shows.
            if let Ok(user_entries) = store.list(Scope::User, "").await {
                entries.extend(user_entries);
            }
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
            .map(|e| format!("- [{}] (id: {}) {}", e.scope.as_str(), e.id, e.text))
            .collect();
        Ok(lines.join("\n"))
    }
}

/// Deletes one durable memory by id or matching text snippet and refreshes
/// the injected summary.
pub struct ForgetMemoryTool {
    ctx: MemoryToolContext,
}

impl ForgetMemoryTool {
    pub fn new(store: Arc<FileStore>) -> Self {
        Self {
            ctx: MemoryToolContext::new(store),
        }
    }

    pub fn with_context(ctx: MemoryToolContext) -> Self {
        Self { ctx }
    }
}

#[async_trait]
impl Tool for ForgetMemoryTool {
    fn name(&self) -> &str {
        "forget_memory"
    }

    fn description(&self) -> &str {
        "Delete a stored durable memory by its `id` or by a `query` substring it contains. \
         Use when the user asks to forget something or corrects a stale memory."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "description": "Exact memory id (from save_memory / search_memory) to delete"
                },
                "query": {
                    "type": "string",
                    "description": "Case-insensitive substring; every matching memory is deleted"
                }
            }
        })
    }

    async fn call(&self, args: Value) -> Result<String> {
        if self.ctx.policy() == MemoryPolicy::Off {
            return Err(memory_disabled_error());
        }
        let store = self.ctx.store();
        let id = args
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(id) = id {
            let removed = store
                .delete(id)
                .await
                .map_err(|e| ZfError::Tool(format!("forget memory failed: {e}")))?;
            return if removed {
                Ok(format!("forgot memory (id: {id})"))
            } else {
                Ok(format!("no memory found with id `{id}`"))
            };
        }

        let query = args
            .get("query")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ZfError::Tool("forget_memory requires a non-empty `id` or `query`".into())
            })?;

        let mut ids_to_delete: Vec<String> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let user_entries = store
            .list(Scope::User, "")
            .await
            .map_err(|e| ZfError::Tool(format!("read memory failed: {e}")))?;
        let project_scope = self.ctx.workspace().trim().to_string();
        for entry in user_entries {
            if (entry.text.to_lowercase().contains(&query)
                || entry.tags.iter().any(|t| t.to_lowercase().contains(&query)))
                && seen.insert(entry.id.clone())
            {
                ids_to_delete.push(entry.id);
            }
        }
        if let Ok(project_entries) = store.list(Scope::Project, &project_scope).await {
            for entry in project_entries {
                if (entry.text.to_lowercase().contains(&query)
                    || entry.tags.iter().any(|t| t.to_lowercase().contains(&query)))
                    && seen.insert(entry.id.clone())
                {
                    ids_to_delete.push(entry.id);
                }
            }
        }

        if ids_to_delete.is_empty() {
            return Ok(format!("no memory matched `{query}`"));
        }
        let mut removed = 0usize;
        for id in &ids_to_delete {
            if store
                .delete(id)
                .await
                .map_err(|e| ZfError::Tool(format!("forget memory failed: {e}")))?
            {
                removed += 1;
            }
        }
        Ok(format!(
            "forgot {removed} memory(ies) matching `{query}` (ids: {})",
            ids_to_delete.join(", ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zf_memory::Store;

    fn manager_with(dir: &std::path::Path, policy: MemoryPolicy) -> RuntimeConfigManager {
        let mut config = crate::RuntimeConfig::new(dir);
        config.memory_policy = policy;
        RuntimeConfigManager::new(config, dir)
    }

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

    #[tokio::test]
    async fn save_deduplicates_and_scopes_project_to_workspace_root() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let store = Arc::new(FileStore::new(dir.path().join("memories")));
        let manager = manager_with(&workspace, MemoryPolicy::ExplicitOnly);
        let ctx = MemoryToolContext::new(Arc::clone(&store)).with_runtime_config(manager);
        let save = SaveMemoryTool::with_context(ctx.clone());
        let search = SearchMemoryTool::with_context(ctx);

        let first = save
            .call(json!({ "text": "Always run tests offline", "scope": "project" }))
            .await
            .unwrap();
        assert!(first.contains("saved memory"), "{first}");
        let second = save
            .call(json!({ "text": "always   run tests offline", "scope": "project" }))
            .await
            .unwrap();
        assert!(second.contains("updated existing memory"), "{second}");

        let entries = store
            .list(Scope::Project, &workspace.to_string_lossy())
            .await
            .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].project, workspace.to_string_lossy());

        // Project search also surfaces user-scoped memories.
        save.call(json!({ "text": "Prefers terse replies", "scope": "user" }))
            .await
            .unwrap();
        let found = search
            .call(json!({ "query": "terse", "scope": "project" }))
            .await
            .unwrap();
        assert!(found.contains("Prefers terse replies"), "{found}");
    }

    #[tokio::test]
    async fn off_policy_refuses_every_memory_tool() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(FileStore::new(dir.path().join("memories")));
        let manager = manager_with(dir.path(), MemoryPolicy::Off);
        let ctx = MemoryToolContext::new(store).with_runtime_config(manager);
        let save = SaveMemoryTool::with_context(ctx.clone());
        let search = SearchMemoryTool::with_context(ctx.clone());
        let forget = ForgetMemoryTool::with_context(ctx);

        for error in [
            save.call(json!({ "text": "x" })).await.unwrap_err(),
            search.call(json!({ "query": "x" })).await.unwrap_err(),
            forget.call(json!({ "query": "x" })).await.unwrap_err(),
        ] {
            assert!(
                error
                    .to_string()
                    .contains("Memory is currently disabled in settings."),
                "{error}"
            );
        }
    }

    #[tokio::test]
    async fn forget_memory_deletes_by_id_and_query() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(FileStore::new(dir.path().join("memories")));
        let save = SaveMemoryTool::new(Arc::clone(&store));
        let forget = ForgetMemoryTool::new(Arc::clone(&store));

        let saved = save.call(json!({ "text": "Prefer rustls" })).await.unwrap();
        let id = saved
            .split("id: ")
            .nth(1)
            .and_then(|rest| rest.split(')').next())
            .expect("saved message carries the id")
            .to_string();
        let gone = forget.call(json!({ "id": id })).await.unwrap();
        assert!(gone.contains("forgot memory"), "{gone}");
        assert!(store.list(Scope::User, "").await.unwrap().is_empty());

        save.call(json!({ "text": "Use make check for tests" }))
            .await
            .unwrap();
        let gone = forget.call(json!({ "query": "make check" })).await.unwrap();
        assert!(gone.contains("forgot 1 memory"), "{gone}");
        assert!(store.list(Scope::User, "").await.unwrap().is_empty());
    }
}
