//! Autonomous Owner Profile memory layer with a strict hard character budget.
//!
//! The profile is a compact, durable summary of who the owner is and how they
//! like to work, rebuilt from completed runs and explicit user memories. Its
//! injected form is strictly bounded by `max_chars` Unicode characters so it can
//! never crowd out the active task in the system prompt.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, SystemTime};

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use zf_core::Message;
use zf_memory::FileStore;
use zf_memory::Scope;
use zf_memory::Store;
use zf_model::{CompletionRequest, ModelClient};
use zf_store::JsonlEventLog;

use crate::AppState;
use crate::model_config::{ModelConfigManager, ProviderKind};
use crate::runtime_config::{MemoryPolicy, RuntimeConfigManager};

/// File name of the persisted profile inside the data directory.
pub const MEMORY_PROFILE_FILE: &str = "memory-profile.json";
/// Default total character budget for the injected memory text.
pub const DEFAULT_MAX_MEMORY_CHARS: usize = 600;
/// Smallest accepted character budget.
pub const MIN_MAX_MEMORY_CHARS: usize = 200;
/// Largest accepted character budget.
pub const MAX_MAX_MEMORY_CHARS: usize = 1500;

/// Cap on how many run ids are remembered as analyzed.
const MAX_ANALYZED_RUN_IDS: usize = 500;
/// Cap on how many explicit memories are folded into one local summary.
const MAX_LOCAL_MEMORIES: usize = 12;
/// How many new runs one analysis pass consumes.
const MAX_SNIPPETS_PER_ANALYZE: usize = 20;
/// Cap on explicit memories folded into one analysis pass.
const MAX_EXPLICIT_MEMORIES: usize = 20;
/// Initial delay before the background loop's first pass.
const BACKGROUND_INITIAL_DELAY: Duration = Duration::from_secs(45);
/// Tick period of the background loop after the initial delay.
const BACKGROUND_TICK: Duration = Duration::from_secs(300);
/// Cap on a single user snippet taken from `run_started.prompt`.
const SNIPPET_PROMPT_CHARS: usize = 160;
/// Cap on a single outcome snippet taken from `run_completed.content`.
const SNIPPET_OUTCOME_CHARS: usize = 120;

fn default_auto_analyze() -> bool {
    true
}

/// Persisted profile document (`<data-dir>/memory-profile.json`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MemoryProfile {
    #[serde(default)]
    pub summary: String,
    #[serde(default = "default_max_chars")]
    pub max_chars: usize,
    #[serde(default = "default_auto_analyze")]
    pub auto_analyze: bool,
    #[serde(default)]
    pub analyzed_run_ids: Vec<String>,
    #[serde(default)]
    pub analyzed_count: usize,
    #[serde(default)]
    pub updated_at: Option<DateTime<Utc>>,
}

fn default_max_chars() -> usize {
    DEFAULT_MAX_MEMORY_CHARS
}

impl Default for MemoryProfile {
    fn default() -> Self {
        Self {
            summary: String::new(),
            max_chars: default_max_chars(),
            auto_analyze: default_auto_analyze(),
            analyzed_run_ids: Vec::new(),
            analyzed_count: 0,
            updated_at: None,
        }
    }
}

/// HTTP view of the profile, including transient analyze state.
#[derive(Clone, Debug, Serialize)]
pub struct MemoryProfileView {
    pub summary: String,
    pub char_count: usize,
    pub max_chars: usize,
    pub auto_analyze: bool,
    pub analyzed_count: usize,
    pub updated_at: Option<DateTime<Utc>>,
    pub analyzing: bool,
    pub last_error: Option<String>,
}

/// Partial update for `POST /memories/profile`.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct MemoryProfilePatch {
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub max_chars: Option<usize>,
    #[serde(default)]
    pub auto_analyze: Option<bool>,
}

