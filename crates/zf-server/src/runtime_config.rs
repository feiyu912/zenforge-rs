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
    "forget_memory",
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

/// How freely the agent may save long-term memories.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryPolicy {
    /// Only save when the user explicitly asks to remember something, and
    /// never search when the answer is already in context (default).
    #[default]
    ExplicitOnly,
    /// Allow saving genuinely durable user preferences or architectural
    /// decisions, still forbidding ephemeral chat.
    Auto,
    /// Memory is disabled: tools refuse and no digest is injected.
    Off,
}

impl MemoryPolicy {
    /// Parses the wire/storage name; `None` for anything else.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "explicit_only" => Some(Self::ExplicitOnly),
            "auto" => Some(Self::Auto),
            "off" => Some(Self::Off),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ExplicitOnly => "explicit_only",
            Self::Auto => "auto",
            Self::Off => "off",
        }
    }
}

fn default_memory_policy() -> MemoryPolicy {
    MemoryPolicy::default()
}

/// Default context-usage ratio at which automatic compaction triggers.
pub const DEFAULT_AUTO_COMPACTION_THRESHOLD: f64 = 0.78;

fn default_auto_compaction_threshold() -> f64 {
    DEFAULT_AUTO_COMPACTION_THRESHOLD
}

/// Persisted runtime configuration document.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RuntimeConfig {
    pub workspace_root: String,
    pub sandbox_mode: SandboxMode,
    pub approval_mode: ApprovalMode,
    #[serde(default = "default_memory_policy")]
    pub memory_policy: MemoryPolicy,
    /// Which compaction strategy automatic compaction uses.
    #[serde(default)]
    pub compaction_strategy: zf_compaction::CompactionStrategyKind,
    /// Context-usage ratio (0.0–1.0) at which compaction triggers.
    #[serde(default = "default_auto_compaction_threshold")]
    pub auto_compaction_threshold: f64,
}

impl RuntimeConfig {
    /// The starting configuration for a workspace with the safe defaults.
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            workspace_root: workspace_root.into().to_string_lossy().into_owned(),
            sandbox_mode: SandboxMode::default(),
            approval_mode: ApprovalMode::default(),
            memory_policy: MemoryPolicy::default(),
            compaction_strategy: zf_compaction::CompactionStrategyKind::default(),
            auto_compaction_threshold: default_auto_compaction_threshold(),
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
        let memory_policy = match update.memory_policy.as_deref() {
            Some(value) => MemoryPolicy::parse(value)
                .ok_or_else(|| format!("unknown memory_policy `{value}`"))?,
            None => previous.memory_policy,
        };

        let compaction_strategy = match update.compaction_strategy.as_deref() {
            Some(value) => parse_compaction_strategy(value)
                .ok_or_else(|| format!("unknown compaction_strategy `{value}`"))?,
            None => previous.compaction_strategy,
        };
        let auto_compaction_threshold = match update.auto_compaction_threshold {
            Some(value) if for_compaction_threshold(value) => value,
            Some(_) => {
                return Err(
                    "auto_compaction_threshold must be a finite value in 0.0..=1.0".to_string(),
                );
            }
            None => previous.auto_compaction_threshold,
        };

