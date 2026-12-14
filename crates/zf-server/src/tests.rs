use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::response::Response;
use http_body_util::BodyExt;
use tower::ServiceExt;
use zf_core::{Config, EventRecord, RunId, ToolCall};
use zf_model::CompletionResponse;
use zf_runtime::Runner;
use zf_store::{EventLog, JsonlEventLog, MemoryCheckpointStore};
use zf_tools::ToolRegistry;

use crate::{AppState, CyclingFakeModel, build_router};

/// Upper bound for any test that waits on background work or an SSE stream.
const TEST_TIMEOUT: Duration = Duration::from_secs(15);
/// How often polling helpers re-check the event log or run status.
const POLL_STEP: Duration = Duration::from_millis(20);

/// Builds state backed by a temp workspace and a cycling demo script: read
/// `hello.txt`, then answer with plain text, restarting for every run.
fn demo_state(dir: &Path) -> AppState {
    std::fs::write(dir.join("hello.txt"), "hello from disk\n").unwrap();
    let script = vec![
        CompletionResponse::with_tool_calls(
            "",
            vec![ToolCall {
                call_id: "call-1".into(),
                name: "read_file".into(),
                args: serde_json::json!({ "path": "hello.txt" }),
            }],
        ),
        CompletionResponse::text("task complete"),
    ];
    let event_log = Arc::new(JsonlEventLog::new(dir.join("sessions")));
    let runner = Runner::new(
        Arc::new(CyclingFakeModel::new(script)),
        ToolRegistry::with_builtins(dir).unwrap(),
        event_log.clone(),
        Arc::new(MemoryCheckpointStore::default()),
        Config {
            max_steps: 8,
            workspace_root: dir.to_path_buf(),
        },
    );
    AppState::new(Arc::new(runner), event_log)
}

fn run_request(uri: &str, prompt: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(format!(r#"{{"prompt": "{prompt}"}}"#)))
        .unwrap()
}

fn get_request(uri: &str) -> Request<Body> {
    Request::builder().uri(uri).body(Body::empty()).unwrap()
}

async fn response_text(response: Response) -> String {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

async fn response_json(response: Response) -> serde_json::Value {
    serde_json::from_str(&response_text(response).await).unwrap()
}

#[tokio::test]
async fn health_reports_ok() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(demo_state(dir.path()));

    let response = app.oneshot(get_request("/health")).await.unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let value = response_json(response).await;
    assert_eq!(value, serde_json::json!({ "ok": true }));
}

#[tokio::test]
async fn async_create_run_returns_202_and_writes_event_log() {
    let dir = tempfile::tempdir().unwrap();
    let state = demo_state(dir.path());
    let event_log = state.event_log.clone();
    let app = build_router(state);

    let response = app
        .oneshot(run_request("/runs", "read hello.txt"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);

    let value = response_json(response).await;
    let run_id = value["run_id"].as_str().unwrap().to_string();
    assert!(!run_id.is_empty());
    assert!(
        value.get("content").is_none(),
        "async create must not wait for content: {value}"
    );
    let run_id = RunId(run_id);

    let path = event_log.events_path(&run_id);
    let events = tokio::time::timeout(TEST_TIMEOUT, async {
        loop {
            if path.exists()
                && let Ok(events) = event_log.read_all(&run_id).await
                && events
                    .iter()
                    .any(|record| record.event.type_name() == "run_completed")
            {
                break events;
            }
            tokio::time::sleep(POLL_STEP).await;
        }
    })
    .await
    .expect("event log should reach run_completed within the timeout");

    assert!(
        events
            .iter()
            .any(|record| record.event.type_name() == "run_started")
    );
}

#[tokio::test]
async fn get_run_reports_status_until_completed() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(demo_state(dir.path()));

    let response = app
        .clone()
        .oneshot(run_request("/runs", "read hello.txt"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let value = response_json(response).await;
    let run_id = value["run_id"].as_str().unwrap().to_string();

    let final_status = tokio::time::timeout(TEST_TIMEOUT, async {
        loop {
            let response = app
                .clone()
                .oneshot(get_request(&format!("/runs/{run_id}")))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let value = response_json(response).await;
            assert_eq!(value["run_id"], run_id.as_str());
            match value["status"].as_str() {
                Some("completed") => break value,
                // The run may still be in flight; keep polling.
                Some("running") => {}
                other => panic!("unexpected status {other:?} for {value}"),
            }
            tokio::time::sleep(POLL_STEP).await;
        }
    })
    .await
    .expect("status should reach completed within the timeout");

    assert_eq!(final_status["content"], "task complete");
    assert!(final_status.get("error").is_none());
}

#[tokio::test]
async fn events_stream_replays_run_started_and_ends_with_run_completed() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(demo_state(dir.path()));

    let response = app
        .clone()
        .oneshot(run_request("/runs", "read hello.txt"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let value = response_json(response).await;
    let run_id = value["run_id"].as_str().unwrap().to_string();

    let response = app
        .oneshot(get_request(&format!("/runs/{run_id}/events")))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = tokio::time::timeout(TEST_TIMEOUT, response_text(response))
        .await
        .expect("SSE stream should finish within the timeout");

    let frames: Vec<&str> = body
        .lines()
        .filter(|line| line.starts_with("event: "))
        .collect();
    assert_eq!(frames.first().copied(), Some("event: run_started"));
    assert_eq!(frames.last().copied(), Some("event: run_completed"));
    assert!(body.contains("data: {"), "missing data frames: {body}");
    assert!(body.contains("task complete"), "body: {body}");
}

#[tokio::test]
async fn wait_true_keeps_synchronous_shape() {
    let dir = tempfile::tempdir().unwrap();
    let state = demo_state(dir.path());
    let event_log = state.event_log.clone();
    let app = build_router(state);

    let response = app
        .oneshot(run_request("/runs?wait=true", "read hello.txt"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let value = response_json(response).await;
    let run_id = value["run_id"].as_str().unwrap().to_string();
    assert!(!run_id.is_empty());
    assert_eq!(value["content"], "task complete");

    let events: Vec<EventRecord> = event_log.read_all(&RunId(run_id)).await.unwrap();
    assert!(
        events
            .iter()
            .any(|record| record.event.type_name() == "run_completed")
    );
}

#[tokio::test]
async fn unknown_run_status_returns_404() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(demo_state(dir.path()));

    let response = app
        .oneshot(get_request("/runs/does-not-exist"))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}
