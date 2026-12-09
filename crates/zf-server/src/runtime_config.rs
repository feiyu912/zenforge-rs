//! Runtime workspace / sandbox / approval configuration and its endpoints.
//!
//! `GET /config/runtime` reports the active settings and `POST
//! /config/runtime` validates and persists a new ones to
//! `<data-dir>/runtime-config.json`. The manager also turns the two mode
//! enums into the policy rules the runner's gate layer consults, so a
//! `sandbox_mode` or `approval_mode` change is enforced by the next tool call.

use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};

use std::collections::BTreeSet;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use zf_policy::{Decision, Policy, Rule, RuleMatch, RuleSet};

use crate::AppState;

/// File name of the persisted runtime configuration inside the data dir.
pub const RUNTIME_CONFIG_FILE: &str = "runtime-config.json";

/// Every built-in and server-registered tool name the restriction policy
/// names explicitly, so the deny-by-default engine allows the ones a mode
/// does not restrict.
const KNOWN_TOOLS: &[&str] = &[
    "read_file",
    "write_file",
    "list_dir",
    "apply_patch",
    "grep_files",
    "find_files",
    "web_fetch",
    "web_search",
    "web_batch_fetch",
    "web_find",
    "shell",
    "task",
    "todo",
    "save_memory",
    "search_memory",
];

/// How much the shell tool is confined to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxMode {
    /// No shell command may execute; file reads still work.
    ReadOnly,
    /// Commands run through the platform sandbox, confined to the workspace.
    #[default]
    WorkspaceWrite,
    /// No sandbox: commands run directly in the workspace.
    DangerFullAccess,
}

impl SandboxMode {
    /// Parses the wire/storage name; `None` for anything else.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "read_only" => Some(Self::ReadOnly),
            "workspace_write" => Some(Self::WorkspaceWrite),
            "danger_full_access" => Some(Self::DangerFullAccess),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::WorkspaceWrite => "workspace_write",
            Self::DangerFullAccess => "danger_full_access",
        }
    }
}

/// What the approval gate does with a tool call the policy asks about.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalMode {
    /// Prompt the operator for every gated tool call (default, fail-closed).
    #[default]
    Ask,
    /// Resolve every approval automatically.
    Auto,
    /// Refuse every gated tool call without asking.
    DenyAll,
}

impl ApprovalMode {
    /// Parses the wire/storage name; `None` for anything else.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "ask" => Some(Self::Ask),
            "auto" => Some(Self::Auto),
            "deny_all" => Some(Self::DenyAll),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Auto => "auto",
            Self::DenyAll => "deny_all",
        }
    }
}

/// Persisted runtime configuration document.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeConfig {
    pub workspace_root: String,
    pub sandbox_mode: SandboxMode,
    pub approval_mode: ApprovalMode,
}

impl RuntimeConfig {
    /// The starting configuration for a workspace with the safe defaults.
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            workspace_root: workspace_root.into().to_string_lossy().into_owned(),
            sandbox_mode: SandboxMode::default(),
            approval_mode: ApprovalMode::default(),
        }
    }
}

/// Owns the active configuration and the file it persists to.
#[derive(Clone)]
pub struct RuntimeConfigManager {
    current: Arc<RwLock<RuntimeConfig>>,
    path: PathBuf,
}

impl RuntimeConfigManager {
    /// Builds a manager around `current`, persisting to `data_dir`.
    pub fn new(current: RuntimeConfig, data_dir: &Path) -> Self {
        Self {
            current: Arc::new(RwLock::new(current)),
            path: data_dir.join(RUNTIME_CONFIG_FILE),
        }
    }

