//! Condition watchers: "notify me when X changes".
//!
//! A bot may carry a list of [`BotWatcher`]s, each describing a `git`
//! repository, a `path` on disk or a `web` URL to watch. Every check hashes
//! the watcher's current observable state into a fingerprint; the first time
//! a watcher is checked the fingerprint is recorded as a baseline WITHOUT
//! triggering the bot, so a freshly created watcher never spams on start.
//! Later checks compare: when the fingerprint moves, the stored state is
//! updated, the bot is run with `trigger = "watcher"` and a short prompt
//! describing the change, and the caller is told which watchers fired.
//!
//! Fingerprints live in `bot-watcher-state.json` under the server data dir.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use axum::Json;
use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::AppState;
use crate::bots::{BotDefinition, BotSupervisor, TriggerOutcome, trigger};

/// File name of the persisted watcher fingerprints inside the data dir.
pub const WATCHER_STATE_FILE: &str = "bot-watcher-state.json";
/// Shortest allowed interval between watcher checks.
pub const MIN_INTERVAL_SECS: u64 = 30;
/// Default interval when a watcher does not specify one.
pub const DEFAULT_INTERVAL_SECS: u64 = 300;
/// How often the background loop wakes to look for due watchers.
const WATCHER_TICK: Duration = Duration::from_secs(30);

const MAX_PATH_DEPTH: usize = 3;
const MAX_PATH_ENTRIES: usize = 500;
const MAX_WEB_TEXT_BYTES: usize = 200 * 1024;

/// One condition watcher attached to a bot definition.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BotWatcher {
    /// Stable id of the watcher; assigned by the server when empty.
    #[serde(default)]
    pub id: String,
    /// `git`, `path` or `web`.
    #[serde(default)]
    pub kind: String,
    /// Repository/path to watch, or URL to fetch.
    #[serde(default)]
    pub target: String,
    /// Seconds between checks (clamped up to [`MIN_INTERVAL_SECS`], defaults
    /// to [`DEFAULT_INTERVAL_SECS`] when zero).
    #[serde(default = "default_interval_secs")]
    pub interval_secs: u64,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_interval_secs() -> u64 {
    DEFAULT_INTERVAL_SECS
}

fn default_enabled() -> bool {
    true
}

impl BotWatcher {
    /// Normalizes a watcher received from a request: trims fields, assigns an
    /// id when empty, clamps the interval and defaults `enabled` to true.
    pub fn normalized(mut self) -> Self {
        self.id = self.id.trim().to_string();
        if self.id.is_empty() {
            self.id = Uuid::now_v7().to_string();
        }
        self.kind = self.kind.trim().to_ascii_lowercase();
        self.target = self.target.trim().to_string();
        self.interval_secs = if self.interval_secs == 0 {
            DEFAULT_INTERVAL_SECS
        } else {
            self.interval_secs.max(MIN_INTERVAL_SECS)
        };
        self
    }

    /// The effective interval as a `Duration`.
    pub fn interval(&self) -> Duration {
        Duration::from_secs(self.interval_secs.max(MIN_INTERVAL_SECS))
    }
}

/// Normalizes a list of watchers from a create/update request.
pub(crate) fn normalize_watchers(watchers: Vec<BotWatcher>) -> Vec<BotWatcher> {
    watchers.into_iter().map(BotWatcher::normalized).collect()
}

/// Last observed fingerprint of one watcher.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct WatcherState {
    #[serde(default)]
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_checked_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_triggered_at: Option<String>,
}

/// Durable map of watcher id → last observed state, backed by
/// `bot-watcher-state.json` under the data dir.
#[derive(Clone, Default)]
pub struct WatcherStateStore {
    states: Arc<RwLock<HashMap<String, WatcherState>>>,
    path: PathBuf,
}

