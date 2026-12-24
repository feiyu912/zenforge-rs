//! Persisted session listing and history endpoints.
//!
//! `GET /runs` merges the durable checkpoint store with this process's
//! in-memory run table so a browser refresh (or a server restart) still sees
//! its conversations. `GET /runs/{run_id}/history` rebuilds the full
//! multi-turn user/assistant transcript from the latest checkpoint so the
//! WebUI can restore a conversation and keep appending to it.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use axum::Json;
use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use zf_compaction::{Estimator, HeuristicEstimator, SUMMARY_PREFIX};
use zf_core::{Event, EventRecord, Message, Role, RunId};
use zf_model::{CompletionRequest, ModelClient};
use zf_store::{Checkpoint, CheckpointState};

use crate::skills_api::scan_skill_root;
use crate::{AppState, ProviderKind, RunStatus};

/// File name of the `run_id -> workspace_root` bindings inside the data dir.
pub const SESSION_META_FILE: &str = "session-meta.json";
/// File name of the child-run linkage records beside `session-meta.json`:
/// a flat `{ child_run_id: ChildMeta }` map kept in its own document so the
/// workspace-binding file stays its original `BTreeMap<String, String>`.
pub const SESSION_CHILDREN_FILE: &str = "session-children.json";

/// Linkage record of a child run spawned by a parent conversation: which
/// parent owns it, which subagent role it plays, and whether it came from the
/// `task` tool (`"subagent"`) or a `team_run` DAG (`"team"`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildMeta {
    pub parent_run_id: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub kind: String,
}

/// What one [`SessionMetaStore::remove_run`] call removed: whether any record
/// mentioned the run itself, plus the child run ids unlinked from it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemovedRun {
    pub had_record: bool,
    pub children: Vec<String>,
}

/// Durable bindings from each conversation to the workspace it was created
/// in, so `GET /runs` can group sessions by workspace across restarts, plus
/// the child-run linkage records that keep subagents attached to their parent.
///
/// The workspace map is a flat `{ run_id: workspace_root }` document persisted
/// to `<data-dir>/session-meta.json`; values are never replaced once recorded,
/// so a session started before a workspace switch keeps its original root. The
/// child map lives in `<data-dir>/session-children.json` so existing
/// `session-meta.json` files stay readable unchanged.
#[derive(Clone, Debug)]
pub struct SessionMetaStore {
    bindings: Arc<RwLock<BTreeMap<String, String>>>,
    children: Arc<RwLock<BTreeMap<String, ChildMeta>>>,
    path: PathBuf,
    children_path: PathBuf,
}

impl SessionMetaStore {
    /// Opens the store under `data_dir`; a missing file starts empty.
    pub fn open(data_dir: impl Into<PathBuf>) -> std::io::Result<Self> {
        let dir: PathBuf = data_dir.into();
        let path = dir.join(SESSION_META_FILE);
        let bindings = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| {
                std::io::Error::new(
                    ErrorKind::InvalidData,
                    format!("parse {}: {error}", path.display()),
                )
            })?,
            Err(error) if error.kind() == ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => return Err(error),
        };
        let children_path = dir.join(SESSION_CHILDREN_FILE);
        let children = match std::fs::read(&children_path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| {
                std::io::Error::new(
                    ErrorKind::InvalidData,
                    format!("parse {}: {error}", children_path.display()),
                )
            })?,
            Err(error) if error.kind() == ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => return Err(error),
        };
        Ok(Self {
            bindings: Arc::new(RwLock::new(bindings)),
            children: Arc::new(RwLock::new(children)),
            path,
            children_path,
        })
    }

    /// A store that keeps bindings in memory only, for unconfigured servers.
    pub fn in_memory() -> Self {
        Self {
            bindings: Arc::new(RwLock::new(BTreeMap::new())),
            children: Arc::new(RwLock::new(BTreeMap::new())),
            path: PathBuf::new(),
            children_path: PathBuf::new(),
        }
    }

    /// Records `workspace_root` for `run_id` once; later calls are no-ops.
    pub fn bind(&self, run_id: &str, workspace_root: &str) {
        let snapshot = {
            let mut bindings = self
                .bindings
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            if bindings.contains_key(run_id) {
                return;
            }
            bindings.insert(run_id.to_string(), workspace_root.to_string());
            if self.path.as_os_str().is_empty() {
                return;
            }
            bindings.clone()
        };
        // A failed write only loses the grouping hint across restarts; the
        // in-memory binding above still serves this process.
        let _ = persist(&self.path, &snapshot);
    }

    /// The recorded workspace root of `run_id`, if any.
    pub fn workspace_of(&self, run_id: &str) -> Option<String> {
        self.bindings
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(run_id)
            .cloned()
    }

    /// Every run id that has a recorded workspace binding.
    pub fn run_ids(&self) -> Vec<String> {
        self.bindings
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .keys()
            .cloned()
            .collect()
    }

    /// Records the parent/role/kind linkage of child run `child_run_id`.
    ///
    /// An existing record is kept (so a resumed child does not lose its
    /// original parent when a later turn runs outside the parent's task) and
    /// the file is only rewritten when something changed.
    pub fn bind_child(&self, child_run_id: &str, meta: ChildMeta) {
        let snapshot = {
            let mut children = self
                .children
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            if children.contains_key(child_run_id) {
                return;
            }
            children.insert(child_run_id.to_string(), meta);
            if self.children_path.as_os_str().is_empty() {
                return;
            }
            children.clone()
        };
        let _ = persist(&self.children_path, &snapshot);
    }

    /// The linkage record of `child_run_id`, if it is a child run.
    pub fn child_of(&self, child_run_id: &str) -> Option<ChildMeta> {
        self.children
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(child_run_id)
            .cloned()
    }

    /// Every `(child_run_id, meta)` whose parent is `parent_run_id`, in
    /// ascending run-id order.
    pub fn children_of(&self, parent_run_id: &str) -> Vec<(String, ChildMeta)> {
        self.children
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|(_, meta)| meta.parent_run_id == parent_run_id)
            .map(|(id, meta)| (id.clone(), meta.clone()))
            .collect()
    }

    /// Removes `run_id` from the workspace bindings and child linkage records,
    /// together with every child linked to it, persists both documents, and
    /// returns the removed child run ids in ascending order.
    ///
    /// Both in-memory maps are updated before persisting, so a failed write
    /// only loses the pruning across restarts; the in-memory state stays
    /// authoritative for this process.
    pub fn remove_run(&self, run_id: &str) -> RemovedRun {
        let (removed_children, had_parent_record, children_snapshot) = {
            let mut children = self
                .children
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            let had_parent_record = children.remove(run_id).is_some();
            let mut orphaned: Vec<String> = children
                .iter()
                .filter(|(_, meta)| meta.parent_run_id == run_id)
                .map(|(id, _)| id.clone())
                .collect();
            orphaned.sort();
            children.retain(|id, _| !orphaned.contains(id));
            let snapshot = (!self.children_path.as_os_str().is_empty()).then(|| children.clone());
            (orphaned, had_parent_record, snapshot)
        };
        let (had_parent_record, bindings_snapshot) = {
            let mut bindings = self
                .bindings
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            let mut had_parent_record = had_parent_record;
            had_parent_record |= bindings.remove(run_id).is_some();
            for child in &removed_children {
                had_parent_record |= bindings.remove(child).is_some();
            }
            let snapshot = (!self.path.as_os_str().is_empty()).then(|| bindings.clone());
            (had_parent_record, snapshot)
        };
        if let Some(children) = children_snapshot {
            let _ = persist(&self.children_path, &children);
        }
        if let Some(bindings) = bindings_snapshot {
            let _ = persist(&self.path, &bindings);
        }
        RemovedRun {
            had_record: had_parent_record,
            children: removed_children,
        }
    }
}