    /// Loads `<data_dir>/runtime-config.json`, returning `None` when absent.
    pub fn load(data_dir: &Path) -> std::io::Result<Option<RuntimeConfig>> {
        let path = data_dir.join(RUNTIME_CONFIG_FILE);
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|error| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("parse {}: {error}", path.display()),
                )
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Snapshot of the current configuration.
    pub fn snapshot(&self) -> RuntimeConfig {
        self.current
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Validates `update` against the current config and persists it.
    ///
    /// `workspace_root` must name an existing directory; unknown sandbox or
    /// approval mode strings are rejected. Omitted fields keep their current
    /// values.
    pub async fn apply(&self, update: RuntimeConfigUpdate) -> Result<RuntimeConfig, String> {
        let previous = self.snapshot();
        let workspace_root = match update.workspace_root.as_deref().map(str::trim) {
            Some(value) if !value.is_empty() => {
                let path = PathBuf::from(value);
                if !path.is_dir() {
                    return Err(format!(
                        "workspace_root `{value}` does not exist or is not a directory"
                    ));
                }
                path.to_string_lossy().into_owned()
            }
            Some(_) => return Err("workspace_root must not be blank".to_string()),
            None => previous.workspace_root,
        };
        let sandbox_mode = match update.sandbox_mode.as_deref() {
            Some(value) => SandboxMode::parse(value)
                .ok_or_else(|| format!("unknown sandbox_mode `{value}`"))?,
            None => previous.sandbox_mode,
        };
        let approval_mode = match update.approval_mode.as_deref() {
            Some(value) => ApprovalMode::parse(value)
                .ok_or_else(|| format!("unknown approval_mode `{value}`"))?,
            None => previous.approval_mode,
        };

        let next = RuntimeConfig {
            workspace_root,
            sandbox_mode,
            approval_mode,
        };
        self.persist(&next).await?;
        *self.current.write().unwrap_or_else(PoisonError::into_inner) = next.clone();
        Ok(next)
    }

    /// Translates the mode enums into policy rules for a fresh gate layer.
    ///
    /// The policy engine is deny-by-default, so when any restriction applies
    /// every known tool is named explicitly: restricted tools are denied and
    /// the rest are allowed. With `DenyAll` every tool is denied. With
    /// `ReadOnly` the mutating tools (`write_file`, `apply_patch`, `shell`)
    /// are denied. `Ask` and `Auto` leave the baseline policy untouched
    /// (`None`), because the approval broker and auto-resolver already carry
    /// those semantics.
    pub fn policy(&self) -> Option<Arc<Policy>> {
        let config = self.snapshot();
        let deny_all = config.approval_mode == ApprovalMode::DenyAll;
        let read_only = config.sandbox_mode == SandboxMode::ReadOnly;
        if !deny_all && !read_only {
            return None;
        }
        let mutating = ["write_file", "apply_patch", "shell"];
        let rules: Vec<Rule> = KNOWN_TOOLS
            .iter()
            .map(|tool| {
                let denied = deny_all || (read_only && mutating.contains(tool));
                Rule {
                    decision: if denied {
                        Decision::Deny
                    } else {
                        Decision::Allow
                    },
                    r#match: RuleMatch::ToolName((*tool).to_string()),
                }
            })
            .collect();
        let ruleset = RuleSet::new(rules).expect("static rule names are non-empty");
        Some(Arc::new(Policy::new(ruleset)))
    }

    async fn persist(&self, config: &RuntimeConfig) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(config)
            .map_err(|error| format!("serialize runtime config: {error}"))?;
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|error| format!("create data dir: {error}"))?;
        }
        tokio::fs::write(&self.path, bytes)
            .await
            .map_err(|error| format!("write {}: {error}", self.path.display()))
    }
}

/// Body of `POST /config/runtime`; every field is optional so an operator
/// can change one setting at a time.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct RuntimeConfigUpdate {
    #[serde(default)]
    pub workspace_root: Option<String>,
    #[serde(default)]
    pub sandbox_mode: Option<String>,
    #[serde(default)]
    pub approval_mode: Option<String>,
}

/// Current git branch of `workspace_root`, or `None` when it is not a git
/// repository (or `git` is unavailable).
async fn current_git_branch(workspace_root: &str) -> Option<String> {
    let output = tokio::process::Command::new("git")
        .arg("-C")
        .arg(workspace_root)
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let branch = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if branch.is_empty() || branch == "HEAD" {
        None
    } else {
        Some(branch)
    }
}

/// The runtime configuration body served by `GET /config/runtime`: stored
/// fields plus the detected git branch of `workspace_root`.
fn runtime_view_json(snapshot: &RuntimeConfig, git_branch: Option<String>) -> serde_json::Value {
    let mut body = serde_json::to_value(snapshot).unwrap_or_else(|_| serde_json::json!({}));
    body["git_branch"] = match git_branch {
        Some(branch) => serde_json::Value::String(branch),
        None => serde_json::Value::Null,
    };
    body
}