        let next = RuntimeConfig {
            workspace_root,
            sandbox_mode,
            approval_mode,
            memory_policy,
            compaction_strategy,
            auto_compaction_threshold,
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
    #[serde(default)]
    pub memory_policy: Option<String>,
    #[serde(default)]
    pub compaction_strategy: Option<String>,
    #[serde(default)]
    pub auto_compaction_threshold: Option<f64>,
}

/// Parses the wire name of a [`zf_compaction::CompactionStrategyKind`].
fn parse_compaction_strategy(value: &str) -> Option<zf_compaction::CompactionStrategyKind> {
    use zf_compaction::CompactionStrategyKind;
    match value.trim().to_ascii_lowercase().as_str() {
        "tool_output_prune" => Some(CompactionStrategyKind::ToolOutputPrune),
        "recency_sliding" => Some(CompactionStrategyKind::RecencySliding),
        "full_overview_summary" => Some(CompactionStrategyKind::FullOverviewSummary),
        "hybrid" => Some(CompactionStrategyKind::Hybrid),
        _ => None,
    }
}

/// Whether `value` is a usable compaction threshold: finite and in `0.0..=1.0`.
fn for_compaction_threshold(value: f64) -> bool {
    value.is_finite() && (0.0..=1.0).contains(&value)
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

/// Runs `git` with `args` against `root`, returning stdout on success.
async fn git_stdout(root: &Path, args: &[&str]) -> Option<String> {
    let output = tokio::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Whether `root` lies inside a git work tree.
async fn is_git_workspace(root: &Path) -> bool {
    git_stdout(root, &["rev-parse", "--is-inside-work-tree"])
        .await
        .is_some_and(|text| text.trim() == "true")
}

/// One changed file row of `GET /workspace/diff`.
#[derive(Clone, Debug, Serialize)]
pub struct DiffFile {
    pub path: String,
    pub status: String,
    pub insertions: u64,
    pub deletions: u64,
}

/// Query parameters of `GET /workspace/diff`.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct DiffParams {
    #[serde(default)]
    pub file: Option<String>,
}

/// Largest unified diff returned in a `GET /workspace/diff` response body.
const MAX_DIFF_BYTES: usize = 128 * 1024;

/// Rejects absolute paths and `..` traversal in a diff's `?file=` selector.
fn valid_relative_path(path: &str) -> bool {
    if path.is_empty() || path.starts_with('/') || path.starts_with('\\') {
        return false;
    }
    !Path::new(path).components().any(|part| {
        matches!(
            part,
            std::path::Component::ParentDir
                | std::path::Component::RootDir
                | std::path::Component::Prefix(_)
        )
    })
}

/// Unstaged + staged per-file line counts parsed from `git diff --numstat`.
fn parse_numstat(text: &str) -> std::collections::HashMap<String, (u64, u64)> {
    let mut stats = std::collections::HashMap::new();
    for line in text.lines() {
        let mut parts = line.splitn(3, '\t');
        let (Some(insertions), Some(deletions), Some(path)) =
            (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        // Binary files report `-` for both counts.
        let insertions = insertions.parse::<u64>().unwrap_or(0);
        let deletions = deletions.parse::<u64>().unwrap_or(0);
        stats.insert(path.to_string(), (insertions, deletions));
    }
    stats
}

/// Porcelain status rows (`XY path`) mapped to path, with renames taking the
/// destination path.
fn parse_porcelain(text: &str) -> std::collections::BTreeMap<String, String> {
    let mut rows = std::collections::BTreeMap::new();
    for line in text.lines() {
        if line.len() < 4 {
            continue;
        }
        let (flags, raw_path) = line.split_at(3);
        let path = raw_path
            .rsplit_once(" -> ")
            .map_or(raw_path, |(_, to)| to)
            .trim_matches('"')
            .to_string();
        let code = flags.trim().chars().next().unwrap_or('?');
        let status = match code {
            '?' => "untracked",
            'A' => "added",
            'D' => "deleted",
            'R' => "renamed",
            'C' => "copied",
            'U' => "conflicted",
            _ => "modified",
        };
        rows.insert(path, status.to_string());
    }
    rows
}

/// `GET /workspace/diff[?file=<rel>]`: reports the live workspace git status
/// (branch, per-file line counts and an optional unified diff). A workspace
/// outside any git repository answers `is_git: false` rather than an error.
pub async fn get_workspace_diff(
    State(state): State<AppState>,
    Query(params): Query<DiffParams>,
) -> Response {
    let Some(manager) = state.runtime_config.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "runtime configuration is not managed" })),
        )
            .into_response();
    };
    let root = PathBuf::from(manager.snapshot().workspace_root);
    let selected = match params.file.as_deref() {
        Some(file) if !valid_relative_path(file) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "file must be a relative path inside the workspace" })),
            )
                .into_response();
        }
        Some(file) => Some(file.to_string()),
        None => None,
    };

    if !is_git_workspace(&root).await {
        return Json(serde_json::json!({
            "is_git": false,
            "branch": null,
            "insertions": 0,
            "deletions": 0,
            "files": [],
            "diff": null,
        }))
        .into_response();
    }

    let branch = current_git_branch(&root.display().to_string()).await;
    let status_text = git_stdout(&root, &["status", "--porcelain"])
        .await
        .unwrap_or_default();
    let unstaged = git_stdout(&root, &["diff", "--numstat"])
        .await
        .unwrap_or_default();
    let staged = git_stdout(&root, &["diff", "--cached", "--numstat"])
        .await
        .unwrap_or_default();

    let mut numstat = parse_numstat(&unstaged);
    for (path, counts) in parse_numstat(&staged) {
        let entry = numstat.entry(path).or_insert((0, 0));
        entry.0 += counts.0;
        entry.1 += counts.1;
    }

    let rows = parse_porcelain(&status_text);
    let mut files = Vec::with_capacity(rows.len());
    let (mut total_insertions, mut total_deletions) = (0u64, 0u64);
    for (path, status) in rows {
        let (insertions, deletions) = numstat.get(&path).copied().unwrap_or((0, 0));
        total_insertions += insertions;
        total_deletions += deletions;
        files.push(DiffFile {
            path,
            status,
            insertions,
            deletions,
        });
    }

    let diff = match &selected {
        Some(file) => {
            // Worktree diff for the file, plus staged changes if the path is
            // tracked in the index.
            let mut text = String::new();
            if let Some(part) = git_stdout(&root, &["diff", "--", file]).await {
                text.push_str(&part);
            }
            if let Some(part) = git_stdout(&root, &["diff", "--cached", "--", file]).await
                && !part.is_empty()
                && !text.contains(&part)
            {
                text.push_str(&part);
            }
            if text.len() > MAX_DIFF_BYTES {
                let mut cut = MAX_DIFF_BYTES;
                while cut > 0 && !text.is_char_boundary(cut) {
                    cut -= 1;
                }
                text.truncate(cut);
            }
            if text.is_empty() { None } else { Some(text) }
        }
        None => None,
    };

    Json(serde_json::json!({
        "is_git": true,
        "branch": branch,
        "insertions": total_insertions,
        "deletions": total_deletions,
        "files": files,
        "diff": diff,
    }))
    .into_response()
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

