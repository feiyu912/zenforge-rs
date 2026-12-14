use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use tower::ServiceExt;
use zf_approval::{ApprovalBroker, ApprovalKind, ApprovalRequest};
use zf_core::{Config, Event, EventRecord, RunId, ToolCall};
use zf_goals::MemoryGoalStore;
use zf_jobs::JobManager;
use zf_model::{CompletionRequest, CompletionResponse, ModelClient};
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

/// A model that only answers after a delay, so a test can cancel in flight.
struct SlowModel;

#[async_trait::async_trait]
impl ModelClient for SlowModel {
    async fn complete(&self, _request: CompletionRequest) -> zf_core::Result<CompletionResponse> {
        tokio::time::sleep(Duration::from_secs(5)).await;
        Ok(CompletionResponse::text("slow"))
    }
}

#[tokio::test]
async fn cancel_endpoint_stops_an_in_flight_run() {
    let dir = tempfile::tempdir().unwrap();
    let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
    let runner = Runner::new(
        Arc::new(SlowModel),
        ToolRegistry::with_builtins(dir.path()).unwrap(),
        event_log.clone(),
        Arc::new(MemoryCheckpointStore::default()),
        Config {
            max_steps: 4,
            workspace_root: dir.path().to_path_buf(),
        },
    );
    let app = build_router(AppState::new(Arc::new(runner), event_log));

    // Unknown runs cannot be cancelled.
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/runs/does-not-exist/cancel")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let response = app
        .clone()
        .oneshot(run_request("/runs", "slow"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let run_id = response_json(response).await["run_id"]
        .as_str()
        .unwrap()
        .to_string();

    tokio::time::sleep(Duration::from_millis(50)).await;
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/runs/{run_id}/cancel"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);

    let status = tokio::time::timeout(TEST_TIMEOUT, async {
        loop {
            let response = app
                .clone()
                .oneshot(get_request(&format!("/runs/{run_id}")))
                .await
                .unwrap();
            let value = response_json(response).await;
            if value["status"] == "failed" {
                return value;
            }
            tokio::time::sleep(POLL_STEP).await;
        }
    })
    .await
    .expect("cancelled run should reach a failed status");

    assert!(
        status["error"].as_str().unwrap().contains("cancelled"),
        "status: {status}"
    );
}

#[tokio::test]
async fn cancel_immediately_after_202_is_not_lost() {
    let dir = tempfile::tempdir().unwrap();
    let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
    let runner = Runner::new(
        Arc::new(SlowModel),
        ToolRegistry::with_builtins(dir.path()).unwrap(),
        event_log.clone(),
        Arc::new(MemoryCheckpointStore::default()),
        Config {
            max_steps: 4,
            workspace_root: dir.path().to_path_buf(),
        },
    );
    let app = build_router(AppState::new(Arc::new(runner), event_log));

    let response = app
        .clone()
        .oneshot(run_request("/runs", "slow"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let run_id = response_json(response).await["run_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Cancel with no delay at all: the run id is already registered, so this
    // covers the window between the `202` and the background driver starting.
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/runs/{run_id}/cancel"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);

    let status = tokio::time::timeout(TEST_TIMEOUT, async {
        loop {
            let response = app
                .clone()
                .oneshot(get_request(&format!("/runs/{run_id}")))
                .await
                .unwrap();
            let value = response_json(response).await;
            if value["status"] == "failed" {
                return value;
            }
            tokio::time::sleep(POLL_STEP).await;
        }
    })
    .await
    .expect("a pre-registered run must observe the early cancel");

    assert!(
        status["error"].as_str().unwrap().contains("cancelled"),
        "status: {status}"
    );
}

/// Builds state like [`demo_state`] but with a job manager, so asynchronous
/// runs are submitted as managed jobs.
fn job_state(dir: &Path, jobs: Arc<JobManager>) -> AppState {
    let base = demo_state(dir);
    AppState::with_services(
        base.runner.clone(),
        base.event_log.clone(),
        None,
        Some(jobs),
        None,
    )
}

#[tokio::test]
async fn async_runs_appear_as_jobs_and_complete() {
    let dir = tempfile::tempdir().unwrap();
    let jobs = Arc::new(JobManager::new());
    let app = build_router(job_state(dir.path(), jobs.clone()));

    let response = app
        .clone()
        .oneshot(run_request("/runs", "read hello.txt"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let value = response_json(response).await;
    let run_id = value["run_id"].as_str().unwrap().to_string();
    let job_id = value["job_id"].as_str().unwrap().to_string();
    assert!(!job_id.is_empty(), "jobs-managed runs report a job id");

    let record = tokio::time::timeout(TEST_TIMEOUT, async {
        loop {
            let response = app
                .clone()
                .oneshot(get_request(&format!("/jobs/{job_id}")))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let value = response_json(response).await;
            assert_eq!(value["name"], run_id.as_str());
            if value["status"] == "completed" {
                break value;
            }
            tokio::time::sleep(POLL_STEP).await;
        }
    })
    .await
    .expect("the run's job should reach completed within the timeout");

    assert_eq!(record["output"], "task complete");
    assert!(record.get("error").is_none() || record["error"].is_null());

    let response = app.clone().oneshot(get_request("/jobs")).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let listed = response_json(response).await;
    let listed = listed["jobs"].as_array().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["id"], job_id.as_str());

    // The run status table tracks the same outcome.
    let response = app
        .oneshot(get_request(&format!("/runs/{run_id}")))
        .await
        .unwrap();
    assert_eq!(response_json(response).await["status"], "completed");
}

#[tokio::test]
async fn job_endpoints_report_404_without_a_manager() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(demo_state(dir.path()));

    let response = app.clone().oneshot(get_request("/jobs")).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let response = app.oneshot(get_request("/jobs/whatever")).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

fn goal_request(uri: &str, objective: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(format!(r#"{{"objective": "{objective}"}}"#)))
        .unwrap()
}

#[tokio::test]
async fn goal_endpoints_create_list_and_get() {
    let dir = tempfile::tempdir().unwrap();
    let base = demo_state(dir.path());
    let app = build_router(AppState::with_services(
        base.runner.clone(),
        base.event_log.clone(),
        None,
        None,
        Some(Arc::new(MemoryGoalStore::new())),
    ));

    let response = app
        .clone()
        .oneshot(goal_request("/goals", "ship the server integration"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let created = response_json(response).await;
    let goal_id = created["id"].as_str().unwrap().to_string();
    assert_eq!(created["status"], "active");

    let response = app.clone().oneshot(get_request("/goals")).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let listed = response_json(response).await;
    let listed = listed["goals"].as_array().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["id"], goal_id.as_str());
    assert_eq!(listed[0]["objective"], "ship the server integration");

    let response = app
        .clone()
        .oneshot(get_request(&format!("/goals/{goal_id}")))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = response_json(response).await;
    assert_eq!(value["id"], goal_id.as_str());
    assert_eq!(value["status"], "active");

    // A blank objective is rejected rather than silently stored.
    let response = app
        .clone()
        .oneshot(goal_request("/goals", "   "))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let response = app
        .oneshot(get_request("/goals/does-not-exist"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn goal_endpoints_report_404_without_a_store() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(demo_state(dir.path()));

    let response = app
        .clone()
        .oneshot(goal_request("/goals", "no store"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let response = app.clone().oneshot(get_request("/goals")).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let response = app.oneshot(get_request("/goals/anything")).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn approval_endpoints_list_and_resolve_requests() {
    let dir = tempfile::tempdir().unwrap();
    let broker = Arc::new(ApprovalBroker::new());
    let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
    let runner = Runner::new(
        Arc::new(CyclingFakeModel::new(vec![CompletionResponse::text("x")])),
        ToolRegistry::with_builtins(dir.path()).unwrap(),
        event_log.clone(),
        Arc::new(MemoryCheckpointStore::default()),
        Config {
            max_steps: 2,
            workspace_root: dir.path().to_path_buf(),
        },
    );
    let app = build_router(AppState::with_approvals(
        Arc::new(runner),
        event_log,
        Some(broker.clone()),
    ));

    let request = ApprovalRequest::new(
        RunId::new(),
        ApprovalKind::ToolCall {
            name: "read_file".into(),
            args: serde_json::json!({ "path": "a.txt" }),
        },
        "needs a human",
    );
    let _pending = broker.submit(request.clone());

    let response = app
        .clone()
        .oneshot(get_request("/approvals"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = response_json(response).await;
    let approvals = value["approvals"].as_array().unwrap();
    assert_eq!(approvals.len(), 1);
    assert_eq!(approvals[0]["id"], request.id.as_str());

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/approvals/{}", request.id))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"decision":"approved"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(broker.pending().is_empty());

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/approvals/unknown-id")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"decision":"approved"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn shell_tool_runs_through_the_sandbox_backend() {
    let dir = tempfile::tempdir().unwrap();
    let script = vec![
        CompletionResponse::with_tool_calls(
            "",
            vec![ToolCall {
                call_id: "call-1".into(),
                name: "shell".into(),
                args: serde_json::json!({ "command": "rm -rf /" }),
            }],
        ),
        CompletionResponse::text("done"),
    ];
    let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
    let runner = Runner::new(
        Arc::new(CyclingFakeModel::new(script)),
        ToolRegistry::with_builtins_sandboxed(dir.path(), Arc::new(zf_sandbox::NoopSandbox::new()))
            .unwrap(),
        event_log.clone(),
        Arc::new(MemoryCheckpointStore::default()),
        Config {
            max_steps: 4,
            workspace_root: dir.path().to_path_buf(),
        },
    );
    let app = build_router(AppState::new(Arc::new(runner), event_log.clone()));

    let response = app
        .oneshot(run_request("/runs?wait=true", "try to escape"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let run_id = RunId(
        response_json(response).await["run_id"]
            .as_str()
            .unwrap()
            .to_string(),
    );

    let events = event_log.read_all(&run_id).await.unwrap();
    let result = events
        .iter()
        .find_map(|record| match &record.event {
            Event::ToolResult {
                output, is_error, ..
            } => Some((output.clone(), *is_error)),
            _ => None,
        })
        .expect("the shell call must produce a tool result");
    assert!(result.1, "destructive command must fail: {result:?}");
    assert!(
        result.0.contains("sandbox rejected"),
        "the sandbox backend must have rejected it: {result:?}"
    );
}

fn post_json(uri: &str, body: serde_json::Value) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn schedule_state(dir: &Path) -> AppState {
    let base = demo_state(dir);
    let schedules = Arc::new(std::sync::Mutex::new(
        zf_schedule::File::open(dir.join("schedules.jsonl")).unwrap(),
    ));
    base.with_schedules(schedules)
}

#[tokio::test]
async fn schedule_endpoints_create_and_list() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(schedule_state(dir.path()));

    let response = app
        .clone()
        .oneshot(post_json(
            "/schedules",
            serde_json::json!({ "spec": "every 1h", "task": "review the repo" }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let created = response_json(response).await;
    let id = created["id"].as_str().unwrap().to_string();
    assert!(!id.is_empty());
    assert_eq!(created["task"], "review the repo");
    assert!(created["nextRunAt"].is_string(), "{created}");

    let response = app
        .clone()
        .oneshot(get_request("/schedules"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let listed = response_json(response).await;
    let schedules = listed["schedules"].as_array().unwrap();
    assert_eq!(schedules.len(), 1);
    assert_eq!(schedules[0]["id"], id.as_str());

    // An unparsable spec is rejected, not stored.
    let response = app
        .oneshot(post_json(
            "/schedules",
            serde_json::json!({ "spec": "whenever", "task": "x" }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn schedule_endpoints_report_404_without_a_store() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(demo_state(dir.path()));

    let response = app
        .clone()
        .oneshot(get_request("/schedules"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let response = app
        .oneshot(post_json(
            "/schedules",
            serde_json::json!({ "spec": "every 1h", "task": "x" }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

fn memory_state(dir: &Path) -> AppState {
    let base = demo_state(dir);
    let memories = Arc::new(zf_memory::FileStore::new(dir.join("memories")));
    base.with_memories(memories)
}

#[tokio::test]
async fn memory_endpoints_create_list_and_search() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(memory_state(dir.path()));

    let response = app
        .clone()
        .oneshot(post_json(
            "/memories",
            serde_json::json!({ "text": "Always run tests offline", "scope": "user" }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let created = response_json(response).await;
    assert_eq!(created["memory"]["text"], "Always run tests offline");

    let response = app
        .clone()
        .oneshot(post_json(
            "/memories",
            serde_json::json!({ "text": "Prefer rustls", "scope": "user", "tags": ["net"] }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);

    let response = app
        .clone()
        .oneshot(get_request("/memories?scope=user"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let listed = response_json(response).await;
    assert_eq!(listed["memories"].as_array().unwrap().len(), 2);

    let response = app
        .clone()
        .oneshot(get_request("/memories?scope=user&query=rustls"))
        .await
        .unwrap();
    let filtered = response_json(response).await;
    let matches = filtered["memories"].as_array().unwrap();
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0]["text"], "Prefer rustls");

    // A blank text is rejected, and an unknown scope is a bad request.
    let response = app
        .clone()
        .oneshot(post_json("/memories", serde_json::json!({ "text": "  " })))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let response = app
        .oneshot(get_request("/memories?scope=galaxy"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn memory_endpoints_report_404_without_a_store() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(demo_state(dir.path()));

    let response = app.clone().oneshot(get_request("/memories")).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let response = app
        .oneshot(post_json("/memories", serde_json::json!({ "text": "x" })))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

/// Parses every SSE data frame of `body` into (id, event name, EventRecord).
///
/// The endpoint emits one `id:` line, one `event:` line and one `data:` line
/// per frame, so walking the lines in order is enough.
fn sse_records(body: &str) -> Vec<(u64, String, EventRecord)> {
    let mut out = Vec::new();
    let mut id: Option<u64> = None;
    let mut name: Option<String> = None;
    for line in body.lines() {
        if let Some(rest) = line.strip_prefix("id: ") {
            id = Some(rest.trim().parse().expect("frame id is a seq"));
        } else if let Some(rest) = line.strip_prefix("event: ") {
            name = Some(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("data: ") {
            let record: EventRecord = serde_json::from_str(rest).unwrap();
            let id = id.take().expect("data frame carries an id");
            let name = name.take().expect("data frame carries a name");
            assert_eq!(id, record.seq, "SSE id must equal the record seq");
            out.push((id, name, record));
        }
    }
    out
}

/// Starts one run through the router and waits until its log is terminal.
async fn start_and_finish_run(app: &axum::Router, event_log: &Arc<JsonlEventLog>) -> String {
    let response = app
        .clone()
        .oneshot(run_request("/runs", "read hello.txt"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let run_id = response_json(response).await["run_id"]
        .as_str()
        .unwrap()
        .to_string();
    let id = RunId(run_id.clone());
    let path = event_log.events_path(&id);
    tokio::time::timeout(TEST_TIMEOUT, async {
        loop {
            if path.exists()
                && let Ok(events) = event_log.read_all(&id).await
                && events
                    .iter()
                    .any(|record| record.event.type_name() == "run_completed")
            {
                break;
            }
            tokio::time::sleep(POLL_STEP).await;
        }
    })
    .await
    .expect("run should finish within the timeout");
    run_id
}

fn events_request(run_id: &str, last_event_id: Option<&str>, query: &str) -> Request<Body> {
    let mut builder = Request::builder().uri(format!("/runs/{run_id}/events{query}"));
    if let Some(id) = last_event_id {
        builder = builder.header("last-event-id", id);
    }
    builder.body(Body::empty()).unwrap()
}

#[tokio::test]
async fn every_sse_frame_carries_an_id_matching_its_seq() {
    let dir = tempfile::tempdir().unwrap();
    let state = demo_state(dir.path());
    let event_log = state.event_log.clone();
    let app = build_router(state);
    let run_id = start_and_finish_run(&app, &event_log).await;

    let response = app
        .oneshot(events_request(&run_id, None, ""))
        .await
        .unwrap();
    let body = tokio::time::timeout(TEST_TIMEOUT, response_text(response))
        .await
        .expect("SSE stream should finish");
    let records = sse_records(&body);
    assert!(records.len() >= 2, "expected a full replay: {body}");
    let seqs: Vec<u64> = records.iter().map(|(id, _, _)| *id).collect();
    assert!(
        seqs.windows(2).all(|pair| pair[0] < pair[1]),
        "seqs must ascend: {seqs:?}"
    );
}

#[tokio::test]
async fn last_event_id_resumes_exactly_after_the_consumed_seq() {
    let dir = tempfile::tempdir().unwrap();
    let state = demo_state(dir.path());
    let event_log = state.event_log.clone();
    let app = build_router(state);
    let run_id = start_and_finish_run(&app, &event_log).await;

    let full = app
        .clone()
        .oneshot(events_request(&run_id, None, ""))
        .await
        .unwrap();
    let full = tokio::time::timeout(TEST_TIMEOUT, response_text(full))
        .await
        .unwrap();
    let all = sse_records(&full);
    assert!(all.len() >= 3, "need at least three events to cut: {full}");
    let cutoff = all[1].0;

    let resumed = app
        .oneshot(events_request(&run_id, Some(&cutoff.to_string()), ""))
        .await
        .unwrap();
    assert_eq!(resumed.status(), StatusCode::OK);
    let resumed = tokio::time::timeout(TEST_TIMEOUT, response_text(resumed))
        .await
        .unwrap();
    let tail = sse_records(&resumed);

    let expected: Vec<(u64, String, EventRecord)> = all
        .into_iter()
        .filter(|(seq, _, _)| *seq > cutoff)
        .collect();
    assert_eq!(
        tail, expected,
        "resume must replay only events after the cursor"
    );
    assert!(
        tail.iter().all(|(seq, _, _)| *seq > cutoff),
        "the consumed seq must not be re-sent"
    );
}

#[tokio::test]
async fn after_seq_query_also_resumes_exactly() {
    let dir = tempfile::tempdir().unwrap();
    let state = demo_state(dir.path());
    let event_log = state.event_log.clone();
    let app = build_router(state);
    let run_id = start_and_finish_run(&app, &event_log).await;

    let full = app
        .clone()
        .oneshot(events_request(&run_id, None, ""))
        .await
        .unwrap();
    let full = tokio::time::timeout(TEST_TIMEOUT, response_text(full))
        .await
        .unwrap();
    let all = sse_records(&full);
    let cutoff = all[0].0;

    let resumed = app
        .oneshot(events_request(
            &run_id,
            None,
            &format!("?after_seq={cutoff}"),
        ))
        .await
        .unwrap();
    let resumed = tokio::time::timeout(TEST_TIMEOUT, response_text(resumed))
        .await
        .unwrap();
    let tail = sse_records(&resumed);
    assert_eq!(
        tail.iter().map(|(seq, _, _)| *seq).collect::<Vec<_>>(),
        all.iter()
            .map(|(seq, _, _)| *seq)
            .filter(|seq| *seq > cutoff)
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn malformed_last_event_id_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(demo_state(dir.path()));

    let response = app
        .oneshot(events_request("any-run", Some("not-a-number"), ""))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let value = response_json(response).await;
    assert!(value["error"].as_str().unwrap().contains("cursor"));
}

#[tokio::test]
async fn root_serves_the_embedded_console() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(demo_state(dir.path()));

    let response = app.oneshot(get_request("/")).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        content_type.starts_with("text/html"),
        "content-type: {content_type}"
    );
    let body = response_text(response).await;
    for needle in [
        "<!doctype html>",
        "Zenforge Console",
        "/runs",
        "/events",
        "/approvals",
        "/jobs",
        "/goals",
        "/schedules",
        "/memories",
    ] {
        assert!(body.contains(needle), "console missing `{needle}`");
    }
}