/// Writes `value` to `path` atomically (temp file + rename).
fn persist<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension("json.tmp");
    std::fs::write(&temp, bytes)?;
    std::fs::rename(&temp, path)
}

/// Whether `title` looks like a subagent prompt written before child-run
/// linkage existed: the built-in `helper` spec opens with "You are a
/// general-purpose", every other built-in role with "You are the `<role>`".
fn is_legacy_subagent_title(title: &str) -> bool {
    title.starts_with("You are the `") || title.starts_with("You are a general-purpose")
}

/// Whether `run_id` must stay out of the main sidebar because it is a child
/// subagent run: either it has a persisted parent linkage, or its title
/// carries the legacy child-prompt marker.
fn is_child_run(state: &AppState, run_id: &str, title: &str) -> bool {
    state.session_meta.child_of(run_id).is_some() || is_legacy_subagent_title(title)
}

/// Short directory name shown in the sidebar (`/a/zenforge-rs` ->
/// `zenforge-rs`); a root without a final component is returned unchanged.
pub fn workspace_name(workspace_root: &str) -> String {
    Path::new(workspace_root)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .map_or_else(|| workspace_root.to_string(), str::to_string)
}

/// The workspace a persisted run belongs to: its recorded binding, else the
/// server's current `workspace_root`, else `None` when unconfigured.
fn workspace_of(state: &AppState, run_id: &str) -> Option<String> {
    state.session_meta.workspace_of(run_id).or_else(|| {
        state
            .runtime_config
            .as_ref()
            .map(|manager| manager.snapshot().workspace_root)
    })
}

/// One row of `GET /runs`: a persisted or in-memory conversation summary.
#[derive(Clone, Debug, Serialize)]
pub struct RunSummary {
    pub run_id: String,
    pub title: String,
    pub status: String,
    pub seq: u64,
    pub turn_count: usize,
    pub workspace: Option<String>,
    pub workspace_name: Option<String>,
    /// Last activity time, serialized as RFC3339 so clients can show relative
    /// times (`15m`, `2h`): the run's event-log/checkpoint file mtime when
    /// available, else the time the in-memory run was observed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<DateTime<Utc>>,
}

/// One message of the restored transcript.
#[derive(Clone, Debug, Serialize)]
pub struct HistoryMessage {
    pub role: String,
    pub content: String,
}

/// One tool call and its matched result inside a turn's assistant reply.
#[derive(Clone, Debug, Serialize)]
pub struct HistoryToolStep {
    pub id: String,
    pub name: String,
    pub args: serde_json::Value,
    pub output: Option<String>,
    pub is_error: bool,
    /// Text the assistant emitted alongside this tool call (e.g. "Your lucky
    /// number is 42." before calling `memory_save`), shown as a note on the
    /// step rather than as a separate reply bubble.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preamble: Option<String>,
}

/// Lightweight metadata for one image attached to a user turn. Deliberately
/// omits `data_base64` so history stays small; clients fetch the bytes from
/// `url` (or an inline `data:` URL only when the payload is short and has no
/// artifact id).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct HistoryImage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub media_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
}

/// Largest inline base64 payload kept as a `data:` URL when an image has no
/// artifact id; larger payloads are omitted from history metadata.
const MAX_INLINE_HISTORY_IMAGE_BYTES: usize = 32 * 1024;