/// Virtual root path used by `GET /workspaces/browse` to list Windows drive
/// roots (`C:\`, `D:\`, ...). Clicking "Up" at a drive root returns to this.
pub const DRIVES_VIRTUAL_ROOT: &str = "__drives__";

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
///
/// Handles both `/` and `\` separators and preserves the separator style the
/// home path itself uses (Windows homes keep `\`, POSIX homes keep `/`).
fn expand_tilde(path: &str) -> String {
    if let Some(rest) = path.strip_prefix('~') {
        let rest = rest.trim_start_matches(['/', '\\']);
        if let Some(home) = home_dir() {
            if rest.is_empty() {
                return home;
            }
            let separator = if home.contains('\\') { '\\' } else { '/' };
            return format!(
                "{}{}{}",
                home.trim_end_matches(['/', '\\']),
                separator,
                rest
            );
        }
    }
    path.to_string()
}

/// The operator's home directory, resolved across platforms via
/// [`zf_core::user_home_dir`] so Windows finds `C:\Users\<name>` instead of
/// falling back to `"/"`.
fn home_dir() -> Option<String> {
    zf_core::user_home_dir().map(|home| home.to_string_lossy().into_owned())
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

/// Existing Windows drive roots (`C:\`, `D:\`, ...) as browse entries.
///
/// Checks every drive letter and keeps only those whose root directory exists.
fn windows_drive_roots() -> Vec<BrowseDir> {
    let mut drives: Vec<BrowseDir> = Vec::new();
    for letter in 'A'..='Z' {
        let root = format!("{letter}:\\");
        if Path::new(&root).is_dir() {
            drives.push(BrowseDir {
                name: root.clone(),
                path: root,
            });
        }
    }
    drives
}

/// Best-effort fallback directory for the workspace browser when the current
/// path is not a directory (e.g. a stale workspace_root): the home directory,
/// then the process working directory, then the platform root.
fn fallback_browse_dir() -> String {
    if let Some(home) = home_dir() {
        return home;
    }
    if let Ok(cwd) = std::env::current_dir() {
        return cwd.to_string_lossy().into_owned();
    }
    "/".to_string()
}

/// Resolves the "Up" target for `current`: the filesystem parent, or
/// [`DRIVES_VIRTUAL_ROOT`] when `current` is a drive root and `is_windows` is
/// true, so the user can switch drives without getting stuck.
fn parent_with_drives(current: &str, is_windows: bool) -> Option<String> {
    if let Some(parent) = parent_of(current) {
        return Some(parent);
    }
    if is_windows {
        return Some(DRIVES_VIRTUAL_ROOT.to_string());
    }
    None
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
///
/// On Windows, `?path=__drives__` lists the existing drive roots, and "Up"
/// from a drive root returns to that virtual listing.
pub async fn browse_workspaces(
    State(state): State<AppState>,
    Query(params): Query<BrowseParams>,
) -> Response {
    let requested = params
        .path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty());
    if requested == Some(DRIVES_VIRTUAL_ROOT) {
        let dirs = if cfg!(target_os = "windows") {
            windows_drive_roots()
        } else {
            Vec::new()
        };
        return Json(BrowseResponse {
            current: DRIVES_VIRTUAL_ROOT.to_string(),
            parent: None,
            recent: recent_workspaces(&state),
            dirs,
        })
        .into_response();
    }

    let mut current = browse_root(&state, params.path.as_deref());
    if !Path::new(&current).is_dir() {
        // Never leave the folder picker stuck: fall back to a usable directory.
        let fallback = fallback_browse_dir();
        if Path::new(&fallback).is_dir() {
            current = fallback;
        } else {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": format!("`{current}` is not a directory") })),
            )
                .into_response();
        }
    }
    let parent = parent_with_drives(&current, cfg!(target_os = "windows"));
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
        assert_eq!(
            MemoryPolicy::parse("explicit_only"),
            Some(MemoryPolicy::ExplicitOnly)
        );
        assert_eq!(MemoryPolicy::parse("AUTO"), Some(MemoryPolicy::Auto));
        assert_eq!(MemoryPolicy::parse("off"), Some(MemoryPolicy::Off));
        assert_eq!(MemoryPolicy::parse("sometimes"), None);
        assert_eq!(MemoryPolicy::default(), MemoryPolicy::ExplicitOnly);
    }

    #[test]
    fn policy_denies_mutating_tools_in_read_only_mode() {
        let dir = tempfile::tempdir().unwrap();
        let manager = RuntimeConfigManager::new(
            RuntimeConfig {
                workspace_root: dir.path().display().to_string(),
                sandbox_mode: SandboxMode::ReadOnly,
                approval_mode: ApprovalMode::Ask,
                memory_policy: MemoryPolicy::ExplicitOnly,
                compaction_strategy: zf_compaction::CompactionStrategyKind::default(),
                auto_compaction_threshold: DEFAULT_AUTO_COMPACTION_THRESHOLD,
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
    fn legacy_runtime_config_deserializes_with_compaction_defaults() {
        let legacy = serde_json::json!({
            "workspace_root": "/tmp/ws",
            "sandbox_mode": "workspace_write",
            "approval_mode": "ask",
            "memory_policy": "explicit_only",
        });
        let parsed: RuntimeConfig = serde_json::from_value(legacy).unwrap();
        assert_eq!(
            parsed.compaction_strategy,
            zf_compaction::CompactionStrategyKind::Hybrid
        );
        assert_eq!(
            parsed.auto_compaction_threshold,
            DEFAULT_AUTO_COMPACTION_THRESHOLD
        );

        // Round-tripping a config with non-default compaction settings works too.
        let mut updated = RuntimeConfig::new("/tmp/ws");
        updated.compaction_strategy = zf_compaction::CompactionStrategyKind::RecencySliding;
        updated.auto_compaction_threshold = 0.9;
        let round_trip: RuntimeConfig =
            serde_json::from_value(serde_json::to_value(&updated).unwrap()).unwrap();
        assert_eq!(round_trip, updated);
        assert_eq!(
            parse_compaction_strategy("full_overview_summary"),
            Some(zf_compaction::CompactionStrategyKind::FullOverviewSummary)
        );
        assert_eq!(parse_compaction_strategy("nope"), None);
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

    #[test]
    fn expand_tilde_handles_both_separators() {
        // A bare `~` expands to the resolved home directory.
        if let Some(home) = home_dir() {
            assert_eq!(expand_tilde("~"), home);
            // Subpaths are joined with the separator style of the home path,
            // and both `/` and `\` after `~` are accepted.
            let slash = expand_tilde("~/work");
            let backslash = expand_tilde("~\\work");
            assert_eq!(slash, backslash);
            assert!(slash.ends_with("work"), "{slash}");
        }
        // Non-tilde paths pass through unchanged.
        assert_eq!(expand_tilde("/abs/path"), "/abs/path");
        assert_eq!(expand_tilde(r"C:\work"), r"C:\work");
    }

    #[tokio::test]
    async fn browse_workspaces_falls_back_on_stale_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let manager = RuntimeConfigManager::new(RuntimeConfig::new(root), dir.path());
        let state = test_state(root).with_runtime_config(manager);

        // A nonexistent path must not 400: it falls back to a usable directory.
        let response = browse_workspaces(
            State(state),
            Query(BrowseParams {
                path: Some("/nonexistent/definitely/missing".to_string()),
            }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = browse_json(response).await;
        let current = body["current"].as_str().unwrap();
        assert!(
            Path::new(current).is_dir(),
            "fallback current `{current}` must be an existing directory"
        );
    }

    #[test]
    fn parent_of_drive_root_returns_virtual_root_on_windows() {
        // At a Windows drive root, "Up" returns to the virtual drive list.
        assert_eq!(
            parent_with_drives(r"C:\", true),
            Some(DRIVES_VIRTUAL_ROOT.to_string())
        );
        // At a POSIX root there is nowhere to go.
        assert_eq!(parent_with_drives("/", false), None);
        // Below a root, the real parent is unchanged on every platform.
        assert_eq!(
            parent_with_drives("/Users/ada", true),
            Some("/Users".to_string())
        );
        assert_eq!(
            parent_with_drives("/Users/ada", false),
            Some("/Users".to_string())
        );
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

    /// Runs a git command in `dir`, panicking with git's stderr on failure.
    fn git(dir: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("git must be installed for the workspace diff test");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    #[tokio::test]
    async fn workspace_diff_reports_changed_files_and_unified_diff() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-b", "main"]);
        git(root, &["config", "user.email", "test@example.com"]);
        git(root, &["config", "user.name", "Test"]);
        std::fs::write(root.join("hello.txt"), "one\ntwo\nthree\n").unwrap();
        git(root, &["add", "hello.txt"]);
        git(root, &["commit", "-m", "initial"]);

        // Modify the tracked file: one line changed, one line added.
        std::fs::write(root.join("hello.txt"), "one\nTWO\nthree\nfour\n").unwrap();

        let manager = RuntimeConfigManager::new(RuntimeConfig::new(root), root);
        let state = test_state(root).with_runtime_config(manager);

        let response =
            get_workspace_diff(State(state.clone()), Query(DiffParams { file: None })).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = browse_json(response).await;
        assert_eq!(body["is_git"], true);
        assert_eq!(body["branch"], "main");
        assert_eq!(body["insertions"], 2);
        assert_eq!(body["deletions"], 1);
        let files = body["files"].as_array().unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0]["path"], "hello.txt");
        assert_eq!(files[0]["status"], "modified");
        assert_eq!(files[0]["insertions"], 2);
        assert_eq!(files[0]["deletions"], 1);
        assert!(body["diff"].is_null());

        // Selecting the file returns the unified diff.
        let response = get_workspace_diff(
            State(state.clone()),
            Query(DiffParams {
                file: Some("hello.txt".into()),
            }),
        )
        .await;
        let body = browse_json(response).await;
        let diff = body["diff"].as_str().expect("selected file returns diff");
        assert!(
            diff.contains("diff --git a/hello.txt b/hello.txt"),
            "{diff}"
        );
        assert!(diff.contains("-two"), "{diff}");
        assert!(diff.contains("+TWO"), "{diff}");
        assert!(diff.contains("+four"), "{diff}");

        // Path traversal is rejected.
        let response = get_workspace_diff(
            State(state),
            Query(DiffParams {
                file: Some("../outside.txt".into()),
            }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn workspace_diff_reports_non_git_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let manager = RuntimeConfigManager::new(RuntimeConfig::new(root), root);
        let state = test_state(root).with_runtime_config(manager);

        let response = get_workspace_diff(State(state), Query(DiffParams::default())).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = browse_json(response).await;
        assert_eq!(body["is_git"], false);
        assert!(body["branch"].is_null());
        assert_eq!(body["insertions"], 0);
        assert_eq!(body["deletions"], 0);
        assert_eq!(body["files"].as_array().unwrap().len(), 0);
        assert!(body["diff"].is_null());
    }
}