/// Trims `text` and returns at most `max_chars` Unicode characters.
///
/// When truncation is needed it prefers to cut at the last newline or sentence
/// punctuation inside the budget, falling back to a hard character cut.
pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if max_chars == 0 {
        return String::new();
    }
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let prefix: String = trimmed.chars().take(max_chars).collect();
    if let Some(boundary) = prefix.rfind(['\n', '。', '.', '!', '?', ';', '；', '，', ',']) {
        let cut = &prefix[..boundary + prefix[boundary..].chars().next().map_or(1, char::len_utf8)];
        let candidate = cut.trim_end();
        if !candidate.is_empty() {
            return candidate.to_string();
        }
    }
    prefix.trim_end().to_string()
}

/// Owns the profile document, its persistence path, and the sources it is
/// analyzed from.
pub struct MemoryProfileManager {
    profile: RwLock<MemoryProfile>,
    path: PathBuf,
    event_log: Arc<JsonlEventLog>,
    memories: Arc<FileStore>,
    model_config: Option<ModelConfigManager>,
    runtime_config: Option<RuntimeConfigManager>,
    analyzing: AtomicBool,
    last_error: Mutex<Option<String>>,
}

impl MemoryProfileManager {
    /// Opens (or creates the default) profile for `data_dir`.
    pub fn open(
        data_dir: &Path,
        event_log: Arc<JsonlEventLog>,
        memories: Arc<FileStore>,
        model_config: Option<ModelConfigManager>,
        runtime_config: Option<RuntimeConfigManager>,
    ) -> Self {
        let path = data_dir.join(MEMORY_PROFILE_FILE);
        let loaded = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<MemoryProfile>(&bytes).ok())
            .map(|mut profile| {
                profile.max_chars = profile
                    .max_chars
                    .clamp(MIN_MAX_MEMORY_CHARS, MAX_MAX_MEMORY_CHARS);
                profile
            })
            .unwrap_or_default();
        Self {
            profile: RwLock::new(loaded),
            path,
            event_log,
            memories,
            model_config,
            runtime_config,
            analyzing: AtomicBool::new(false),
            last_error: Mutex::new(None),
        }
    }

    /// Snapshot of the persisted profile.
    pub fn snapshot(&self) -> MemoryProfile {
        self.profile
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// HTTP view of the profile plus live analyze state.
    pub fn view(&self) -> MemoryProfileView {
        let profile = self.snapshot();
        MemoryProfileView {
            char_count: profile.summary.chars().count(),
            summary: profile.summary,
            max_chars: profile.max_chars,
            auto_analyze: profile.auto_analyze,
            analyzed_count: profile.analyzed_count,
            updated_at: profile.updated_at,
            analyzing: self.analyzing.load(Ordering::SeqCst),
            last_error: self
                .last_error
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        }
    }

    /// Applies a partial update, clamping and truncating, then persists.
    pub fn update(&self, patch: MemoryProfilePatch) -> Result<MemoryProfileView, String> {
        let mut next = self.snapshot();
        if let Some(max_chars) = patch.max_chars {
            next.max_chars = max_chars.clamp(MIN_MAX_MEMORY_CHARS, MAX_MAX_MEMORY_CHARS);
        }
        if let Some(summary) = patch.summary {
            next.summary = truncate_chars(&summary, next.max_chars);
        } else if next.summary.chars().count() > next.max_chars {
            next.summary = truncate_chars(&next.summary, next.max_chars);
        }
        if let Some(auto) = patch.auto_analyze {
            next.auto_analyze = auto;
        }
        next.updated_at = Some(Utc::now());
        self.persist(&next)?;
        self.set(next);
        Ok(self.view())
    }

    /// Clears the summary and analysis bookkeeping, then persists.
    pub fn clear(&self) -> Result<MemoryProfileView, String> {
        let mut next = self.snapshot();
        next.summary.clear();
        next.analyzed_run_ids.clear();
        next.analyzed_count = 0;
        next.updated_at = Some(Utc::now());
        self.persist(&next)?;
        self.set(next);
        Ok(self.view())
    }

    fn set(&self, next: MemoryProfile) {
        *self.profile.write().unwrap_or_else(PoisonError::into_inner) = next;
    }

    fn persist(&self, profile: &MemoryProfile) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(profile)
            .map_err(|error| format!("serialize memory profile: {error}"))?;
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| format!("create data dir: {error}"))?;
        }
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, &bytes)
            .map_err(|error| format!("write {}: {error}", tmp.display()))?;
        std::fs::rename(&tmp, &self.path)
            .map_err(|error| format!("replace {}: {error}", self.path.display()))?;
        Ok(())
    }

    /// Collects completed runs that are not yet analyzed, newest-mtime first.
    ///
    /// Returns `(run_id, "User: <160 chars>\nOutcome: <120 chars>")` pairs.
    pub fn collect_new_snippets(&self, force_all: bool, max_runs: usize) -> Vec<(String, String)> {
        let profile = self.snapshot();
        let root = self.event_log.sessions_root();
        let Ok(entries) = std::fs::read_dir(root) else {
            return Vec::new();
        };
        let mut candidates: Vec<(SystemTime, String, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let Some(run_id) = dir.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if !force_all && profile.analyzed_run_ids.iter().any(|seen| seen == run_id) {
                continue;
            }
            let events_path = dir.join("events.jsonl");
            let Ok(metadata) = std::fs::metadata(&events_path) else {
                continue;
            };
            let modified = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            candidates.push((modified, run_id.to_string(), events_path));
        }
        candidates.sort_by_key(|candidate| std::cmp::Reverse(candidate.0));
        let mut snippets = Vec::new();
        for (_, run_id, events_path) in candidates {
            if snippets.len() >= max_runs {
                break;
            }
            let Ok(text) = std::fs::read_to_string(&events_path) else {
                continue;
            };
            let mut prompt = String::new();
            let mut outcome: Option<String> = None;
            for line in text.lines() {
                if line.trim().is_empty() {
                    continue;
                }
                let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
                    continue;
                };
                let event = &value["event"];
                match event["type"].as_str() {
                    Some("run_started") => {
                        if prompt.is_empty()
                            && let Some(p) = event["prompt"].as_str()
                        {
                            prompt = p.to_string();
                        }
                    }
                    Some("run_completed") => {
                        if let Some(content) = event["content"].as_str() {
                            outcome = Some(content.to_string());
                        }
                    }
                    _ => {}
                }
            }
            let prompt = prompt.trim();
            let Some(outcome) = outcome else {
                continue;
            };
            if prompt.is_empty() || prompt.starts_with("Predecessor results:") {
                continue;
            }
            let user = truncate_chars(&zf_memory::single_line(prompt), SNIPPET_PROMPT_CHARS);
            let result = truncate_chars(&zf_memory::single_line(&outcome), SNIPPET_OUTCOME_CHARS);
            snippets.push((run_id, format!("User: {user}\nOutcome: {result}")));
        }
        snippets
    }

    /// Runs one analysis pass: merges focused inputs into a profile under
    /// `max_chars`, then updates bookkeeping and persists.
    pub async fn analyze_now(&self, force_all: bool) -> Result<MemoryProfileView, String> {
        if self
            .analyzing
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Ok(self.view());
        }
        let _reset = ResetAnalyzing(&self.analyzing);
        let outcome = self.analyze_inner(force_all).await;
        *self
            .last_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner) =
            outcome.as_ref().err().map(|error| error.to_string());
        outcome
    }

    async fn analyze_inner(&self, force_all: bool) -> Result<MemoryProfileView, String> {
        let mut profile = self.snapshot();
        let snippets = self.collect_new_snippets(force_all, MAX_SNIPPETS_PER_ANALYZE);
        if snippets.is_empty() && !force_all && !profile.summary.is_empty() {
            return Ok(self.view());
        }
        let max_chars = profile.max_chars;
        // Dreaming consolidation pass: best-effort dedupe/prune of cross-session
        // memories so the profile refresh below reads the cleaned set.
        let _ = zf_memory::dream_consolidate_store(
            self.memories.as_ref(),
            Scope::User,
            "",
            &zf_memory::DreamConfig {
                max_total_chars: max_chars,
                ..Default::default()
            },
        )
        .await;

        let explicit: Vec<String> = self
            .memories
            .list(Scope::User, "")
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|entry| zf_memory::single_line(&entry.text))
            .filter(|text| !text.trim().is_empty())
            .rev()
            .take(MAX_EXPLICIT_MEMORIES)
            .collect();

        let raw = match self.remote_model() {
            Some(client) => {
                match self
                    .remote_summary(&client, &profile, &explicit, &snippets)
                    .await
                {
                    Ok(text) => text,
                    Err(_) => self.local_summary(&explicit, &snippets),
                }
            }
            None => self.local_summary(&explicit, &snippets),
        };

        profile.summary = truncate_chars(&raw, profile.max_chars);
        for (run_id, _) in &snippets {
            if !profile.analyzed_run_ids.iter().any(|seen| seen == run_id) {
                profile.analyzed_run_ids.push(run_id.clone());
            }
        }
        let overflow = profile
            .analyzed_run_ids
            .len()
            .saturating_sub(MAX_ANALYZED_RUN_IDS);
        if overflow > 0 {
            profile.analyzed_run_ids.drain(0..overflow);
        }
        profile.analyzed_count += 1;
        profile.updated_at = Some(Utc::now());
        self.persist(&profile)?;
        self.set(profile);
        Ok(self.view())
    }

    /// Returns the live model client when a real (non-Fake) provider is set.
    fn remote_model(&self) -> Option<Arc<dyn ModelClient>> {
        let manager = self.model_config.as_ref()?;
        if manager.snapshot().provider == ProviderKind::Fake {
            return None;
        }
        Some(manager.client() as Arc<dyn ModelClient>)
    }

    async fn remote_summary(
        &self,
        client: &Arc<dyn ModelClient>,
        profile: &MemoryProfile,
        explicit: &[String],
        snippets: &[(String, String)],
    ) -> Result<String, String> {
        let mut user = String::new();
        if !profile.summary.trim().is_empty() {
            user.push_str("Existing profile:\n");
            user.push_str(profile.summary.trim());
            user.push_str("\n\n");
        }
        if !explicit.is_empty() {
            user.push_str("Saved facts:\n");
            for fact in explicit {
                user.push_str(&format!("- {fact}\n"));
            }
            user.push('\n');
        }
        if !snippets.is_empty() {
            user.push_str("New conversation snippets:\n");
            for (_, snippet) in snippets {
                user.push_str(snippet);
                user.push_str("\n\n");
            }
        }
        let system = format!(
            "You maintain an ultra-concise Owner Profile of the user. Merge the existing profile, \
             saved facts, and new conversation snippets into plain bullet points starting with \"- \". \
             Capture identity/language/style, active projects/stack, hardware/tools, and hard constraints; \
             drop one-off chatter. Reply with bullets only, strictly under {} characters.",
            profile.max_chars
        );
        let request = CompletionRequest::new(vec![Message::system(system), Message::user(user)])
            .with_max_tokens(500);
        let response = client
            .complete(request)
            .await
            .map_err(|error| error.to_string())?;
        Ok(response.content)
    }

    fn local_summary(&self, explicit: &[String], snippets: &[(String, String)]) -> String {
        let mut bullets: Vec<String> = Vec::new();
        for fact in explicit.iter().rev().take(MAX_LOCAL_MEMORIES) {
            bullets.push(format!("- {}", truncate_chars(fact, 140)));
        }
        for (_, snippet) in snippets {
            let mut parts = snippet.lines();
            let user = parts
                .next()
                .unwrap_or_default()
                .trim_start_matches("User: ");
            let outcome = parts
                .next()
                .unwrap_or_default()
                .trim_start_matches("Outcome: ");
            let line = truncate_chars(&format!("{user} → {outcome}"), 80);
            if !line.is_empty() {
                bullets.push(format!("- {line}"));
            }
        }
        bullets.join("\n")
    }

    /// Spawns the periodic auto-analysis loop.
    pub fn spawn_background_loop(self: Arc<Self>) {
        tokio::spawn(async move {
            tokio::time::sleep(BACKGROUND_INITIAL_DELAY).await;
            let mut ticker = tokio::time::interval(BACKGROUND_TICK);
            loop {
                ticker.tick().await;
                let profile = self.snapshot();
                let policy = self
                    .runtime_config
                    .as_ref()
                    .map(|manager| manager.snapshot().memory_policy)
                    .unwrap_or_default();
                if profile.auto_analyze
                    && policy != MemoryPolicy::Off
                    && self
                        .collect_new_snippets(false, MAX_SNIPPETS_PER_ANALYZE)
                        .len()
                        >= 2
                {
                    let _ = self.analyze_now(false).await;
                }
            }
        });
    }
}