fn history_images_of(message: &Message) -> Vec<HistoryImage> {
    message
        .images
        .iter()
        .map(|image| {
            let (artifact_id, url) = match &image.artifact_id {
                Some(id) => (Some(id.clone()), Some(format!("/artifacts/{id}"))),
                None => {
                    let inline = !image.data_base64.is_empty()
                        && image.data_base64.len() <= MAX_INLINE_HISTORY_IMAGE_BYTES;
                    let url = inline
                        .then(|| format!("data:{};base64,{}", image.media_type, image.data_base64));
                    (None, url)
                }
            };
            HistoryImage {
                artifact_id,
                url,
                media_type: image.media_type.clone(),
                filename: image.filename.clone(),
            }
        })
        .collect()
}

/// One user prompt paired with its unified assistant response: the hidden
/// reasoning streamed during the turn, the tool steps it performed, and the
/// single final answer.
#[derive(Clone, Debug, Serialize)]
pub struct HistoryTurn {
    pub user: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<HistoryToolStep>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<HistoryImage>,
    pub answer: String,
}

/// Session-wide token usage aggregated from the persisted event log.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct HistoryUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
}

/// Last-activity time of one run: the newest mtime of its event log file,
/// else the given fallback time when no on-disk trace exists.
fn updated_at_of(
    state: &AppState,
    run_id: &str,
    fallback: Option<DateTime<Utc>>,
) -> Option<DateTime<Utc>> {
    let path = state.event_log.events_path(&RunId(run_id.to_string()));
    let mtime = std::fs::metadata(&path)
        .ok()
        .and_then(|meta| meta.modified().ok())
        .map(DateTime::<Utc>::from);
    mtime.or(fallback)
}

/// Title shown when the first user message is blank or missing.
const UNTITLED: &str = "Untitled conversation";
/// Longest title kept from the first user prompt.
const TITLE_LIMIT: usize = 60;

/// Derives a conversation title from the first user message of `checkpoint`.
fn title_of(checkpoint: &Checkpoint) -> String {
    let text = checkpoint
        .messages
        .iter()
        .find(|message| message.role == Role::User)
        .map(|message| message.content.trim())
        .filter(|content| !content.is_empty());
    let Some(text) = text else {
        return UNTITLED.to_string();
    };
    let first_line = text.lines().next().unwrap_or(text).trim();
    let mut title: String = first_line.chars().take(TITLE_LIMIT).collect();
    if first_line.chars().count() > TITLE_LIMIT {
        title.push('…');
    }
    title
}

/// Shortest title kept for a child subagent row: the task prompt itself is
/// usually longer than a sidebar title.
const SUBAGENT_TITLE_LIMIT: usize = 200;

/// Title of a child subagent run. Built-in child prompts start with the
/// spec's instructions ("You are the `coder`..."), which makes a poor label,
/// so the last line carrying a `Task:` marker wins; everything else falls
/// back to a wider slice of the first user message.
fn subagent_title_of(checkpoint: &Checkpoint) -> String {
    let text = checkpoint
        .messages
        .iter()
        .find(|message| message.role == Role::User)
        .map(|message| message.content.trim())
        .filter(|content| !content.is_empty());
    let Some(text) = text else {
        return UNTITLED.to_string();
    };
    let task = text
        .lines()
        .rev()
        .find_map(|line| line.trim().strip_prefix("Task:").map(str::trim))
        .filter(|task| !task.is_empty())
        .or_else(|| {
            let first_line = text.lines().next().unwrap_or(text).trim();
            (!is_legacy_subagent_title(first_line)).then_some(text)
        });
    let Some(label) = task else {
        return UNTITLED.to_string();
    };
    let single_line = label.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut title: String = single_line.chars().take(SUBAGENT_TITLE_LIMIT).collect();
    if single_line.chars().count() > SUBAGENT_TITLE_LIMIT {
        title.push('…');
    }
    title
}

/// Counts the user prompts in a checkpoint's transcript.
fn turn_count_of(checkpoint: &Checkpoint) -> usize {
    checkpoint
        .messages
        .iter()
        .filter(|message| message.role == Role::User)
        .count()
}

/// Maps a checkpoint state onto the wire status label.
///
/// A non-terminal checkpoint (`running`) can be a zombie left behind by a
/// previous server process that exited mid-run. Only a run this process still
/// tracks as live keeps its in-memory label; otherwise the checkpoint is
/// reported as `"interrupted"` so clients do not show a dead run as running.
fn status_of(state: &AppState, checkpoint: &Checkpoint) -> &'static str {
    match checkpoint.state {
        CheckpointState::Created | CheckpointState::ModelTurn | CheckpointState::ToolTurn => state
            .run_status(&checkpoint.run_id.0)
            .map(|live| live.label())
            .unwrap_or("interrupted"),
        CheckpointState::Completed => "completed",
        CheckpointState::Failed => "failed",
    }
}

/// The user/assistant transcript of a checkpoint, tool plumbing dropped.
///
/// Intermediate assistant messages that requested tool calls are skipped so
/// legacy consumers never see the same prompt as two assistant replies: only
/// the final answer (an assistant message with no tool calls) is kept.
fn transcript_of(checkpoint: &Checkpoint) -> Vec<HistoryMessage> {
    checkpoint
        .messages
        .iter()
        .filter(|message| matches!(message.role, Role::User | Role::Assistant))
        .filter(|message| !(message.role == Role::Assistant && !message.tool_calls.is_empty()))
        .filter(|message| !(message.role == Role::Assistant && message.content.trim().is_empty()))
        .map(|message| HistoryMessage {
            role: match message.role {
                Role::User => "user".to_string(),
                _ => "assistant".to_string(),
            },
            content: message.content.clone(),
        })
        .collect()
}