/// `GET /config/runtime`: the active workspace, safety modes, and git branch.
pub async fn get_runtime_config(State(state): State<AppState>) -> Response {
    let Some(manager) = state.runtime_config.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "runtime configuration is not managed" })),
        )
            .into_response();
    };
    let snapshot = manager.snapshot();
    let git_branch = current_git_branch(&snapshot.workspace_root).await;
    Json(runtime_view_json(&snapshot, git_branch)).into_response()
}

/// `POST /config/runtime`: validate and persist. `400` on a bad request.
pub async fn set_runtime_config(
    State(state): State<AppState>,
    Json(body): Json<RuntimeConfigUpdate>,
) -> Response {
    let Some(manager) = state.runtime_config.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "runtime configuration is not managed" })),
        )
            .into_response();
    };
    match manager.apply(body).await {
        Ok(config) => Json(config).into_response(),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": error })),
        )
            .into_response(),
    }
}

/// Most directory entries the workspace browser returns per listing.
const MAX_BROWSE_DIRS: usize = 200;

/// Query parameters of `GET /workspaces/browse`.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct BrowseParams {
    #[serde(default)]
    pub path: Option<String>,
}

/// One subdirectory row of `GET /workspaces/browse`.
#[derive(Clone, Debug, Serialize)]
pub struct BrowseDir {
    pub name: String,
    pub path: String,
}

/// Recents + subdirectories of one directory, as served by
/// `GET /workspaces/browse`.
#[derive(Clone, Debug, Serialize)]
pub struct BrowseResponse {
    pub current: String,
    pub parent: Option<String>,
    pub recent: Vec<String>,
    pub dirs: Vec<BrowseDir>,
}

/// The directory a `GET /workspaces/browse` call should list: the requested
/// path when given, else the live `workspace_root`, else `$HOME`.
fn browse_root(state: &AppState, requested: Option<&str>) -> String {
    if let Some(path) = requested.map(str::trim).filter(|path| !path.is_empty()) {
        return expand_tilde(path);
    }
    if let Some(workspace) = state.current_workspace()
        && !workspace.trim().is_empty()
    {
        return workspace;
    }
    home_dir().unwrap_or_else(|| "/".to_string())
}

/// Expands a leading `~` against `$HOME`; other paths pass through unchanged.
fn expand_tilde(path: &str) -> String {
    if let Some(rest) = path.strip_prefix('~') {
        let rest = rest.trim_start_matches('/');
        if let Some(home) = home_dir() {
            return if rest.is_empty() {
                home
            } else {
                format!("{}/{}", home.trim_end_matches('/'), rest)
            };
        }
    }
    path.to_string()
}

/// The operator's home directory, when the environment exposes one.
fn home_dir() -> Option<String> {
    std::env::var("HOME")
        .ok()
        .filter(|home| !home.trim().is_empty())
}

/// The parent directory of `path`, or `None` at the filesystem root.
fn parent_of(path: &str) -> Option<String> {
    Path::new(path)
        .parent()
        .map(|parent| parent.to_string_lossy().into_owned())
        .filter(|parent| !parent.is_empty())
}

/// Immediate subdirectories of `dir`: dot-prefixed entries skipped, sorted
/// alphabetically, capped at [`MAX_BROWSE_DIRS`]. Unreadable directories list
/// as empty so the browser can still show the path.
fn list_subdirs(dir: &str) -> Vec<BrowseDir> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dirs: Vec<BrowseDir> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || !entry.path().is_dir() {
                return None;
            }
            let path = entry.path().to_string_lossy().into_owned();
            Some(BrowseDir { name, path })
        })
        .collect();
    dirs.sort_by_key(|entry| entry.name.to_lowercase());
    dirs.truncate(MAX_BROWSE_DIRS);
    dirs
}

