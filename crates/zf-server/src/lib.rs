//! HTTP/SSE server for the Zenforge runtime.
//!
//! MVP shape (milestone M7): a `POST /runs` request runs one prompt to
//! completion inside the request, while `GET /runs/{run_id}/events` replays
//! the run's JSONL event log and then tails it with a short poll interval.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Response;
use axum::response::sse::{Event, Sse};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::Stream;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use zf_core::{Event as RunEvent, RunId};
use zf_runtime::Runner;
use zf_store::{EventLog, JsonlEventLog};

/// How often the SSE endpoint re-reads `events.jsonl` for new records.
const POLL_INTERVAL: Duration = Duration::from_millis(200);
/// Hard cap on how long a single event stream stays open.
const STREAM_LIMIT: Duration = Duration::from_secs(60);
/// Buffer between the polling task and the response body.
const EVENT_CHANNEL_CAPACITY: usize = 64;

/// Shared server state: one runner plus the event log it writes to.
#[derive(Clone)]
pub struct AppState {
    pub runner: Arc<Runner>,
    pub event_log: Arc<JsonlEventLog>,
}

/// Builds the axum router for the given state.
pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/runs", post(create_run))
        .route("/runs/{run_id}/events", get(run_events))
        .with_state(state)
}

/// Serves the HTTP API on `addr` until the process is stopped.
pub async fn serve(state: AppState, addr: SocketAddr) -> std::io::Result<()> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, build_router(state)).await
}

async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "ok": true }))
}

#[derive(Deserialize)]
struct CreateRunRequest {
    prompt: String,
}

#[derive(Serialize)]
struct CreateRunResponse {
    run_id: String,
    content: String,
}

/// Runs one prompt synchronously and returns the finished outcome.
async fn create_run(State(state): State<AppState>, Json(body): Json<CreateRunRequest>) -> Response {
    match state.runner.run(&body.prompt).await {
        Ok(outcome) => Json(CreateRunResponse {
            run_id: outcome.run_id.0,
            content: outcome.content,
        })
        .into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": error.to_string() })),
        )
            .into_response(),
    }
}

/// Streams a run's persisted events as server-sent events.
///
/// Every record is sent as `event: <type>` plus its JSON body under `data:`;
/// already-written records are replayed first, then the file is polled for
/// new ones. The stream ends after `run_completed`/`run_failed` or once the
/// [`STREAM_LIMIT`] is reached.
async fn run_events(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    Sse::new(event_stream(state.event_log, RunId(run_id)))
}

fn event_stream(
    event_log: Arc<JsonlEventLog>,
    run_id: RunId,
) -> impl Stream<Item = Result<Event, Infallible>> {
    let (tx, rx) = mpsc::channel(EVENT_CHANNEL_CAPACITY);
    tokio::spawn(async move {
        let deadline = Instant::now() + STREAM_LIMIT;
        let mut sent = 0usize;
        loop {
            // A missing file just means the run has not written anything yet;
            // keep polling until it appears or the stream deadline passes.
            if let Ok(records) = event_log.read_all(&run_id).await {
                while sent < records.len() {
                    let record = &records[sent];
                    sent += 1;
                    let event = Event::default()
                        .event(record.event.type_name())
                        .data(serde_json::to_string(record).expect("event record serializes"));
                    let terminal = matches!(
                        record.event,
                        RunEvent::RunCompleted { .. } | RunEvent::RunFailed { .. }
                    );
                    if tx.send(Ok(event)).await.is_err() {
                        return; // client hung up
                    }
                    if terminal {
                        return;
                    }
                }
            }
            if Instant::now() >= deadline {
                return;
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    });
    ReceiverStream::new(rx)
}

#[cfg(test)]
mod tests;