/// Groups the checkpoint messages of one turn (starting with `user`) into
/// tool steps and the single final answer.
///
/// Each assistant message carrying `tool_calls` contributes one step per
/// call; its non-empty text becomes the `preamble` of the first step so the
/// intermediate narration stays visible without looking like a separate
/// answer. `Role::Tool` messages are matched to calls by `tool_call_id`.
/// The last assistant message without tool calls is the turn's `answer`.
fn turn_of(user: &Message, rest: &[Message]) -> HistoryTurn {
    let mut steps: Vec<HistoryToolStep> = Vec::new();
    let mut answer = String::new();

    for message in rest {
        match message.role {
            Role::Assistant => {
                if message.tool_calls.is_empty() {
                    answer = message.content.clone();
                    continue;
                }
                let preamble =
                    Some(message.content.trim().to_string()).filter(|text| !text.is_empty());
                for (index, call) in message.tool_calls.iter().enumerate() {
                    steps.push(HistoryToolStep {
                        id: call.call_id.clone(),
                        name: call.name.clone(),
                        args: call.args.clone(),
                        output: None,
                        is_error: false,
                        preamble: if index == 0 { preamble.clone() } else { None },
                    });
                }
            }
            Role::Tool => {
                if let Some(call_id) = message.tool_call_id.as_deref()
                    && let Some(step) = steps.iter_mut().find(|step| step.id == call_id)
                {
                    step.output = Some(message.content.clone());
                    step.is_error = message.is_error;
                }
            }
            _ => {}
        }
    }

    HistoryTurn {
        user: user.content.clone(),
        thinking: None,
        steps,
        images: history_images_of(user),
        answer,
    }
}

/// Splits `checkpoint.messages` into turns: every `Role::User` message opens
/// a new turn containing the messages up to the next user prompt.
fn turns_of(checkpoint: &Checkpoint) -> Vec<HistoryTurn> {
    let mut turns: Vec<HistoryTurn> = Vec::new();
    let mut index = 0usize;
    while index < checkpoint.messages.len() {
        let message = &checkpoint.messages[index];
        if message.role != Role::User {
            index += 1;
            continue;
        }
        let next_user = checkpoint.messages[index + 1..]
            .iter()
            .position(|m| m.role == Role::User)
            .map_or(checkpoint.messages.len(), |offset| index + 1 + offset);
        turns.push(turn_of(message, &checkpoint.messages[index + 1..next_user]));
        index = next_user;
    }
    turns
}

/// Per-turn reasoning and session usage derived from the persisted event log.
#[derive(Debug, Default)]
pub(crate) struct EventInsights {
    thinking: Vec<String>,
    usage: HistoryUsage,
    /// Error of the latest `RunFailed`, cleared by a later `RunCompleted`.
    pub(crate) error: Option<String>,
}

/// Reads `events.jsonl` for `run_id` and splits its `ReasoningDelta` stream
/// by turn boundaries (`RunStarted`/`RunResumed` opens a turn). Usage is the
/// sum of every `ModelResponse`'s provider usage.
async fn event_insights(state: &AppState, run_id: &str) -> EventInsights {
    let records = load_event_records(state, run_id).await;
    insights_from_records(&records)
}

pub(crate) fn insights_from_records(records: &[EventRecord]) -> EventInsights {
    let mut thinking: Vec<String> = Vec::new();
    let mut usage = HistoryUsage::default();
    let mut error: Option<String> = None;

    for record in records {
        match &record.event {
            Event::RunStarted { .. } | Event::RunResumed { .. } => {
                thinking.push(String::new());
            }
            Event::ReasoningDelta { content } => {
                if thinking.is_empty() {
                    thinking.push(String::new());
                }
                if let Some(slot) = thinking.last_mut() {
                    slot.push_str(content);
                }
            }
            Event::ModelResponse {
                usage: Some(provider_usage),
                ..
            } => {
                usage.input_tokens = usage
                    .input_tokens
                    .saturating_add(provider_usage.input_tokens);
                usage.output_tokens = usage
                    .output_tokens
                    .saturating_add(provider_usage.output_tokens);
            }
            Event::RunFailed { error: message } => {
                error = Some(message.clone());
            }
            Event::RunCompleted { .. } => {
                error = None;
            }
            _ => {}
        }
    }
    usage.total_tokens = usage.input_tokens.saturating_add(usage.output_tokens);
    EventInsights {
        thinking,
        usage,
        error,
    }
}

/// Applies `events.jsonl` insights to the checkpoint turns: per-turn thinking
/// streams are matched by turn index.
fn merge_insights(turns: &mut [HistoryTurn], insights: &EventInsights) {
    for (index, turn) in turns.iter_mut().enumerate() {
        if let Some(thinking) = insights.thinking.get(index)
            && !thinking.trim().is_empty()
        {
            turn.thinking = Some(thinking.clone());
        }
    }
}

/// Test hook exposing the pure event-log reducer for unit assertions.
#[cfg(test)]
pub(crate) fn insights_for_tests(records: &[EventRecord]) -> (Vec<String>, HistoryUsage) {
    let insights = insights_from_records(records);
    (insights.thinking, insights.usage)
}

/// One slot of the model's context window, serialized as the `"context"`
/// object on `GET /runs/{run_id}/history` and `POST /runs/{run_id}/compact`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ContextBreakdown {
    pub limit_tokens: u64,
    pub system_prompt_tokens: u64,
    pub system_tools_tokens: u64,
    pub skills_tokens: u64,
    pub skills_count: usize,
    pub messages_tokens: u64,
    pub used_tokens: u64,
    pub percent: f64,
}