struct ResetAnalyzing<'a>(&'a AtomicBool);

impl Drop for ResetAnalyzing<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// `GET /memories/profile`.
pub async fn get_profile(State(state): State<AppState>) -> Response {
    let Some(manager) = state.memory_profile.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "memory profile is not managed" })),
        )
            .into_response();
    };
    Json(manager.view()).into_response()
}

/// `POST /memories/profile`.
pub async fn update_profile(
    State(state): State<AppState>,
    Json(body): Json<MemoryProfilePatch>,
) -> Response {
    let Some(manager) = state.memory_profile.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "memory profile is not managed" })),
        )
            .into_response();
    };
    match manager.update(body) {
        Ok(view) => Json(view).into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": error })),
        )
            .into_response(),
    }
}

#[derive(Deserialize, Default)]
pub struct AnalyzeRequest {
    #[serde(default)]
    pub force_all: bool,
}

/// `POST /memories/profile/analyze`.
pub async fn analyze_profile(
    State(state): State<AppState>,
    body: Option<Json<AnalyzeRequest>>,
) -> Response {
    let Some(manager) = state.memory_profile.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "memory profile is not managed" })),
        )
            .into_response();
    };
    let force_all = body.map(|Json(request)| request.force_all).unwrap_or(false);
    match manager.analyze_now(force_all).await {
        Ok(view) => Json(view).into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": error })),
        )
            .into_response(),
    }
}

