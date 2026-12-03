//! Persisted session listing and history endpoints.
//!
//! `GET /runs` merges the durable checkpoint store with this process's
//! in-memory run table so a browser refresh (or a server restart) still sees
//! its conversations. `GET /runs/{run_id}/history` rebuilds the full
//! multi-turn user/assistant transcript from the latest checkpoint so the
//! WebUI can restore a conversation and keep appending to it.

use axum::Json;
use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use zf_core::{Role, RunId};
use zf_store::{Checkpoint, CheckpointState};

use crate::{AppState, RunStatus};

/// One row of `GET /runs`: a persisted or in-memory conversation summary.
#[derive(Clone, Debug, Serialize)]
pub struct RunSummary {
    pub run_id: String,
    pub title: String,
    pub status: String,
    pub seq: u64,
    pub turn_count: usize,
}

/// One message of the restored transcript.
#[derive(Clone, Debug, Serialize)]
pub struct HistoryMessage {
    pub role: String,
    pub content: String,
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
fn transcript_of(checkpoint: &Checkpoint) -> Vec<HistoryMessage> {
    checkpoint
        .messages
        .iter()
        .filter(|message| matches!(message.role, Role::User | Role::Assistant))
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
        seen.push(checkpoint.run_id.0.clone());
        runs.push(RunSummary {
            run_id: checkpoint.run_id.0.clone(),
            title: title_of(checkpoint),
            status: status_of(checkpoint).to_string(),
            seq: checkpoint.seq,
            turn_count: turn_count_of(checkpoint),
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
        runs.push(RunSummary {
            run_id,
            title: UNTITLED.to_string(),
            status: label.to_string(),
            seq: 0,
            turn_count: 0,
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

    Json(serde_json::json!({
        "run_id": run_id,
        "title": title_of(&checkpoint),
        "status": status,
        "last_seq": checkpoint.seq,
        "turn_count": turn_count_of(&checkpoint),
        "messages": transcript_of(&checkpoint),
    }))
    .into_response()
}