/// Fallback system-prompt estimate when a checkpoint carries no system message.
const DEFAULT_SYSTEM_PROMPT_TOKENS: u64 = 350;
/// Fallback tool-definition estimate when no registry specs are available.
const DEFAULT_TOOL_SPECS_TOKENS: u64 = 1200;
/// Model-summarized messages must finish within this many seconds; the
/// deterministic extractive fallback takes over otherwise.
const COMPACT_MODEL_TIMEOUT: Duration = Duration::from_secs(20);
/// Longest summary preview echoed back for the inline status line.
const SUMMARY_PREVIEW_CHARS: usize = 240;

/// The context window of the active model profile. Profiles default to 1M.
fn context_limit(state: &AppState) -> u64 {
    match state.model_config.as_ref() {
        Some(manager) => {
            let window = manager.snapshot().context_window;
            if window == 0 {
                crate::model_config::DEFAULT_CONTEXT_WINDOW
            } else {
                window
            }
        }
        None => crate::model_config::DEFAULT_CONTEXT_WINDOW,
    }
}

/// Heuristic estimated tokens for `text` (4 chars per token).
fn estimate_tokens(text: &str) -> u64 {
    HeuristicEstimator::new().estimate_text(text)
}

/// Estimated tokens of the runner's registered tool definitions; the fixed
/// default stands in when no specs are available.
fn tool_specs_tokens(state: &AppState) -> u64 {
    let specs = state.runner.tool_specs();
    if specs.is_empty() {
        DEFAULT_TOOL_SPECS_TOKENS
    } else {
        HeuristicEstimator::new().estimate_tools(&specs)
    }
}

/// Installed skills visible to this server: `(count, estimated tokens)`.
fn installed_skills(state: &AppState) -> (usize, u64) {
    let roots = state.skill_roots();
    let mut skills = scan_skill_root(&roots.skills_dir(), "user");
    if let Some(workspace) = &roots.workspace_root {
        let workspace_root = workspace.join(".agents").join("skills");
        let names: Vec<String> = skills.iter().map(|skill| skill.name.clone()).collect();
        for skill in scan_skill_root(&workspace_root, "workspace") {
            if !names.contains(&skill.name) {
                skills.push(skill);
            }
        }
    }
    let tokens = skills
        .iter()
        .map(|skill| estimate_tokens(&skill.name) + estimate_tokens(&skill.description) + 4)
        .sum();
    (skills.len(), tokens)
}

