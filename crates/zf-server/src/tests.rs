use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::response::Response;
use http_body_util::BodyExt;
use tower::ServiceExt;
use zf_core::{Config, RunId, ToolCall};
use zf_model::{CompletionResponse, FakeModel};
use zf_runtime::Runner;
use zf_store::{EventLog, JsonlEventLog, MemoryCheckpointStore};
use zf_tools::ToolRegistry;

use crate::{AppState, build_router};

/// Builds state backed by a temp workspace and the CLI demo script: read
/// `hello.txt` once, then answer with plain text.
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
        Arc::new(FakeModel::new(script)),
        ToolRegistry::with_builtins(dir).unwrap(),
        event_log.clone(),
        Arc::new(MemoryCheckpointStore::default()),
        Config {
            max_steps: 8,
            workspace_root: dir.to_path_buf(),
        },
    );
    AppState {
        runner: Arc::new(runner),
        event_log,
    }
}

fn run_request(prompt: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri("/runs")
        .header("content-type", "application/json")
        .body(Body::from(format!(r#"{{"prompt": "{prompt}"}}"#)))
        .unwrap()
}

async fn response_text(response: Response) -> String {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[tokio::test]
async fn health_reports_ok() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(demo_state(dir.path()));

    let response = app
        .oneshot(
            Request::builder()
                .uri("/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let value: serde_json::Value = serde_json::from_str(&response_text(response).await).unwrap();
    assert_eq!(value, serde_json::json!({ "ok": true }));
}

#[tokio::test]
async fn create_run_returns_run_id_and_writes_event_log() {
    let dir = tempfile::tempdir().unwrap();
    let state = demo_state(dir.path());
    let event_log = state.event_log.clone();
    let app = build_router(state);

    let response = app.oneshot(run_request("read hello.txt")).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let value: serde_json::Value = serde_json::from_str(&response_text(response).await).unwrap();
    let run_id = value["run_id"].as_str().unwrap().to_string();
    assert!(!run_id.is_empty());
    assert_eq!(value["content"], "task complete");

    let path = event_log.events_path(&RunId(run_id.clone()));
    assert!(path.exists(), "missing {}", path.display());
    let events = event_log.read_all(&RunId(run_id)).await.unwrap();
    assert!(
        events
            .iter()
            .any(|event| event.event.type_name() == "run_completed")
    );
}

#[tokio::test]
async fn events_stream_replays_run_started_and_run_completed() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(demo_state(dir.path()));

    let response = app
        .clone()
        .oneshot(run_request("read hello.txt"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value: serde_json::Value = serde_json::from_str(&response_text(response).await).unwrap();
    let run_id = value["run_id"].as_str().unwrap().to_string();

    let response = app
        .oneshot(
            Request::builder()
                .uri(format!("/runs/{run_id}/events"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = tokio::time::timeout(Duration::from_secs(10), response_text(response))
        .await
        .expect("SSE stream should finish within 10s");

    assert!(body.contains("event: run_started"), "body: {body}");
    assert!(body.contains("event: run_completed"), "body: {body}");
    assert!(body.contains("task complete"), "body: {body}");
}
