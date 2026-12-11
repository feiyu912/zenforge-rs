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

use axum::Json;
use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::Serialize;
use zf_core::{Event, EventRecord, Message, Role, RunId};
use zf_store::{Checkpoint, CheckpointState};

use crate::{AppState, RunStatus};

/// File name of the `run_id -> workspace_root` bindings inside the data dir.
pub const SESSION_META_FILE: &str = "session-meta.json";

/// Durable bindings from each conversation to the workspace it was created
/// in, so `GET /runs` can group sessions by workspace across restarts.
///
/// The document is a flat `{ run_id: workspace_root }` map persisted to
/// `<data-dir>/session-meta.json`. Values are never replaced once recorded,
/// so a session started before a workspace switch keeps its original root.
#[derive(Clone, Debug)]
pub struct SessionMetaStore {
    bindings: Arc<RwLock<BTreeMap<String, String>>>,
    path: PathBuf,
}

impl SessionMetaStore {
    /// Opens the store under `data_dir`; a missing file starts empty.
    pub fn open(data_dir: impl Into<PathBuf>) -> std::io::Result<Self> {
        let path = data_dir.into().join(SESSION_META_FILE);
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
        Ok(Self {
            bindings: Arc::new(RwLock::new(bindings)),
            path,
        })
    }

    /// A store that keeps bindings in memory only, for unconfigured servers.
    pub fn in_memory() -> Self {
        Self {
            bindings: Arc::new(RwLock::new(BTreeMap::new())),
            path: PathBuf::new(),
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
}

/// Writes `bindings` to `path` atomically (temp file + rename).
fn persist(path: &Path, bindings: &BTreeMap<String, String>) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(bindings).map_err(std::io::Error::other)?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension("json.tmp");
    std::fs::write(&temp, bytes)?;
    std::fs::rename(&temp, path)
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

/// Counts the user prompts in a checkpoint's transcript.
fn turn_count_of(checkpoint: &Checkpoint) -> usize {
    checkpoint
        .messages
        .iter()
        .filter(|message| message.role == Role::User)
        .count()
}

/// Maps a checkpoint state onto the wire status label.
fn status_of(checkpoint: &Checkpoint) -> &'static str {
    match checkpoint.state {
        CheckpointState::Created | CheckpointState::ModelTurn | CheckpointState::ToolTurn => {
            "running"
        }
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
struct EventInsights {
    thinking: Vec<String>,
    usage: HistoryUsage,
}

/// Reads `events.jsonl` for `run_id` and splits its `ReasoningDelta` stream
/// by turn boundaries (`RunStarted`/`RunResumed` opens a turn). Usage is the
/// sum of every `ModelResponse`'s provider usage.
async fn event_insights(state: &AppState, run_id: &str) -> EventInsights {
    let path = state.event_log.events_path(&RunId(run_id.to_string()));
    let Ok(text) = tokio::fs::read_to_string(&path).await else {
        return EventInsights::default();
    };
    let records: Vec<EventRecord> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    insights_from_records(&records)
}

fn insights_from_records(records: &[EventRecord]) -> EventInsights {
    let mut thinking: Vec<String> = Vec::new();
    let mut usage = HistoryUsage::default();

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
            _ => {}
        }
    }
    usage.total_tokens = usage.input_tokens.saturating_add(usage.output_tokens);
    EventInsights { thinking, usage }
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

/// Lists every conversation: durable checkpoints first, newest first, then
/// any in-memory run that has no checkpoint yet.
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

    let mut seen: Vec<String> = Vec::with_capacity(persisted.len());
    let mut runs: Vec<RunSummary> = Vec::with_capacity(persisted.len());
    for checkpoint in &persisted {
        let run_id = checkpoint.run_id.0.clone();
        seen.push(run_id.clone());
        let workspace = workspace_of(&state, &run_id);
        let updated_at = updated_at_of(&state, &run_id, Some(Utc::now()));
        runs.push(RunSummary {
            workspace_name: workspace.as_deref().map(workspace_name),
            workspace,
            run_id,
            title: title_of(checkpoint),
            status: status_of(checkpoint).to_string(),
            seq: checkpoint.seq,
            turn_count: turn_count_of(checkpoint),
            updated_at,
        });
    }

    for (run_id, status) in state.listed_runs() {
        if seen.contains(&run_id) {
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

/// Returns the full multi-turn transcript of one conversation.
pub(crate) async fn history(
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

    let status = state
        .run_status(&run_id)
        .map(|status| status.label())
        .unwrap_or_else(|| status_of(&checkpoint));

    let workspace = workspace_of(&state, &run_id);
    let insights = event_insights(&state, &run_id).await;
    let mut turns = turns_of(&checkpoint);
    merge_insights(&mut turns, &insights);
    Json(serde_json::json!({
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
    }))
    .into_response()
}