/// Breakdown of the model context window for one checkpoint. `persisted_input`
/// is the latest provider-reported `usage.input_tokens` (0 when unknown): when
/// it exceeds the heuristic message estimate, the difference is attributed to
/// `messages_tokens` so `used_tokens` reflects real model usage.
fn context_breakdown(
    state: &AppState,
    checkpoint: &Checkpoint,
    persisted_input: u64,
) -> ContextBreakdown {
    let limit_tokens = context_limit(state);

    let system_text: String = checkpoint
        .messages
        .iter()
        .filter(|message| message.role == Role::System)
        .map(|message| message.content.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    let system_prompt_tokens = if system_text.trim().is_empty() {
        DEFAULT_SYSTEM_PROMPT_TOKENS
    } else {
        estimate_tokens(&system_text)
    };

    let system_tools_tokens = tool_specs_tokens(state);
    let (skills_count, skills_tokens) = installed_skills(state);

    let estimator = HeuristicEstimator::new();
    let non_system: Vec<Message> = checkpoint
        .messages
        .iter()
        .filter(|message| message.role != Role::System)
        .cloned()
        .collect();
    let heuristic_messages = estimator.estimate_messages(&non_system);
    let fixed_parts = system_prompt_tokens + system_tools_tokens + skills_tokens;
    // Scale messages_tokens so used_tokens reflects the real model usage when
    // the persisted `usage.input_tokens` exceeds the heuristic total.
    let messages_tokens = if persisted_input > fixed_parts.saturating_add(heuristic_messages) {
        persisted_input.saturating_sub(fixed_parts)
    } else {
        heuristic_messages
    };

    let used_tokens = fixed_parts + messages_tokens;
    let percent = if limit_tokens == 0 {
        0.0
    } else {
        ((used_tokens as f64 / limit_tokens as f64) * 100.0).min(100.0)
    };
    ContextBreakdown {
        limit_tokens,
        system_prompt_tokens,
        system_tools_tokens,
        skills_tokens,
        skills_count,
        messages_tokens,
        used_tokens,
        percent,
    }
}

/// `usage.input_tokens` of the most recent `ModelResponse` in `records`.
fn latest_input_tokens(records: &[EventRecord]) -> u64 {
    records
        .iter()
        .rev()
        .find_map(|record| match &record.event {
            Event::ModelResponse {
                usage: Some(usage), ..
            } => Some(usage.input_tokens),
            _ => None,
        })
        .unwrap_or(0)
}

/// Reads `events.jsonl` for `run_id` into raw records, tolerating a missing
/// or malformed log.
async fn load_event_records(state: &AppState, run_id: &str) -> Vec<EventRecord> {
    let path = state.event_log.events_path(&RunId(run_id.to_string()));
    let Ok(text) = tokio::fs::read_to_string(&path).await else {
        return Vec::new();
    };
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

/// Builds a clean deterministic extractive summary from the shadowed messages,
/// used when the active model is `fake` or its call fails/times out. Returns
/// `None` when the shadowed range carries no text at all.
fn extractive_summary(shadowed: &[Message]) -> Option<String> {
    let mut lines: Vec<String> = Vec::new();
    for message in shadowed {
        let content = message
            .content
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if content.is_empty() {
            continue;
        }
        let label = match message.role {
            Role::System => "S",
            Role::User => "U",
            Role::Assistant => "A",
            Role::Tool => "T",
        };
        let mut snippet: String = content.chars().take(160).collect();
        if content.chars().count() > 160 {
            snippet.push('…');
        }
        lines.push(format!("- {label}: {snippet}"));
    }
    if lines.is_empty() {
        return None;
    }
    let mut summary = String::from("Earlier messages:\n");
    for line in lines.iter().take(24) {
        summary.push_str(line);
        summary.push('\n');
    }
    Some(summary.trim_end().to_string())
}

/// Asks the active model to summarize `transcript`, falling back to the
/// deterministic extractive summary when the model is `fake`, fails, or
/// exceeds [`COMPACT_MODEL_TIMEOUT`].
async fn summarize_shadowed(
    state: &AppState,
    transcript: String,
    shadowed: &[Message],
) -> Option<String> {
    let is_fake = state
        .model_config
        .as_ref()
        .map(|manager| manager.snapshot().provider == ProviderKind::Fake)
        .unwrap_or(true);
    if !is_fake && !transcript.trim().is_empty() {
        let client: Arc<dyn ModelClient> = state.model_config.as_ref().map_or_else(
            || state.runner.model(),
            |manager| manager.client() as Arc<dyn ModelClient>,
        );
        let request = CompletionRequest::new(vec![
            Message::system(zf_compaction::SUMMARIZE_PROMPT),
            Message::user(transcript),
        ]);
        if let Ok(Ok(response)) =
            tokio::time::timeout(COMPACT_MODEL_TIMEOUT, client.complete(request)).await
            && !response.content.trim().is_empty()
        {
            return Some(response.content.trim().to_string());
        }
    }
    extractive_summary(shadowed)
}

/// `POST /runs/{run_id}/compact`: summarizes the earlier messages of a
/// conversation into one summary message, keeps the system prompt (if any)
/// and the last two messages, saves the compacted checkpoint and reports the
/// before/after token counts plus the refreshed context breakdown.
pub(crate) async fn compact(
    State(state): State<AppState>,
    UrlPath(run_id): UrlPath<String>,
) -> Response {
    let id = RunId(run_id.clone());
    let checkpoint = match state.checkpoints.load(&id).await {
        Ok(Some(checkpoint)) => checkpoint,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": format!("unknown run `{run_id}`") })),
            )
                .into_response();
        }
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": error.to_string() })),
            )
                .into_response();
        }
    };

    let records = load_event_records(&state, &run_id).await;
    let persisted_input = latest_input_tokens(&records);
    let before = context_breakdown(&state, &checkpoint, persisted_input);

    let mut system_messages: Vec<Message> = Vec::new();
    let mut non_system: Vec<Message> = Vec::new();
    for message in &checkpoint.messages {
        if message.role == Role::System {
            system_messages.push(message.clone());
        } else {
            non_system.push(message.clone());
        }
    }

    if non_system.len() < 4 {
        return Json(serde_json::json!({
            "ok": true,
            "compacted": false,
            "message": "Context is already compact.",
            "before_tokens": before.used_tokens,
            "after_tokens": before.used_tokens,
            "saved_tokens": 0,
            "context": before,
        }))
        .into_response();
    }

    let split_at = non_system.len() - 2;
    let shadowed: Vec<Message> = non_system[..split_at].to_vec();
    let retained: Vec<Message> = non_system[split_at..].to_vec();

    let run_input = shadowed
        .iter()
        .find(|message| message.role == Role::User)
        .map(|message| message.content.clone())
        .unwrap_or_default();
    let transcript = zf_compaction::format_transcript(
        &zf_compaction::SummarizeRequest {
            run_input,
            prior_summaries: Vec::new(),
            messages: shadowed.clone(),
            max_summary_tokens: 0,
        },
        0,
        0,
    );

    let summary_text = match summarize_shadowed(&state, transcript, &shadowed).await {
        Some(text) => text,
        None => {
            return Json(serde_json::json!({
                "ok": true,
                "compacted": false,
                "message": "Nothing to compress.",
                "before_tokens": before.used_tokens,
                "after_tokens": before.used_tokens,
                "saved_tokens": 0,
                "context": before,
            }))
            .into_response();
        }
    };
    let summary_message = Message::user(format!("{SUMMARY_PREFIX}\n\n{summary_text}"));

    let mut candidate: Vec<Message> =
        Vec::with_capacity(system_messages.len() + 1 + retained.len());
    candidate.extend(system_messages.iter().cloned());
    candidate.push(summary_message);
    candidate.extend(retained);

    // A tiny shadowed range can be smaller than the fixed handoff prefix.
    // Never grow the context: leave the checkpoint untouched and report it
    // as already compact instead.
    let estimator = HeuristicEstimator::new();
    let shadowed_tokens = estimator.estimate_messages(&shadowed);
    let summary_message_index = system_messages.len();
    let summary_tokens =
        estimator.estimate_messages(std::slice::from_ref(&candidate[summary_message_index]));
    if summary_tokens >= shadowed_tokens {
        return Json(serde_json::json!({
            "ok": true,
            "compacted": false,
            "message": "Context is already compact.",
            "before_tokens": before.used_tokens,
            "after_tokens": before.used_tokens,
            "saved_tokens": 0,
            "context": before,
        }))
        .into_response();
    }

    let compacted = Checkpoint {
        messages: candidate,
        ..checkpoint
    };
    if let Err(error) = state.checkpoints.save(&compacted).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": error.to_string() })),
        )
            .into_response();
    }

    let after = context_breakdown(&state, &compacted, 0);
    let summary_preview: String = summary_text.chars().take(SUMMARY_PREVIEW_CHARS).collect();
    Json(serde_json::json!({
        "ok": true,
        "compacted": true,
        "before_tokens": before.used_tokens,
        "after_tokens": after.used_tokens,
        "saved_tokens": before.used_tokens.saturating_sub(after.used_tokens),
        "summary_preview": summary_preview,
        "context": after,
    }))
    .into_response()
}