impl WatcherStateStore {
    /// Opens the store from `data_dir`; a missing file starts empty. An empty
    /// path keeps the store in memory only.
    pub fn open(data_dir: impl Into<PathBuf>) -> std::io::Result<Self> {
        let data_dir = data_dir.into();
        let path = if data_dir.as_os_str().is_empty() {
            PathBuf::new()
        } else {
            data_dir.join(WATCHER_STATE_FILE)
        };
        let states = if path.as_os_str().is_empty() {
            HashMap::new()
        } else {
            match std::fs::read(&path) {
                Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| {
                    std::io::Error::new(
                        ErrorKind::InvalidData,
                        format!("parse {}: {error}", path.display()),
                    )
                })?,
                Err(error) if error.kind() == ErrorKind::NotFound => HashMap::new(),
                Err(error) => return Err(error),
            }
        };
        Ok(Self {
            states: Arc::new(RwLock::new(states)),
            path,
        })
    }

    /// A purely in-memory store for tests and unconfigured servers.
    pub fn in_memory() -> Self {
        Self::default()
    }

    /// The stored state of `watcher_id`, if this watcher has been checked.
    pub fn get(&self, watcher_id: &str) -> Option<WatcherState> {
        self.states
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(watcher_id)
            .cloned()
    }

    /// Records `state` for `watcher_id` and persists the map.
    pub fn put(&self, watcher_id: &str, state: WatcherState) {
        let snapshot = {
            let mut states = self.states.write().unwrap_or_else(PoisonError::into_inner);
            states.insert(watcher_id.to_string(), state);
            states.clone()
        };
        let _ = self.persist(&snapshot);
    }

    fn persist(&self, states: &HashMap<String, WatcherState>) -> std::io::Result<()> {
        if self.path.as_os_str().is_empty() {
            return Ok(());
        }
        let bytes = serde_json::to_vec_pretty(states).map_err(std::io::Error::other)?;
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let temp = self.path.with_extension("json.tmp");
        std::fs::write(&temp, bytes)?;
        std::fs::rename(&temp, &self.path)
    }
}