/// `DELETE /memories/profile`.
pub async fn delete_profile(State(state): State<AppState>) -> Response {
    let Some(manager) = state.memory_profile.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "memory profile is not managed" })),
        )
            .into_response();
    };
    match manager.clear() {
        Ok(view) => Json(view).into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": error })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manager(dir: &Path) -> MemoryProfileManager {
        MemoryProfileManager::open(
            dir,
            Arc::new(JsonlEventLog::new(dir.join("sessions"))),
            Arc::new(FileStore::new(dir.join("memories"))),
            None,
            None,
        )
    }

    #[test]
    fn truncate_chars_enforces_char_boundaries_for_cjk_and_ascii() {
        assert_eq!(truncate_chars("  hello  ", 10), "hello");
        assert_eq!(truncate_chars("hello world", 5), "hello");
        // CJK: each ideograph is one char but three bytes.
        let cjk = "一二三四五六七八九十";
        let cut = truncate_chars(cjk, 4);
        assert!(cut.chars().count() <= 4);
        assert_eq!(cut, "一二三四");
        // Prefers a newline boundary when present inside the budget.
        let lines = "first line\nsecond line";
        let cut = truncate_chars(lines, 15);
        assert_eq!(cut, "first line");
        assert_eq!(truncate_chars("anything", 0), "");
    }

    #[test]
    fn update_clamps_budget_truncates_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let opening = manager(dir.path());
        let view = opening
            .update(MemoryProfilePatch {
                summary: Some("x".repeat(2000)),
                max_chars: Some(10),
                auto_analyze: Some(false),
            })
            .unwrap();
        assert_eq!(view.max_chars, MIN_MAX_MEMORY_CHARS);
        assert_eq!(view.char_count, MIN_MAX_MEMORY_CHARS);
        assert!(!view.auto_analyze);

        let too_big = opening
            .update(MemoryProfilePatch {
                max_chars: Some(99_999),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(too_big.max_chars, MAX_MAX_MEMORY_CHARS);

        // Reopening reads the persisted document back.
        let reopened = manager(dir.path());
        let snapshot = reopened.snapshot();
        assert_eq!(snapshot.max_chars, MAX_MAX_MEMORY_CHARS);
        assert_eq!(snapshot.summary.chars().count(), MIN_MAX_MEMORY_CHARS);
        assert!(!snapshot.auto_analyze);
    }

    #[test]
    fn collect_new_snippets_is_incremental_and_skips_predecessor_runs() {
        let dir = tempfile::tempdir().unwrap();
        let sessions = dir.path().join("sessions");
        let write_run = |run_id: &str, prompt: &str, content: &str| {
            let run_dir = sessions.join(run_id);
            std::fs::create_dir_all(&run_dir).unwrap();
            let started = serde_json::json!({
                "seq": 0,
                "event": { "type": "run_started", "prompt": prompt }
            });
            let completed = serde_json::json!({
                "seq": 1,
                "event": { "type": "run_completed", "content": content }
            });
            std::fs::write(
                run_dir.join("events.jsonl"),
                format!("{started}\n{completed}\n"),
            )
            .unwrap();
        };
        write_run("run-a", "build the memory profile", "implemented it");
        write_run("run-b", "Predecessor results: earlier", "should be skipped");
        write_run("run-c", "   ", "empty prompt skipped");
        let manager = manager(dir.path());

        let snippets = manager.collect_new_snippets(false, 20);
        assert_eq!(snippets.len(), 1);
        assert_eq!(snippets[0].0, "run-a");
        assert!(snippets[0].1.contains("User: build the memory profile"));
        assert!(snippets[0].1.contains("Outcome: implemented it"));

        // Mark it analyzed: only the filtered runs remain unrepresented.
        manager
            .update(MemoryProfilePatch {
                ..Default::default()
            })
            .unwrap();
        let mut profile = manager.snapshot();
        profile.analyzed_run_ids.push("run-a".to_string());
        manager.set(profile);
        assert!(manager.collect_new_snippets(false, 20).is_empty());
        // force_all ignores the analyzed ledger but still drops the filtered runs.
        let forced = manager.collect_new_snippets(true, 20);
        assert_eq!(forced.len(), 1);
        assert_eq!(forced[0].0, "run-a");
    }

    #[tokio::test]
    async fn analyze_now_local_fallback_stays_within_budget() {
        let dir = tempfile::tempdir().unwrap();
        let sessions = dir.path().join("sessions");
        for index in 0..5 {
            let run_id = format!("run-{index}");
            let run_dir = sessions.join(&run_id);
            std::fs::create_dir_all(&run_dir).unwrap();
            let started = serde_json::json!({
                "seq": 0,
                "event": { "type": "run_started", "prompt": format!("帮我实现功能 {index} 的详细说明") }
            });
            let completed = serde_json::json!({
                "seq": 1,
                "event": { "type": "run_completed", "content": format!("完成了第 {index} 项任务") }
            });
            std::fs::write(
                run_dir.join("events.jsonl"),
                format!("{started}\n{completed}\n"),
            )
            .unwrap();
        }
        let memories = Arc::new(FileStore::new(dir.path().join("memories")));
        memories
            .save_deduped(zf_memory::Entry::new(
                Scope::User,
                "Prefers concise Chinese replies",
            ))
            .await
            .unwrap();
        let manager = MemoryProfileManager::open(
            dir.path(),
            Arc::new(JsonlEventLog::new(sessions)),
            memories,
            None,
            None,
        );
        let view = manager
            .update(MemoryProfilePatch {
                max_chars: Some(DEFAULT_MAX_MEMORY_CHARS),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(view.max_chars, DEFAULT_MAX_MEMORY_CHARS);

        let analyzed = manager.analyze_now(false).await.unwrap();
        assert!(analyzed.char_count <= DEFAULT_MAX_MEMORY_CHARS);
        assert_eq!(analyzed.char_count, analyzed.summary.chars().count());
        assert_eq!(analyzed.analyzed_count, 1);
        assert!(analyzed.summary.contains("Prefers concise Chinese replies"));
        assert!(analyzed.updated_at.is_some());

        let profile = manager.snapshot();
        assert_eq!(profile.analyzed_run_ids.len(), 5);
    }
}