/// Lists every conversation: durable checkpoints first, newest first, then
/// any in-memory run that has no checkpoint yet. Child subagent runs are
/// hidden from the main list; they surface under their parent via
/// `GET /runs/{run_id}/subagents`.
pub(crate) async fn list(State(state): State<AppState>) -> Response {
    let persisted = match state.checkpoints.list().await {
        Ok(checkpoints) => checkpoints,
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": error.to_string() })),
            )
                .into_response();
        }
    };

    let bot_threads: Vec<String> = state
        .bots
        .as_ref()
        .map(|supervisor| supervisor.thread_run_ids())
        .unwrap_or_default();
    let is_bot_thread = |run_id: &str| bot_threads.iter().any(|thread| thread == run_id);

    let mut seen: Vec<String> = Vec::with_capacity(persisted.len());
    let mut runs: Vec<RunSummary> = Vec::with_capacity(persisted.len());
    for checkpoint in &persisted {
        let run_id = checkpoint.run_id.0.clone();
        seen.push(run_id.clone());
        let title = title_of(checkpoint);
        if is_child_run(&state, &run_id, &title) || is_bot_thread(&run_id) {
            continue;
        }
        let workspace = workspace_of(&state, &run_id);
        let updated_at = updated_at_of(&state, &run_id, Some(Utc::now()));
        runs.push(RunSummary {
            workspace_name: workspace.as_deref().map(workspace_name),
            workspace,
            run_id,
            title,
            status: status_of(&state, checkpoint).to_string(),
            seq: checkpoint.seq,
            turn_count: turn_count_of(checkpoint),
            updated_at,
        });
    }

    for (run_id, status) in state.listed_runs() {
        if seen.contains(&run_id)
            || state.session_meta.child_of(&run_id).is_some()
            || is_bot_thread(&run_id)
        {
            continue;
        }
        let label = match status {
            RunStatus::Running => "running",
            RunStatus::Completed { .. } => "completed",
            RunStatus::Failed { .. } => "failed",
        };
        let workspace = workspace_of(&state, &run_id);
        let updated_at = updated_at_of(&state, &run_id, Some(Utc::now()));
        runs.push(RunSummary {
            workspace_name: workspace.as_deref().map(workspace_name),
            workspace,
            run_id,
            title: UNTITLED.to_string(),
            status: label.to_string(),
            seq: 0,
            turn_count: 0,
            updated_at,
        });
    }

    Json(serde_json::json!({ "runs": runs })).into_response()
}

/// One row of `GET /runs/{run_id}/subagents`: a persistent child teammate
/// linked to its parent conversation.
#[derive(Clone, Debug, Serialize)]
pub struct SubagentRunSummary {
    pub run_id: String,
    pub role: String,
    pub kind: String,
    pub title: String,
    pub status: String,
    pub turn_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<DateTime<Utc>>,
}

/// `GET /runs/{run_id}/subagents`: lists every child run spawned by
/// `run_id`, whether it came from the `task` tool or a `team_run` DAG.
pub(crate) async fn subagents(
    State(state): State<AppState>,
    UrlPath(parent_run_id): UrlPath<String>,
) -> Response {
    let mut rows: Vec<SubagentRunSummary> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for (child_id, meta) in state.session_meta.children_of(&parent_run_id) {
        seen.push(child_id.clone());
        let checkpoint = state
            .checkpoints
            .load(&RunId(child_id.clone()))
            .await
            .ok()
            .flatten();
        rows.push(subagent_summary(
            &state,
            &child_id,
            &meta,
            checkpoint.as_ref(),
        ));
    }
    // A child whose linkage has not yet been flushed to disk can still be
    // recovered from the live checkpoint table by matching its parent.
    if let Ok(checkpoints) = state.checkpoints.list().await {
        for checkpoint in checkpoints {
            let child_id = checkpoint.run_id.0.clone();
            if seen.contains(&child_id) {
                continue;
            }
            let Some(meta) = state.session_meta.child_of(&child_id) else {
                continue;
            };
            if meta.parent_run_id != parent_run_id {
                continue;
            }
            rows.push(subagent_summary(
                &state,
                &child_id,
                &meta,
                Some(&checkpoint),
            ));
        }
    }
    rows.sort_by(|a, b| a.run_id.cmp(&b.run_id));
    Json(serde_json::json!({ "subagents": rows })).into_response()
}

fn subagent_summary(
    state: &AppState,
    child_id: &str,
    meta: &ChildMeta,
    checkpoint: Option<&Checkpoint>,
) -> SubagentRunSummary {
    let turn_count = checkpoint.map_or(0, turn_count_of);
    let status = match checkpoint {
        Some(checkpoint) => status_of(state, checkpoint).to_string(),
        None => match state.run_status(child_id) {
            Some(live) => live.label().to_string(),
            None => "interrupted".to_string(),
        },
    };
    let title = match checkpoint {
        Some(checkpoint) => subagent_title_of(checkpoint),
        None => UNTITLED.to_string(),
    };
    SubagentRunSummary {
        run_id: child_id.to_string(),
        role: meta.role.clone(),
        kind: if meta.kind.is_empty() {
            "subagent".to_string()
        } else {
            meta.kind.clone()
        },
        title,
        status,
        turn_count,
        updated_at: updated_at_of(state, child_id, checkpoint.map(|_| Utc::now())),
    }
}