/// Result of evaluating one watcher during a check pass.
#[derive(Clone, Debug, Serialize)]
pub struct WatcherCheck {
    pub watcher_id: String,
    pub kind: String,
    pub target: String,
    /// `baseline` (first observation, no trigger), `unchanged`, `changed` or
    /// `error`.
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Summary of one `POST /bots/{id}/watchers/check` request.
#[derive(Clone, Debug, Serialize)]
pub struct WatcherCheckReport {
    pub checked: usize,
    pub triggered: bool,
    pub changes: Vec<String>,
}

/// Hex lowercase SHA-256 of `bytes`.
fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Computes the current fingerprint and a concise human summary for
/// `watcher`, dispatching on `kind`.
pub async fn compute_watcher_fingerprint(watcher: &BotWatcher) -> Result<(String, String), String> {
    match watcher.kind.as_str() {
        "path" => fingerprint_path(&watcher.target).await,
        "git" => fingerprint_git(&watcher.target).await,
        "web" => fingerprint_web(&watcher.target).await,
        other => Err(format!(
            "unsupported watcher kind `{other}` (expected `git`, `path` or `web`)"
        )),
    }
}

fn mtime_secs(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// Walks `target` (a file or directory) up to [`MAX_PATH_DEPTH`] levels and
/// [`MAX_PATH_ENTRIES`] entries, skipping VCS/dependency/build directories,
/// and hashes the sorted `(relative path, size, mtime secs)` listing.
async fn fingerprint_path(target: &str) -> Result<(String, String), String> {
    let target = target.trim();
    if target.is_empty() {
        return Err("watcher target is empty".to_string());
    }
    let root = PathBuf::from(target);
    let target_owned = root.clone();
    let listing = tokio::task::spawn_blocking(move || walk_path(&target_owned))
        .await
        .map_err(|error| format!("walk {target}: {error}"))??;
    let mut hasher = Sha256::new();
    for line in &listing {
        hasher.update(line.as_bytes());
        hasher.update(b"\n");
    }
    let fingerprint = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let summary = format!(
        "path {target}: {} entries ({} bytes)",
        listing.len(),
        listing
            .iter()
            .filter_map(|line| line
                .rsplit_once('\t')
                .and_then(|(_, size)| size.parse::<u64>().ok()))
            .sum::<u64>()
    );
    Ok((fingerprint, summary))
}

fn walk_path(root: &Path) -> Result<Vec<String>, String> {
    let meta =
        std::fs::metadata(root).map_err(|error| format!("read {}: {error}", root.display()))?;
    if meta.is_file() {
        let line = format!(
            "{}\t{}\t{}",
            root.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            meta.len(),
            mtime_secs(&meta)
        );
        return Ok(vec![line]);
    }
    if !meta.is_dir() {
        return Err(format!("{} is not a file or directory", root.display()));
    }
    let mut lines: Vec<String> = Vec::new();
    collect_dir(root, root, 0, &mut lines)?;
    lines.sort();
    Ok(lines)
}

fn collect_dir(
    root: &Path,
    dir: &Path,
    depth: usize,
    lines: &mut Vec<String>,
) -> Result<(), String> {
    if depth > MAX_PATH_DEPTH || lines.len() >= MAX_PATH_ENTRIES {
        return Ok(());
    }
    let entries =
        std::fs::read_dir(dir).map_err(|error| format!("read dir {}: {error}", dir.display()))?;
    for entry in entries.flatten() {
        if lines.len() >= MAX_PATH_ENTRIES {
            break;
        }
        let name = entry.file_name();
        let name_text = name.to_string_lossy();
        if matches!(name_text.as_ref(), ".git" | "node_modules" | "target") {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        let relative = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        if meta.is_dir() {
            if depth < MAX_PATH_DEPTH {
                collect_dir(root, &path, depth + 1, lines)?;
            }
        } else if meta.is_file() {
            lines.push(format!("{relative}\t{}\t{}", meta.len(), mtime_secs(&meta)));
        }
    }
    Ok(())
}

/// Runs `git -C <target> rev-parse HEAD` and `git status --porcelain`, hashes
/// the combined output and summarizes HEAD + dirty entry count.
async fn fingerprint_git(target: &str) -> Result<(String, String), String> {
    let target = target.trim();
    if target.is_empty() {
        return Err("watcher target is empty".to_string());
    }
    let target_path = PathBuf::from(target);
    let head = git_stdout(&target_path, &["rev-parse", "HEAD"]).await;
    let status = git_stdout(&target_path, &["status", "--porcelain"]).await;
    let (head, status) = match (head, status) {
        (Some(head), Some(status)) => (head, status),
        (None, _) => {
            return Err(format!(
                "`git -C {target} rev-parse HEAD` failed (not a git repository?)"
            ));
        }
        (_, None) => {
            return Err(format!("`git -C {target} status --porcelain` failed"));
        }
    };
    let head_line = head.trim().lines().next().unwrap_or("").to_string();
    let dirty_count = status
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count();
    let combined = format!("{}\n{}", head.trim(), status);
    let fingerprint = sha256_hex(combined.as_bytes());
    let short = head_line.chars().take(12).collect::<String>();
    let summary = format!("git {target}: HEAD {short} (+{dirty_count} uncommitted)");
    Ok((fingerprint, summary))
}

async fn git_stdout(dir: &Path, args: &[&str]) -> Option<String> {
    let output = tokio::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Fetches `target` over HTTP(S) with a 10s timeout, strips script/style and
/// HTML tags, collapses whitespace and hashes the normalized text (bounded
/// to [`MAX_WEB_TEXT_BYTES`]).
async fn fingerprint_web(target: &str) -> Result<(String, String), String> {
    let target = target.trim();
    if target.is_empty() {
        return Err("watcher target is empty".to_string());
    }
    let url = zf_web::validate_url(target).map_err(|error| error.to_string())?;
    let client =
        zf_web::build_client(Duration::from_secs(10)).map_err(|error| error.to_string())?;
    let response = client
        .get(url.clone())
        .send()
        .await
        .map_err(|error| format!("fetch {target} failed: {error}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("fetch {target} returned HTTP {}", status.as_u16()));
    }
    let body = response.text().await.unwrap_or_default();
    let normalized = normalize_web_text(&body);
    let bounded = truncate_bytes(&normalized, MAX_WEB_TEXT_BYTES);
    let fingerprint = sha256_hex(bounded.as_bytes());
    let summary = format!(
        "web {target}: HTTP {} · {} chars",
        status.as_u16(),
        bounded.chars().count()
    );
    Ok((fingerprint, summary))
}

/// Strips `<script>`/`<style>` blocks and remaining HTML tags, then collapses
/// runs of whitespace into single spaces.
fn normalize_web_text(body: &str) -> String {
    let text = zf_tools::html_text::html_to_text(body);
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Truncates `text` to at most `max` bytes, on a char boundary.
fn truncate_bytes(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339()
}

/// Evaluates every enabled watcher of `bot`, applying the baseline rule: the
/// first check of a watcher records its fingerprint without triggering; a
/// later fingerprint change triggers the bot once per changed watcher with
/// `trigger = "watcher"` and a prompt describing the change.
///
/// When `only_due` is true, watchers whose last check is newer than their
/// interval are skipped. Returns the per-watcher check rows and whether any
/// trigger started.
pub async fn check_bot_watchers(
    state: &AppState,
    supervisor: &BotSupervisor,
    watchers_store: &WatcherStateStore,
    bot_id: &str,
    only_due: bool,
) -> Vec<WatcherCheck> {
    let Some(bot) = supervisor.get(bot_id) else {
        return Vec::new();
    };
    let mut checks: Vec<WatcherCheck> = Vec::new();
    for watcher in &bot.watchers {
        if !watcher.enabled {
            continue;
        }
        if only_due
            && let Some(previous) = watchers_store.get(&watcher.id)
            && let Some(last_checked) = previous
                .last_checked_at
                .as_deref()
                .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
        {
            let elapsed = chrono::Utc::now()
                .signed_duration_since(last_checked.with_timezone(&chrono::Utc))
                .num_seconds()
                .max(0) as u64;
            if elapsed < watcher.interval().as_secs() {
                continue;
            }
        }
        let check = check_single_watcher(state, watchers_store, &bot, watcher).await;
        checks.push(check);
    }
    checks
}

/// Evaluates one watcher for `bot` and applies the baseline/change rules.
async fn check_single_watcher(
    state: &AppState,
    watchers_store: &WatcherStateStore,
    bot: &BotDefinition,
    watcher: &BotWatcher,
) -> WatcherCheck {
    let previous = watchers_store.get(&watcher.id);
    let (fingerprint, summary) = match compute_watcher_fingerprint(watcher).await {
        Ok(pair) => pair,
        Err(error) => {
            return WatcherCheck {
                watcher_id: watcher.id.clone(),
                kind: watcher.kind.clone(),
                target: watcher.target.clone(),
                status: "error".to_string(),
                fingerprint: None,
                summary: None,
                error: Some(error),
            };
        }
    };
    let checked_at = now_rfc3339();
    let Some(previous) = previous.filter(|state| !state.fingerprint.is_empty()) else {
        // First observation: record the baseline without triggering.
        watchers_store.put(
            &watcher.id,
            WatcherState {
                fingerprint: fingerprint.clone(),
                last_checked_at: Some(checked_at),
                last_triggered_at: None,
            },
        );
        return WatcherCheck {
            watcher_id: watcher.id.clone(),
            kind: watcher.kind.clone(),
            target: watcher.target.clone(),
            status: "baseline".to_string(),
            fingerprint: Some(fingerprint),
            summary: Some(summary),
            error: None,
        };
    };
    if previous.fingerprint == fingerprint {
        watchers_store.put(
            &watcher.id,
            WatcherState {
                fingerprint,
                last_checked_at: Some(checked_at),
                last_triggered_at: previous.last_triggered_at,
            },
        );
        return WatcherCheck {
            watcher_id: watcher.id.clone(),
            kind: watcher.kind.clone(),
            target: watcher.target.clone(),
            status: "unchanged".to_string(),
            fingerprint: previous.fingerprint.into(),
            summary: Some(summary),
            error: None,
        };
    }
    let triggered_at = now_rfc3339();
    let prompt = build_change_prompt(&bot.name, watcher, &summary);
    let outcome = trigger(state, &bot.id, crate::bots::TRIGGER_WATCHER, Some(prompt));
    let (status, error) = match &outcome {
        TriggerOutcome::Started { .. } => ("changed".to_string(), None),
        TriggerOutcome::Skipped { .. } => (
            "skipped_overlap".to_string(),
            Some("bot is already running".to_string()),
        ),
        TriggerOutcome::NotFound => ("error".to_string(), Some("bot not found".to_string())),
        TriggerOutcome::Disabled => ("error".to_string(), Some("bot is disabled".to_string())),
    };
    let fired = matches!(outcome, TriggerOutcome::Started { .. });
    watchers_store.put(
        &watcher.id,
        WatcherState {
            fingerprint: fingerprint.clone(),
            last_checked_at: Some(checked_at),
            last_triggered_at: fired.then_some(triggered_at),
        },
    );
    WatcherCheck {
        watcher_id: watcher.id.clone(),
        kind: watcher.kind.clone(),
        target: watcher.target.clone(),
        status,
        fingerprint: Some(fingerprint),
        summary: Some(summary),
        error,
    }
}

fn build_change_prompt(bot_name: &str, watcher: &BotWatcher, summary: &str) -> String {
    format!(
        "Watcher alert for {bot_name}: the {kind} target `{target}` changed ({summary}). \
Inspect what changed and report a concise update.",
        kind = watcher.kind,
        target = watcher.target
    )
}

/// Summarizes `checks` into the public check report shape.
pub fn report_of(checks: Vec<WatcherCheck>) -> WatcherCheckReport {
    let checked = checks.len();
    let changes: Vec<String> = checks
        .iter()
        .filter(|check| check.status == "changed")
        .map(|check| {
            check
                .summary
                .clone()
                .unwrap_or_else(|| format!("{} {} changed", check.kind, check.target))
        })
        .collect();
    let triggered = checks.iter().any(|check| check.status == "changed");
    WatcherCheckReport {
        checked,
        triggered,
        changes,
    }
}

/// Runs one background pass over every enabled bot's due watchers.
pub async fn tick_due_watchers(
    state: &AppState,
    supervisor: &BotSupervisor,
    watchers_store: &WatcherStateStore,
) -> usize {
    let mut fired = 0usize;
    for bot in supervisor.list() {
        if !bot.enabled || bot.watchers.is_empty() {
            continue;
        }
        let checks = check_bot_watchers(state, supervisor, watchers_store, &bot.id, true).await;
        fired += checks
            .iter()
            .filter(|check| check.status == "changed")
            .count();
    }
    fired
}

/// Spawns the background watcher loop: every 30 seconds it checks due
/// enabled watchers of every enabled bot.
pub fn spawn_watcher_loop(
    supervisor: Arc<BotSupervisor>,
    watchers_store: WatcherStateStore,
    state: AppState,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(WATCHER_TICK);
        loop {
            ticker.tick().await;
            tick_due_watchers(&state, &supervisor, &watchers_store).await;
        }
    })
}

/// `POST /bots/{id}/watchers/check`: immediately evaluates every enabled
/// watcher of the bot and reports what was checked or triggered.
pub(crate) async fn check_watchers_endpoint(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
) -> Response {
    let Some(supervisor) = state.bots.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "bots are not configured" })),
        )
            .into_response();
    };
    let Some(watchers_store) = state.watchers.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "watchers are not configured" })),
        )
            .into_response();
    };
    if supervisor.get(&id).is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("unknown bot `{id}`") })),
        )
            .into_response();
    }
    let checks = check_bot_watchers(&state, supervisor, watchers_store, &id, false).await;
    let report = report_of(checks.clone());
    Json(json!({
        "checked": report.checked,
        "triggered": report.triggered,
        "changes": report.changes,
        "results": checks,
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use axum::response::Response;
    use http_body_util::BodyExt;
    use serde_json::json;
    use tower::ServiceExt;
    use zf_core::Config;
    use zf_model::CompletionResponse;
    use zf_runtime::Runner;
    use zf_store::{JsonlEventLog, MemoryCheckpointStore};
    use zf_tools::ToolRegistry;

    use super::*;
    use crate::bots::BotSupervisor;
    use crate::{AppState, CyclingFakeModel, build_router};

    fn watcher_state(
        dir: &Path,
        supervisor: BotSupervisor,
        watchers: WatcherStateStore,
    ) -> AppState {
        let event_log = Arc::new(JsonlEventLog::new(dir.join("sessions")));
        let checkpoints = Arc::new(MemoryCheckpointStore::default());
        let runner = Runner::new(
            Arc::new(CyclingFakeModel::new(vec![CompletionResponse::text(
                "watched",
            )])),
            ToolRegistry::with_builtins(dir).unwrap(),
            event_log.clone(),
            checkpoints.clone(),
            Config {
                max_steps: 4,
                workspace_root: dir.to_path_buf(),
            },
        );
        AppState::new(Arc::new(runner), event_log)
            .with_bots(Arc::new(supervisor))
            .with_watchers(watchers)
            .with_checkpoints(checkpoints)
    }

    async fn wait_activity_settled(
        supervisor: &BotSupervisor,
        bot_id: &str,
    ) -> crate::bots::BotActivity {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let list = supervisor.activity(Some(bot_id));
                if let Some(entry) = list.first()
                    && entry.status != "running"
                {
                    return entry.clone();
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("watcher activity should settle")
    }

    async fn response_json(response: Response) -> serde_json::Value {
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn path_watcher_seeds_baseline_then_triggers_on_change() {
        let dir = tempfile::tempdir().unwrap();
        let watched = dir.path().join("watched");
        std::fs::create_dir_all(&watched).unwrap();
        std::fs::write(watched.join("a.txt"), "one").unwrap();

        let supervisor = BotSupervisor::open(dir.path()).unwrap();
        let watchers = WatcherStateStore::in_memory();
        let app = build_router(watcher_state(
            dir.path(),
            supervisor.clone(),
            watchers.clone(),
        ));

        let created = response_json(
            app.clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/bots")
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({
                                "name": "Path Watcher",
                                "instructions": "report changes",
                                "watchers": [{
                                    "kind": "path",
                                    "target": watched.to_string_lossy(),
                                    "interval_secs": 30
                                }]
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        let id = created["id"].as_str().unwrap().to_string();
        assert_eq!(created["watchers"][0]["kind"], "path");
        assert!(!created["watchers"][0]["id"].as_str().unwrap().is_empty());

        // First check records the baseline without triggering.
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/bots/{id}/watchers/check"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let first = response_json(response).await;
        assert_eq!(first["checked"], 1);
        assert_eq!(first["triggered"], false);
        assert!(first["changes"].as_array().unwrap().is_empty());
        assert!(supervisor.activity(Some(&id)).is_empty());
        let watcher_id = created["watchers"][0]["id"].as_str().unwrap().to_string();
        assert!(
            watchers
                .get(&watcher_id)
                .is_some_and(|state| !state.fingerprint.is_empty())
        );

        // Second check with no change still does not trigger.
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/bots/{id}/watchers/check"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let second = response_json(response).await;
        assert_eq!(second["triggered"], false);
        assert!(supervisor.activity(Some(&id)).is_empty());

        // Modify the watched file: the next check detects the change and triggers.
        std::fs::write(watched.join("a.txt"), "one changed with more bytes").unwrap();
        std::fs::write(watched.join("b.txt"), "new file").unwrap();
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/bots/{id}/watchers/check"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let third = response_json(response).await;
        assert_eq!(third["checked"], 1);
        assert_eq!(third["triggered"], true, "{third}");
        assert!(!third["changes"].as_array().unwrap().is_empty(), "{third}");

        let activity = wait_activity_settled(&supervisor, &id).await;
        assert_eq!(activity.trigger, "watcher");
        assert_eq!(activity.status, "completed");
    }

    #[test]
    fn watcher_normalization_assigns_ids_and_clamps_interval() {
        let watcher = BotWatcher {
            id: String::new(),
            kind: " PATH ".to_string(),
            target: " /tmp ".to_string(),
            interval_secs: 1,
            enabled: true,
        }
        .normalized();
        assert!(!watcher.id.is_empty());
        assert_eq!(watcher.kind, "path");
        assert_eq!(watcher.target, "/tmp");
        assert_eq!(watcher.interval_secs, MIN_INTERVAL_SECS);

        let defaulted = BotWatcher {
            id: "w1".to_string(),
            kind: "path".to_string(),
            target: "/tmp".to_string(),
            interval_secs: 0,
            enabled: true,
        }
        .normalized();
        assert_eq!(defaulted.interval_secs, DEFAULT_INTERVAL_SECS);
        assert_eq!(defaulted.id, "w1");
    }
}