/// Recently used workspaces: the live `workspace_root` plus every workspace a
/// run was bound to, deduplicated in order.
fn recent_workspaces(state: &AppState) -> Vec<String> {
    let mut recent: Vec<String> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    if let Some(workspace) = state.current_workspace()
        && !workspace.trim().is_empty()
        && seen.insert(workspace.clone())
    {
        recent.push(workspace);
    }
    for run_id in state.session_meta.run_ids() {
        if let Some(workspace) = state.session_meta.workspace_of(&run_id)
            && !workspace.trim().is_empty()
            && seen.insert(workspace.clone())
        {
            recent.push(workspace);
        }
    }
    recent
}

/// `GET /workspaces/browse[?path=...]`: lists subdirectories of the requested
/// directory (defaulting to the live `workspace_root`, else `$HOME`).
pub async fn browse_workspaces(
    State(state): State<AppState>,
    Query(params): Query<BrowseParams>,
) -> Response {
    let current = browse_root(&state, params.path.as_deref());
    if !Path::new(&current).is_dir() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": format!("`{current}` is not a directory") })),
        )
            .into_response();
    }
    let parent = parent_of(&current);
    let dirs = list_subdirs(&current);
    Json(BrowseResponse {
        recent: recent_workspaces(&state),
        current,
        parent,
        dirs,
    })
    .into_response()
}

/// Wraps every tool of `registry` so each call re-reads the live runtime
/// configuration: `DenyAll` refuses every call, `ReadOnly` refuses the
/// mutating tools, and `shell` calls are routed through a sandbox chosen from
/// the current `sandbox_mode` (the inner registry's sandbox is a fallback for
/// `WorkspaceWrite`).
pub fn wrap_registry(
    registry: zf_tools::ToolRegistry,
    manager: RuntimeConfigManager,
) -> zf_tools::ToolRegistry {
    let mut wrapped = zf_tools::ToolRegistry::new();
    for name in registry.names() {
        if let Some(tool) = registry.get(name) {
            wrapped.register(Arc::new(GuardedTool {
                inner: tool,
                manager: manager.clone(),
            }));
        }
    }
    wrapped
}

/// One tool guarded by the live runtime configuration.
struct GuardedTool {
    inner: Arc<dyn zf_tools::Tool>,
    manager: RuntimeConfigManager,
}

#[async_trait::async_trait]
impl zf_tools::Tool for GuardedTool {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn description(&self) -> &str {
        self.inner.description()
    }

    fn parameters_schema(&self) -> serde_json::Value {
        self.inner.parameters_schema()
    }

    fn is_read_only(&self) -> bool {
        self.inner.is_read_only()
    }

    async fn call(&self, args: serde_json::Value) -> zf_core::Result<String> {
        let config = self.manager.snapshot();
        if config.approval_mode == ApprovalMode::DenyAll {
            return Err(zf_core::ZfError::Tool(format!(
                "tool `{}` denied: approval_mode is deny_all",
                self.inner.name()
            )));
        }
        if config.sandbox_mode == SandboxMode::ReadOnly
            && matches!(self.inner.name(), "write_file" | "apply_patch")
        {
            return Err(zf_core::ZfError::Tool(format!(
                "tool `{}` denied: sandbox_mode is read_only",
                self.inner.name()
            )));
        }
        if self.inner.name() == "shell" {
            return self.call_shell(&config, args).await;
        }
        self.inner.call(args).await
    }
}