/// Returns the full multi-turn transcript of one conversation.
pub(crate) async fn history(
    State(state): State<AppState>,
    UrlPath(run_id): UrlPath<String>,
) -> Response {
    match history_value(&state, &run_id).await {
        Ok(value) => Json(value).into_response(),
        Err((StatusCode::NOT_FOUND, error)) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": error })),
        )
            .into_response(),
        Err((status, error)) => {
            (status, Json(serde_json::json!({ "error": error }))).into_response()
        }
    }
}

/// Longest accepted run id; generated ids are 32 hex chars, child ids may
/// carry a readable suffix like `child-subagent-1`.
const MAX_RUN_ID_LEN: usize = 128;

/// A `run_id` usable as one path segment inside the sessions root: non-empty,
/// bounded, and free of separators or `..` so it can never escape the root.
fn is_safe_run_id(run_id: &str) -> bool {
    !run_id.is_empty()
        && run_id.len() <= MAX_RUN_ID_LEN
        && run_id != "."
        && run_id != ".."
        && !run_id.contains(['/', '\\', '\0'])
}

/// Removes `run_id`'s session directory under the event log's sessions root,
/// refusing anything that is not a direct child directory of that root.
async fn remove_session_dir(state: &AppState, run_id: &str) -> bool {
    if !is_safe_run_id(run_id) {
        return false;
    }
    let root = state.event_log.sessions_root();
    let dir = root.join(run_id);
    let Ok(metadata) = tokio::fs::symlink_metadata(&dir).await else {
        return false;
    };
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return false;
    }
    // `run_id` has no separators or dot segments, so `dir` is a direct child;
    // still verify the parent after resolution so a symlinked root or a race
    // can never delete outside the sessions root.
    if dir.parent() != Some(root) {
        return false;
    }
    tokio::fs::remove_dir_all(&dir).await.is_ok()
}

/// `DELETE /runs/{run_id}`: cancels the run when it is live, then
/// cascade-deletes the conversation and any linked child subagent runs from
/// the checkpoint store, the in-memory status table, the session bindings and
/// their session directories.
///
/// `200 { "deleted": true, "run_id": ..., "deleted_children": n }` when the
/// run existed anywhere, `404` when nothing knew about it.
pub(crate) async fn delete_run(
    State(state): State<AppState>,
    UrlPath(run_id): UrlPath<String>,
) -> Response {
    if !is_safe_run_id(&run_id) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": format!("invalid run id `{run_id}`") })),
        )
            .into_response();
    }

    // Stop a live run before its records disappear, so it cannot append new
    // checkpoints or events after the delete below.
    if state.run_status(&run_id).is_some() || state.runner.is_running(&RunId(run_id.clone())) {
        state.runner.cancel_run(&RunId(run_id.clone()));
    }

    let removed_meta = state.session_meta.remove_run(&run_id);
    let deleted_children = removed_meta.children.len();
    let mut targets: Vec<String> = Vec::with_capacity(1 + deleted_children);
    targets.push(run_id.clone());
    targets.extend(removed_meta.children);

    let mut existed = removed_meta.had_record;
    for target in &targets {
        let id = RunId(target.clone());
        match state.checkpoints.delete_run(&id).await {
            Ok(deleted) => existed |= deleted,
            Err(error) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": error.to_string() })),
                )
                    .into_response();
            }
        }
        existed |= state.remove_run_status(target);
        existed |= remove_session_dir(&state, target).await;
    }

    if !existed {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": format!("unknown run `{run_id}`") })),
        )
            .into_response();
    }

    Json(serde_json::json!({
        "deleted": true,
        "run_id": run_id,
        "deleted_children": deleted_children,
    }))
    .into_response()
}

/// Builds the `GET /runs/{run_id}/history` JSON document for `run_id`, shared
/// with the bot thread endpoint so both report the identical history shape.
pub(crate) async fn history_value(
    state: &AppState,
    run_id: &str,
) -> std::result::Result<serde_json::Value, (StatusCode, String)> {
    let id = RunId(run_id.to_string());
    let checkpoint = match state.checkpoints.load(&id).await {
        Ok(Some(checkpoint)) => checkpoint,
        Ok(None) => {
            return Err((StatusCode::NOT_FOUND, format!("unknown run `{run_id}`")));
        }
        Err(error) => {
            return Err((StatusCode::INTERNAL_SERVER_ERROR, error.to_string()));
        }
    };

    let status = status_of(state, &checkpoint).to_string();

    let workspace = workspace_of(state, run_id);
    let insights = event_insights(state, run_id).await;
    let records = load_event_records(state, run_id).await;
    let context = context_breakdown(state, &checkpoint, latest_input_tokens(&records));
    let mut turns = turns_of(&checkpoint);
    merge_insights(&mut turns, &insights);
    Ok(serde_json::json!({
        "run_id": run_id,
        "title": title_of(&checkpoint),
        "status": status,
        "last_seq": checkpoint.seq,
        "turn_count": turn_count_of(&checkpoint),
        "workspace": workspace,
        "workspace_name": workspace.as_deref().map(workspace_name),
        "messages": transcript_of(&checkpoint),
        "turns": turns,
        "usage": insights.usage,
        "context": context,
        "error": insights.error,
    }))
}