impl GuardedTool {
    /// Runs the shell tool under a sandbox picked from the live mode.
    async fn call_shell(
        &self,
        config: &RuntimeConfig,
        args: serde_json::Value,
    ) -> zf_core::Result<String> {
        if config.sandbox_mode == SandboxMode::ReadOnly {
            return Err(zf_core::ZfError::Tool(
                "tool `shell` denied: sandbox_mode is read_only".to_string(),
            ));
        }
        if config.sandbox_mode == SandboxMode::DangerFullAccess {
            // Reconstruct the unsandboxed shell over the same workspace root.
            use zf_tools::Tool as _;
            let shell = zf_tools::ShellTool::new(&config.workspace_root)?;
            return shell.call(args).await;
        }
        // WorkspaceWrite: delegate to the inner tool, which is already wired
        // with the platform sandbox at startup.
        self.inner.call(args).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_parsers_accept_known_values_and_reject_unknown() {
        assert_eq!(SandboxMode::parse("read_only"), Some(SandboxMode::ReadOnly));
        assert_eq!(
            SandboxMode::parse("workspace_write"),
            Some(SandboxMode::WorkspaceWrite)
        );
        assert_eq!(
            SandboxMode::parse("DANGER_FULL_ACCESS"),
            Some(SandboxMode::DangerFullAccess)
        );
        assert_eq!(SandboxMode::parse("yolo"), None);
        assert_eq!(ApprovalMode::parse("ask"), Some(ApprovalMode::Ask));
        assert_eq!(ApprovalMode::parse("auto"), Some(ApprovalMode::Auto));
        assert_eq!(ApprovalMode::parse("deny_all"), Some(ApprovalMode::DenyAll));
        assert_eq!(ApprovalMode::parse("maybe"), None);
    }

    #[test]
    fn policy_denies_mutating_tools_in_read_only_mode() {
        let dir = tempfile::tempdir().unwrap();
        let manager = RuntimeConfigManager::new(
            RuntimeConfig {
                workspace_root: dir.path().display().to_string(),
                sandbox_mode: SandboxMode::ReadOnly,
                approval_mode: ApprovalMode::Ask,
            },
            dir.path(),
        );
        let policy = manager.policy().expect("read_only produces a policy");
        assert_eq!(policy.evaluate_tool("shell").decision, Decision::Deny);
        assert_eq!(policy.evaluate_tool("write_file").decision, Decision::Deny);
        assert_eq!(policy.evaluate_tool("read_file").decision, Decision::Allow);
    }

    #[test]
    fn default_modes_leave_policy_unrestricted() {
        let dir = tempfile::tempdir().unwrap();
        let manager = RuntimeConfigManager::new(RuntimeConfig::new(dir.path()), dir.path());
        assert!(manager.policy().is_none());
    }

    #[test]
    fn runtime_view_json_carries_git_branch() {
        let dir = tempfile::tempdir().unwrap();
        let snapshot = RuntimeConfig::new(dir.path());
        let with_branch = runtime_view_json(&snapshot, Some("main".to_string()));
        assert_eq!(with_branch["git_branch"], "main");
        assert_eq!(with_branch["sandbox_mode"], "workspace_write");
        let without_branch = runtime_view_json(&snapshot, None);
        assert!(without_branch["git_branch"].is_null());
    }

    fn test_state(dir: &Path) -> AppState {
        use crate::CyclingFakeModel;
        use zf_model::CompletionResponse;
        use zf_runtime::Runner;
        use zf_store::{JsonlEventLog, MemoryCheckpointStore};
        use zf_tools::ToolRegistry;

        let event_log = Arc::new(JsonlEventLog::new(dir.join("sessions")));
        let runner = Runner::new(
            Arc::new(CyclingFakeModel::new(vec![CompletionResponse::text("ok")])),
            ToolRegistry::with_builtins(dir).unwrap(),
            event_log.clone(),
            Arc::new(MemoryCheckpointStore::default()),
            zf_core::Config {
                max_steps: 4,
                workspace_root: dir.to_path_buf(),
            },
        );
        AppState::new(Arc::new(runner), event_log)
    }

    async fn browse_json(response: Response) -> serde_json::Value {
        use http_body_util::BodyExt;
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn browse_workspaces_lists_subdirectories_and_parent() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("beta")).unwrap();
        std::fs::create_dir(root.join("alpha")).unwrap();
        std::fs::create_dir(root.join(".hidden")).unwrap();
        std::fs::write(root.join("notes.txt"), "not a dir").unwrap();
        let manager = RuntimeConfigManager::new(RuntimeConfig::new(root), dir.path());
        let state = test_state(root).with_runtime_config(manager);

        let response = browse_workspaces(
            State(state),
            Query(BrowseParams {
                path: Some(root.to_string_lossy().into_owned()),
            }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = browse_json(response).await;
        assert_eq!(body["current"], root.to_string_lossy().as_ref());
        assert!(body["parent"].is_string(), "{body}");
        let names: Vec<&str> = body["dirs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["alpha", "beta"]);
        assert_eq!(
            body["recent"].as_array().unwrap().first().unwrap(),
            root.to_string_lossy().as_ref()
        );
    }
}
