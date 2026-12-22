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
pub(crate) fn demo_state(dir: &Path) -> AppState {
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

/// `demo_state` with the desktop computer-use controller wired to `enabled`.
pub(crate) fn demo_state_with_computer_use(dir: &Path, enabled: bool) -> AppState {
    let controller = Arc::new(crate::computer_use::ComputerUseController::new(enabled));
    let legacy = Arc::clone(&controller);
    demo_state(dir)
        .with_computer_use(controller)
        .with_computer_vla(Arc::new(crate::computer_use::VlaRuntime::load(dir, legacy)))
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

#[tokio::test]
async fn memory_endpoints_scope_all_delete_and_dedupe() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let base = demo_state(dir.path());
    let memories = Arc::new(zf_memory::FileStore::new(dir.path().join("memories")));
    let runtime =
        crate::RuntimeConfigManager::new(crate::RuntimeConfig::new(&workspace), dir.path());
    let app = build_router(
        base.with_memories(Arc::clone(&memories))
            .with_runtime_config(runtime),
    );

    // One user memory and one project memory (scoped to the workspace) are
    // both returned by ?scope=all.
    let response = app
        .clone()
        .oneshot(post_json(
            "/memories",
            serde_json::json!({ "text": "Always run tests offline", "scope": "user" }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let user_created = response_json(response).await;
    let user_id = user_created["id"].as_str().unwrap().to_string();

    let response = app
        .clone()
        .oneshot(post_json(
            "/memories",
            serde_json::json!({
                "text": "Project uses rustls",
                "scope": "project",
                "project": workspace.to_string_lossy(),
                "tags": ["net"]
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);

    // Re-posting the same user text is an update, not a duplicate.
    let response = app
        .clone()
        .oneshot(post_json(
            "/memories",
            serde_json::json!({ "text": "always   run tests offline", "scope": "user" }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let dup = response_json(response).await;
    assert_eq!(dup["inserted"], false);
    assert_eq!(dup["id"], user_id.as_str());

    let response = app
        .clone()
        .oneshot(get_request("/memories?scope=all"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let all = response_json(response).await;
    let entries = all["memories"].as_array().unwrap();
    assert_eq!(entries.len(), 2, "{all}");
    let scopes: Vec<&str> = entries
        .iter()
        .map(|entry| entry["scope"].as_str().unwrap())
        .collect();
    assert!(
        scopes.contains(&"user") && scopes.contains(&"project"),
        "{scopes:?}"
    );

    // Delete removes the memory; deleting again reports 404.
    let del_request = Request::builder()
        .method("DELETE")
        .uri(format!("/memories/{user_id}"))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(del_request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let deleted = response_json(response).await;
    assert_eq!(deleted["deleted"], true);
    assert_eq!(deleted["id"], user_id.as_str());

    let del_again = Request::builder()
        .method("DELETE")
        .uri(format!("/memories/{user_id}"))
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(del_again).await.unwrap();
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

#[tokio::test]
async fn console_wires_pwa_manifest_device_token_and_pairing() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(demo_state(dir.path()));

    let response = app.oneshot(get_request("/")).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response_text(response).await;
    for needle in [
        "/manifest.webmanifest",
        "zf_device_token",
        "Pair Mobile Device",
    ] {
        assert!(body.contains(needle), "console missing `{needle}`");
    }
}

// ---- runtime model provider configuration --------------------------------

use crate::{ModelConfig, ModelConfigManager, ProviderKind};
use zf_model::SwappableModelClient;

use crate::{model_config, webui};

/// State whose runner calls `swappable`, with `/config/model` managed and the
/// configuration persisted under `data_dir`.
fn swappable_state(dir: &Path) -> (AppState, Arc<SwappableModelClient>) {
    std::fs::write(dir.join("hello.txt"), "hello from disk\n").unwrap();
    let swappable = Arc::new(SwappableModelClient::new(Arc::new(CyclingFakeModel::new(
        vec![CompletionResponse::text("fake answer")],
    ))));
    let event_log = Arc::new(JsonlEventLog::new(dir.join("sessions")));
    let runner = Runner::new(
        swappable.clone() as Arc<dyn ModelClient>,
        ToolRegistry::with_builtins(dir).unwrap(),
        event_log.clone(),
        Arc::new(MemoryCheckpointStore::default()),
        Config {
            max_steps: 8,
            workspace_root: dir.to_path_buf(),
        },
    );
    let manager = ModelConfigManager::new(Arc::clone(&swappable), ModelConfig::fake(), dir);
    let state = AppState::new(Arc::new(runner), event_log).with_model_config(manager);
    (state, swappable)
}

#[cfg(unix)]
fn bypass_proxy_for_loopback() {
    // SAFETY: tests in this binary may run on parallel threads and set the
    // same value; a concurrent identical `set_var` of a process-global is
    // exactly what `std::env::set_var` documents as unsound, so the socket is
    // exempted once here through an atomic guard instead of per test.
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        std::env::set_var("NO_PROXY", "127.0.0.1,localhost");
        std::env::set_var("no_proxy", "127.0.0.1,localhost");
    });
}

#[cfg(not(unix))]
fn bypass_proxy_for_loopback() {}

/// A loopback OpenAI-compatible server that answers every request with a
/// chat-completions document whose content is `reply`. Returns its base URL
/// and the number of requests handled so far.
async fn mock_openai(reply: &'static str) -> (String, Arc<std::sync::atomic::AtomicUsize>) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    bypass_proxy_for_loopback();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&hits);
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let mut buffer = vec![0u8; 8192];
            let _ = socket.read(&mut buffer).await;
            counter.fetch_add(1, Ordering::SeqCst);
            let body = format!(
                r#"{{"choices":[{{"message":{{"role":"assistant","content":"{reply}"}}}}]}}"#
            );
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });
    (format!("http://{address}"), hits)
}

fn config_request(body: serde_json::Value) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri("/config/model")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

#[tokio::test]
async fn get_config_model_never_leaks_the_api_key() {
    let dir = tempfile::tempdir().unwrap();
    let (state, _swappable) = swappable_state(dir.path());
    let app = build_router(state);

    let secret = "sk-super-secret-value";
    let response = app
        .clone()
        .oneshot(config_request(serde_json::json!({
            "provider": "openai",
            "base_url": "http://127.0.0.1:1",
            "model": "gpt-test",
            "api_key": secret,
        })))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK, "save must succeed");

    let response = app.oneshot(get_request("/config/model")).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let text = response_text(response).await;
    assert!(!text.contains(secret), "GET leaked the api key: {text}");
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["provider"], "openai");
    assert_eq!(value["api_key_set"], true);
    assert!(value.get("api_key").is_none());
}

#[tokio::test]
async fn post_config_switches_runs_to_a_new_provider() {
    let dir = tempfile::tempdir().unwrap();
    let (state, swappable) = swappable_state(dir.path());
    let event_log = state.event_log.clone();
    let (base_url, hits) = mock_openai("hello from the mock provider").await;

    let app = build_router(state);
    let response = app
        .clone()
        .oneshot(config_request(serde_json::json!({
            "provider": "opencode",
            "base_url": base_url,
            "model": "deepseek-v4.1-flash",
            "api_key": "public",
        })))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    // The swap reached the very client the runner holds.
    let response = swappable
        .complete(CompletionRequest::new(vec![zf_core::Message::user("hi")]))
        .await
        .unwrap();
    assert_eq!(response.content, "hello from the mock provider");

    // A real run also lands on the new provider.
    let response = app
        .clone()
        .oneshot(run_request("/runs?wait=true", "say hi"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = response_json(response).await;
    assert_eq!(value["content"], "hello from the mock provider");
    assert!(hits.load(std::sync::atomic::Ordering::SeqCst) >= 1);

    let run_id = RunId(value["run_id"].as_str().unwrap().to_string());
    let events = event_log.read_all(&run_id).await.unwrap();
    assert!(
        events
            .iter()
            .any(|record| record.event.type_name() == "run_completed")
    );
}

#[tokio::test]
async fn saved_config_is_reloaded_on_restart() {
    let dir = tempfile::tempdir().unwrap();
    let (state, _swappable) = swappable_state(dir.path());
    let app = build_router(state);
    let response = app
        .oneshot(config_request(serde_json::json!({
            "provider": "openai",
            "base_url": "http://example.invalid/v1",
            "model": "gpt-persisted",
            "api_key": "sk-persisted",
        })))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    // Permissions are owner-only on Unix.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.path().join(model_config::CONFIG_FILE);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "config file must be 0600");
    }

    // A fresh manager loads exactly what was saved.
    let loaded = ModelConfigManager::load(dir.path()).unwrap().unwrap();
    let restored_profile = loaded
        .profiles
        .iter()
        .find(|profile| profile.id == loaded.active_profile)
        .unwrap();
    assert_eq!(restored_profile.config.provider, ProviderKind::Openai);
    assert_eq!(
        restored_profile.config.base_url,
        "http://example.invalid/v1"
    );
    assert_eq!(restored_profile.config.model, "gpt-persisted");
    assert_eq!(restored_profile.config.api_key, "sk-persisted");

    // And a restarted server serves the restored configuration.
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
    let restored = ModelConfigManager::load(dir.path()).unwrap().unwrap();
    let restored_active = restored
        .profiles
        .iter()
        .find(|profile| profile.id == restored.active_profile)
        .unwrap()
        .config
        .clone();
    let manager = ModelConfigManager::from_stored(
        Arc::new(SwappableModelClient::new(
            restored_active.build_client().unwrap(),
        )),
        restored,
        dir.path(),
    );
    let app = build_router(AppState::new(Arc::new(runner), event_log).with_model_config(manager));
    let response = app.oneshot(get_request("/config/model")).await.unwrap();
    let value = response_json(response).await;
    assert_eq!(value["provider"], "openai");
    assert_eq!(value["model"], "gpt-persisted");
    assert_eq!(value["api_key_set"], true);
}

#[tokio::test]
async fn blank_api_key_keeps_the_persisted_key() {
    let dir = tempfile::tempdir().unwrap();
    let (state, _swappable) = swappable_state(dir.path());
    let app = build_router(state);
    let _ = app
        .clone()
        .oneshot(config_request(serde_json::json!({
            "provider": "openai",
            "base_url": "http://example.invalid/v1",
            "model": "gpt-1",
            "api_key": "sk-keep-me",
        })))
        .await
        .unwrap();
    let response = app
        .oneshot(config_request(serde_json::json!({
            "provider": "openai",
            "base_url": "http://example.invalid/v1",
            "model": "gpt-2",
            "api_key": "",
        })))
        .await
        .unwrap();
    let value = response_json(response).await;
    assert_eq!(value["model"], "gpt-2");
    assert_eq!(value["api_key_set"], true);

    let loaded = ModelConfigManager::load(dir.path()).unwrap().unwrap();
    let active = loaded
        .profiles
        .iter()
        .find(|profile| profile.id == loaded.active_profile)
        .unwrap();
    assert_eq!(active.config.api_key, "sk-keep-me");
}

#[tokio::test]
async fn unknown_provider_is_rejected_with_400() {
    let dir = tempfile::tempdir().unwrap();
    let (state, _swappable) = swappable_state(dir.path());
    let app = build_router(state);

    let response = app
        .oneshot(config_request(serde_json::json!({
            "provider": "ollama",
            "model": "llama",
        })))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn opencode_defaults_to_the_zen_endpoint_and_public_key() {
    let dir = tempfile::tempdir().unwrap();
    let manager = ModelConfigManager::new(
        Arc::new(SwappableModelClient::new(Arc::new(CyclingFakeModel::new(
            vec![CompletionResponse::text("x")],
        )))),
        ModelConfig::fake(),
        dir.path(),
    );

    let view = manager
        .apply(model_config::ModelConfigUpdate::legacy(
            "opencode", None, None, None,
        ))
        .await
        .unwrap();
    assert_eq!(view.active.provider, "opencode");
    assert_eq!(view.active.base_url, model_config::OPENCODE_BASE_URL);
    assert_eq!(view.active.model, model_config::OPENCODE_MODEL);
    assert!(view.active.api_key_set, "public fallback key must be set");
}

// ---- persisted session listing and history --------------------------------

use zf_store::SqliteStore;

/// State like [`demo_state`] but backed by a durable SQLite checkpoint store
/// under `dir`, so `/runs` and `/runs/{id}/history` see persisted sessions.
fn sqlite_session_state(dir: &Path) -> (AppState, Arc<SqliteStore>) {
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
    let checkpoints = Arc::new(SqliteStore::open(dir.join("zenforge.db")).unwrap());
    let runner = Runner::new(
        Arc::new(CyclingFakeModel::new(script)),
        ToolRegistry::with_builtins(dir).unwrap(),
        event_log.clone(),
        Arc::clone(&checkpoints) as Arc<dyn zf_store::CheckpointStore>,
        Config {
            max_steps: 8,
            workspace_root: dir.to_path_buf(),
        },
    );
    let state =
        AppState::new(Arc::new(runner), event_log).with_checkpoints(Arc::clone(&checkpoints) as _);
    (state, checkpoints)
}

/// Waits for `run_id` to be readable from `GET /runs` with `completed` status.
async fn wait_for_run_listed(app: &axum::Router, run_id: &str) -> serde_json::Value {
    tokio::time::timeout(TEST_TIMEOUT, async {
        loop {
            let response = app.clone().oneshot(get_request("/runs")).await.unwrap();
            let value = response_json(response).await;
            if let Some(entry) = value["runs"]
                .as_array()
                .unwrap()
                .iter()
                .find(|run| run["run_id"] == run_id)
                && entry["status"] == "completed"
            {
                return entry.clone();
            }
            tokio::time::sleep(POLL_STEP).await;
        }
    })
    .await
    .expect("run should appear as completed in GET /runs")
}

#[tokio::test]
async fn get_runs_lists_persisted_session_after_run_completes() {
    let dir = tempfile::tempdir().unwrap();
    let (state, _store) = sqlite_session_state(dir.path());
    let app = build_router(state);

    let response = app
        .clone()
        .oneshot(run_request("/runs?wait=true", "read hello.txt"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let run_id = response_json(response).await["run_id"]
        .as_str()
        .unwrap()
        .to_string();

    let entry = wait_for_run_listed(&app, &run_id).await;
    assert_eq!(entry["run_id"], run_id.as_str());
    assert_eq!(entry["title"], "read hello.txt");
    assert_eq!(entry["status"], "completed");
    assert_eq!(entry["turn_count"], 1);
    assert!(entry["seq"].as_u64().unwrap() > 0);
    let updated_at = entry["updated_at"]
        .as_str()
        .expect("updated_at must be an RFC3339 string");
    assert!(
        chrono::DateTime::parse_from_rfc3339(updated_at).is_ok(),
        "updated_at must parse as RFC3339: {updated_at}"
    );
}

#[tokio::test]
async fn get_run_history_includes_context_breakdown() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(structured_history_state(dir.path()));

    let response = app
        .clone()
        .oneshot(run_request("/runs?wait=true", "what is my lucky number?"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let run_id = response_json(response).await["run_id"]
        .as_str()
        .unwrap()
        .to_string();

    let response = app
        .oneshot(get_request(&format!("/runs/{run_id}/history")))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let history = response_json(response).await;

    let context = history
        .get("context")
        .expect("history must carry a context breakdown");
    assert_eq!(context["limit_tokens"], 1_000_000);
    let prompt = context["system_prompt_tokens"].as_u64().unwrap();
    assert!(
        prompt > 0,
        "system prompt tokens must be positive: {context}"
    );
    let tools = context["system_tools_tokens"].as_u64().unwrap();
    assert!(tools > 0, "system tools tokens must be positive: {context}");
    assert_eq!(context["skills_tokens"], 0);
    assert_eq!(context["skills_count"], 0);
    let messages = context["messages_tokens"].as_u64().unwrap();
    assert!(messages > 0, "messages tokens must be positive: {context}");
    let used = context["used_tokens"].as_u64().unwrap();
    assert_eq!(
        used,
        prompt + tools + messages,
        "used_tokens must sum: {context}"
    );
    let percent = context["percent"].as_f64().unwrap();
    let expected = (used as f64 / 1_000_000.0 * 100.0_f64).min(100.0);
    assert!((percent - expected).abs() < 1e-6, "{percent} vs {expected}");

    // The Anthropic provider advertises a 200k window.
    let dir = tempfile::tempdir().unwrap();
    let (state, _store) = sqlite_session_state(dir.path());
    let swappable = Arc::new(SwappableModelClient::new(Arc::new(CyclingFakeModel::new(
        vec![CompletionResponse::text("fake answer")],
    ))));
    let stored = crate::StoredConfig::from_legacy(ModelConfig {
        provider: ProviderKind::Anthropic,
        base_url: "https://api.anthropic.com".into(),
        model: "claude-test".into(),
        api_key: "sk-ant".into(),
        context_window: 200_000,
    });
    let anthropic_manager =
        ModelConfigManager::from_stored(Arc::clone(&swappable), stored, dir.path());
    let app = build_router(state.with_model_config(anthropic_manager));
    let response = app
        .clone()
        .oneshot(run_request("/runs?wait=true", "say hi"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let run_id = response_json(response).await["run_id"]
        .as_str()
        .unwrap()
        .to_string();
    let response = app
        .oneshot(get_request(&format!("/runs/{run_id}/history")))
        .await
        .unwrap();
    let history = response_json(response).await;
    assert_eq!(history["context"]["limit_tokens"], 200_000);
}

#[tokio::test]
async fn context_breakdown_scales_messages_tokens_to_persisted_usage() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("hello.txt"), "hello from disk\n").unwrap();
    let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
    let checkpoints = Arc::new(SqliteStore::open(dir.path().join("zenforge.db")).unwrap());
    let runner = Runner::new(
        Arc::new(CyclingFakeModel::new(vec![CompletionResponse::text("ok")])),
        ToolRegistry::with_builtins(dir.path()).unwrap(),
        event_log.clone(),
        Arc::clone(&checkpoints) as Arc<dyn zf_store::CheckpointStore>,
        Config {
            max_steps: 2,
            workspace_root: dir.path().to_path_buf(),
        },
    );
    let state = AppState::new(Arc::new(runner), event_log.clone())
        .with_checkpoints(Arc::clone(&checkpoints) as _);
    let app = build_router(state);

    let response = app
        .clone()
        .oneshot(run_request("/runs?wait=true", "say hi"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let run_id = response_json(response).await["run_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Append a ModelResponse with large provider usage (exceeding the tiny
    // heuristic total) to the event log.
    let id = RunId(run_id.clone());
    let events = event_log.read_all(&id).await.unwrap();
    let next_seq = events.iter().map(|record| record.seq).max().unwrap_or(0) + 1;
    event_log
        .append(
            &id,
            &EventRecord::new(
                next_seq,
                Event::ModelResponse {
                    content: "ok".into(),
                    tool_calls: vec![],
                    usage: Some(zf_core::TokenUsage::new(6000, 10, 0)),
                },
            ),
        )
        .await
        .unwrap();

    let history = response_json(
        app.oneshot(get_request(&format!("/runs/{run_id}/history")))
            .await
            .unwrap(),
    )
    .await;
    let context = &history["context"];
    assert!(
        context["used_tokens"].as_u64().unwrap() >= 6000,
        "used_tokens should reflect real provider usage: {context}"
    );
    let parts = context["messages_tokens"].as_u64().unwrap()
        + context["system_prompt_tokens"].as_u64().unwrap()
        + context["system_tools_tokens"].as_u64().unwrap()
        + context["skills_tokens"].as_u64().unwrap();
    assert_eq!(
        context["used_tokens"].as_u64().unwrap(),
        parts,
        "used_tokens must equal the sum of the parts: {context}"
    );
}

/// Builds state whose scripted model answers with long replies so a multi-turn
/// conversation is large enough for manual compaction to genuinely shrink.
fn long_history_state(dir: &Path) -> AppState {
    std::fs::write(dir.join("hello.txt"), "hello from disk\n").unwrap();
    let paragraph = "This is a detailed explanation of the conversation so far with enough words to make the message meaningfully large. ".repeat(12);
    let script = vec![
        CompletionResponse::with_tool_calls(
            paragraph.clone(),
            vec![ToolCall {
                call_id: "call-1".into(),
                name: "read_file".into(),
                args: serde_json::json!({ "path": "hello.txt" }),
            }],
        )
        .with_usage(zf_core::TokenUsage::new(400, 120, 0)),
        CompletionResponse::text(format!("{paragraph}\n{paragraph}"))
            .with_usage(zf_core::TokenUsage::new(500, 200, 0)),
        CompletionResponse::text(format!("{paragraph}\n{paragraph}"))
            .with_usage(zf_core::TokenUsage::new(600, 200, 0)),
        CompletionResponse::text(format!("{paragraph}\n{paragraph}"))
            .with_usage(zf_core::TokenUsage::new(700, 200, 0)),
    ];
    let event_log = Arc::new(JsonlEventLog::new(dir.join("sessions")));
    let checkpoints = Arc::new(SqliteStore::open(dir.join("zenforge.db")).unwrap());
    let runner = Runner::new(
        Arc::new(CyclingFakeModel::new(script)),
        ToolRegistry::with_builtins(dir).unwrap(),
        event_log.clone(),
        Arc::clone(&checkpoints) as Arc<dyn zf_store::CheckpointStore>,
        Config {
            max_steps: 8,
            workspace_root: dir.to_path_buf(),
        },
    );
    AppState::new(Arc::new(runner), event_log).with_checkpoints(Arc::clone(&checkpoints) as _)
}

#[tokio::test]
async fn compact_endpoint_reduces_messages_and_tokens() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(long_history_state(dir.path()));

    let response = app
        .clone()
        .oneshot(run_request(
            "/runs?wait=true",
            "explain the repository layout",
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let run_id = response_json(response).await["run_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Add two more turns so there are at least 4 non-system messages and an
    // earlier range worth summarizing.
    for prompt in ["first follow up question", "second follow up question"] {
        let response = app
            .clone()
            .oneshot(run_request(
                &format!("/runs/{run_id}/messages?wait=true"),
                prompt,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    let history_before = response_json(
        app.clone()
            .oneshot(get_request(&format!("/runs/{run_id}/history")))
            .await
            .unwrap(),
    )
    .await;
    let messages_before = history_before["messages"].as_array().unwrap().len();
    let used_before = history_before["context"]["used_tokens"].as_u64().unwrap();

    let response = app
        .clone()
        .oneshot(post_json(
            &format!("/runs/{run_id}/compact"),
            serde_json::json!({}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let result = response_json(response).await;
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(result["compacted"], true, "{result}");
    let before = result["before_tokens"].as_u64().unwrap();
    let after = result["after_tokens"].as_u64().unwrap();
    assert!(after < before, "compaction must reduce tokens: {result}");
    assert_eq!(
        result["saved_tokens"].as_u64().unwrap(),
        before - after,
        "{result}"
    );
    let preview = result["summary_preview"].as_str().unwrap();
    assert!(
        !preview.trim().is_empty(),
        "summary preview must be present: {result}"
    );
    let context = result["context"]
        .as_object()
        .expect("compaction must report the refreshed context");
    assert_eq!(context["used_tokens"].as_u64().unwrap(), after);

    let history_after = response_json(
        app.oneshot(get_request(&format!("/runs/{run_id}/history")))
            .await
            .unwrap(),
    )
    .await;
    let messages_after = history_after["messages"].as_array().unwrap().len();
    assert!(
        messages_after < messages_before,
        "compaction must reduce the message count: {messages_before} -> {messages_after}"
    );
    let used_after = history_after["context"]["used_tokens"].as_u64().unwrap();
    assert!(used_after < used_before, "{used_after} vs {used_before}");
}

#[tokio::test]
async fn compact_endpoint_reports_already_compact_for_short_history() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(structured_history_state(dir.path()));

    // Unknown run answers 404.
    let response = app
        .clone()
        .oneshot(post_json(
            "/runs/does-not-exist/compact",
            serde_json::json!({}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let response = app
        .clone()
        .oneshot(run_request("/runs?wait=true", "what is my lucky number?"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let run_id = response_json(response).await["run_id"]
        .as_str()
        .unwrap()
        .to_string();

    let response = app
        .oneshot(post_json(
            &format!("/runs/{run_id}/compact"),
            serde_json::json!({}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let result = response_json(response).await;
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(result["compacted"], false, "{result}");
    assert_eq!(result["message"], "Context is already compact.");
    assert_eq!(result["saved_tokens"], 0);
    assert_eq!(result["before_tokens"], result["after_tokens"]);
}

#[tokio::test]
async fn get_runs_merges_in_memory_runs_before_any_checkpoint() {
    // A run created but never checkpointed (memory store default) still shows
    // up through the in-memory registry merge.
    let dir = tempfile::tempdir().unwrap();
    let base = demo_state(dir.path());
    let event_log = base.event_log.clone();
    let app = build_router(base);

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

    // Wait for the run to finish writing its log.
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
    .expect("run finishes");

    let response = app.oneshot(get_request("/runs")).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = response_json(response).await;
    let found = value["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|run| run["run_id"] == run_id.as_str())
        .cloned();
    assert!(found.is_some(), "in-memory run must be listed: {value}");
}

#[tokio::test]
async fn get_run_history_returns_multi_turn_transcript_and_last_seq() {
    let dir = tempfile::tempdir().unwrap();
    let (state, _store) = sqlite_session_state(dir.path());
    let app = build_router(state);

    // First turn.
    let response = app
        .clone()
        .oneshot(run_request("/runs?wait=true", "read hello.txt"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let run_id = response_json(response).await["run_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Continue the conversation with a second user message.
    let response = app
        .clone()
        .oneshot(run_request(
            &format!("/runs/{run_id}/messages?wait=true"),
            "follow up",
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let response = app
        .clone()
        .oneshot(get_request(&format!("/runs/{run_id}/history")))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let history = response_json(response).await;
    assert_eq!(history["run_id"], run_id.as_str());
    assert_eq!(history["title"], "read hello.txt");
    assert_eq!(history["turn_count"], 2);
    assert!(history["last_seq"].as_u64().unwrap() > 0, "{history}");

    let messages = history["messages"].as_array().unwrap();
    let users: Vec<&str> = messages
        .iter()
        .filter(|m| m["role"] == "user")
        .map(|m| m["content"].as_str().unwrap())
        .collect();
    assert_eq!(users, vec!["read hello.txt", "follow up"]);
    let assistants = messages.iter().filter(|m| m["role"] == "assistant").count();
    assert!(assistants >= 2, "expected assistant replies: {messages:?}");
}

#[tokio::test]
async fn get_run_history_is_404_for_unknown_run() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(demo_state(dir.path()));

    let response = app
        .oneshot(get_request("/runs/does-not-exist/history"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn orphaned_non_terminal_checkpoint_reports_interrupted() {
    use zf_core::Message;
    use zf_store::{Checkpoint, CheckpointState, CheckpointStore};

    let dir = tempfile::tempdir().unwrap();
    let (state, store) = sqlite_session_state(dir.path());
    let run_id = RunId::new();
    // A checkpoint left in `ModelTurn` by a server process that is gone: the
    // in-memory run table of this fresh state has no entry for it.
    store
        .save(&Checkpoint {
            run_id: run_id.clone(),
            seq: 3,
            state: CheckpointState::ModelTurn,
            messages: vec![Message::user("still there?")],
        })
        .await
        .unwrap();
    assert!(state.run_status(&run_id.0).is_none());

    let app = build_router(state);

    let response = app.clone().oneshot(get_request("/runs")).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let listed = response_json(response).await;
    let entry = listed["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|run| run["run_id"] == run_id.0.as_str())
        .cloned()
        .expect("persisted checkpoint must be listed");
    assert_eq!(entry["status"], "interrupted", "{listed}");

    let response = app
        .oneshot(get_request(&format!("/runs/{}/history", run_id.0)))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let history = response_json(response).await;
    assert_eq!(history["status"], "interrupted", "{history}");
}

/// Builds state whose scripted model produces one turn with intermediate
/// narration + tool call + final answer, each with reported token usage.
fn structured_history_state(dir: &Path) -> AppState {
    std::fs::write(dir.join("hello.txt"), "hello from disk\n").unwrap();
    let script = vec![
        CompletionResponse::with_tool_calls(
            "Your lucky number is 42.",
            vec![ToolCall {
                call_id: "call-1".into(),
                name: "read_file".into(),
                args: serde_json::json!({ "path": "hello.txt" }),
            }],
        )
        .with_usage(zf_core::TokenUsage::new(100, 20, 0)),
        CompletionResponse::text("Your lucky number is 42. I've saved that to memory.")
            .with_usage(zf_core::TokenUsage::new(150, 30, 0)),
    ];
    let event_log = Arc::new(JsonlEventLog::new(dir.join("sessions")));
    let checkpoints = Arc::new(SqliteStore::open(dir.join("zenforge.db")).unwrap());
    let runner = Runner::new(
        Arc::new(CyclingFakeModel::new(script)),
        ToolRegistry::with_builtins(dir).unwrap(),
        event_log.clone(),
        Arc::clone(&checkpoints) as Arc<dyn zf_store::CheckpointStore>,
        Config {
            max_steps: 8,
            workspace_root: dir.to_path_buf(),
        },
    );
    AppState::new(Arc::new(runner), event_log).with_checkpoints(Arc::clone(&checkpoints) as _)
}

#[tokio::test]
async fn get_run_history_groups_tool_steps_and_keeps_one_final_answer_per_turn() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(structured_history_state(dir.path()));

    let response = app
        .clone()
        .oneshot(run_request("/runs?wait=true", "what is my lucky number?"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let run_id = response_json(response).await["run_id"]
        .as_str()
        .unwrap()
        .to_string();

    let response = app
        .oneshot(get_request(&format!("/runs/{run_id}/history")))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let history = response_json(response).await;

    // One turn, consisting of one tool step with preamble + output, and ONLY
    // the final assistant reply as the answer.
    let turns = history["turns"].as_array().expect("turns array");
    assert_eq!(turns.len(), 1, "expected one turn: {history}");
    let turn = &turns[0];
    assert_eq!(turn["user"], "what is my lucky number?");
    assert_eq!(
        turn["answer"],
        "Your lucky number is 42. I've saved that to memory."
    );
    let steps = turn["steps"].as_array().expect("steps array");
    assert_eq!(steps.len(), 1, "expected one tool step: {turn}");
    assert_eq!(steps[0]["name"], "read_file");
    assert_eq!(steps[0]["preamble"], "Your lucky number is 42.");
    assert!(
        steps[0]["output"]
            .as_str()
            .unwrap()
            .contains("hello from disk"),
        "tool output missing: {turn}"
    );
    assert_eq!(steps[0]["is_error"], false);

    // Usage aggregates provider token usage from the event log.
    assert_eq!(history["usage"]["input_tokens"], 250);
    assert_eq!(history["usage"]["output_tokens"], 50);
    assert_eq!(history["usage"]["total_tokens"], 300);

    // Legacy `messages` never duplicates the assistant reply.
    let messages = history["messages"].as_array().unwrap();
    let assistants: Vec<&str> = messages
        .iter()
        .filter(|m| m["role"] == "assistant")
        .map(|m| m["content"].as_str().unwrap())
        .collect();
    assert_eq!(
        assistants,
        vec!["Your lucky number is 42. I've saved that to memory."],
        "intermediate assistant message must not appear: {messages:?}"
    );
}

#[tokio::test]
async fn get_run_history_attaches_persisted_thinking_per_turn() {
    let dir = tempfile::tempdir().unwrap();
    let state = structured_history_state(dir.path());
    let event_log = state.event_log.clone();
    let app = build_router(state);

    let response = app
        .clone()
        .oneshot(run_request("/runs?wait=true", "what is my lucky number?"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let run_id = response_json(response).await["run_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Append a reasoning delta after the turn's events, as a streamed run
    // would have recorded it during the turn.
    let id = RunId(run_id.clone());
    let events = event_log.read_all(&id).await.unwrap();
    let next_seq = events.iter().map(|record| record.seq).max().unwrap_or(0) + 1;
    event_log
        .append(
            &id,
            &EventRecord::new(
                next_seq,
                Event::ReasoningDelta {
                    content: "Think it through.".into(),
                },
            ),
        )
        .await
        .unwrap();

    let response = app
        .oneshot(get_request(&format!("/runs/{run_id}/history")))
        .await
        .unwrap();
    let history = response_json(response).await;
    assert_eq!(
        history["turns"][0]["thinking"], "Think it through.",
        "thinking should come from events.jsonl: {history}"
    );
}

#[test]
fn insights_split_thinking_by_turn_and_sum_usage() {
    use crate::sessions::{HistoryUsage, insights_for_tests};
    let records = vec![
        EventRecord::new(
            0,
            Event::RunStarted {
                run_id: RunId::new(),
                prompt: "one".into(),
            },
        ),
        EventRecord::new(
            1,
            Event::ReasoningDelta {
                content: "a".into(),
            },
        ),
        EventRecord::new(
            2,
            Event::ReasoningDelta {
                content: "b".into(),
            },
        ),
        EventRecord::new(
            3,
            Event::ModelResponse {
                content: "x".into(),
                tool_calls: vec![],
                usage: Some(zf_core::TokenUsage::new(10, 2, 0)),
            },
        ),
        EventRecord::new(
            4,
            Event::RunResumed {
                run_id: RunId::new(),
                from_seq: 3,
            },
        ),
        EventRecord::new(
            5,
            Event::ReasoningDelta {
                content: "c".into(),
            },
        ),
        EventRecord::new(
            6,
            Event::ModelResponse {
                content: "y".into(),
                tool_calls: vec![],
                usage: Some(zf_core::TokenUsage::new(20, 3, 0)),
            },
        ),
    ];
    let (thinking, usage): (Vec<String>, HistoryUsage) = insights_for_tests(&records);
    assert_eq!(thinking, vec!["ab".to_string(), "c".to_string()]);
    assert_eq!(
        usage,
        HistoryUsage {
            input_tokens: 30,
            output_tokens: 5,
            total_tokens: 35,
        }
    );
}

// ---- multi-profile model configuration -----------------------------------

fn profile_request(body: serde_json::Value) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri("/config/model")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

#[tokio::test]
async fn config_model_supports_multiple_profiles_and_switching() {
    let dir = tempfile::tempdir().unwrap();
    let (state, _swappable) = swappable_state(dir.path());
    let app = build_router(state);

    // Seed two profiles and activate the openai one.
    let response = app
        .clone()
        .oneshot(profile_request(serde_json::json!({
            "profiles": [
                { "id": "p-openai", "name": "OpenAI", "provider": "openai",
                  "base_url": "http://example.invalid/v1", "model": "gpt-a", "api_key": "sk-a" },
                { "id": "p-fake", "name": "Fake", "provider": "fake",
                  "base_url": "", "model": "fake" }
            ],
            "active_profile": "p-openai",
            "reasoning_effort": "high"
        })))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let doc = response_json(response).await;
    assert_eq!(doc["active_profile"], "p-openai");
    assert_eq!(doc["provider"], "openai");
    assert_eq!(doc["profiles"].as_array().unwrap().len(), 2);
    assert_eq!(doc["reasoning_effort"], "high");
    // Keys never leak through the document.
    let text = doc.to_string();
    assert!(!text.contains("sk-a"), "api key leaked: {text}");
    assert_eq!(doc["profiles"][0]["api_key_set"], true);

    // Switch active profile with a bare active_profile request.
    let response = app
        .clone()
        .oneshot(profile_request(
            serde_json::json!({ "active_profile": "p-fake" }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let doc = response_json(response).await;
    assert_eq!(doc["active_profile"], "p-fake");
    assert_eq!(doc["provider"], "fake");

    let response = app.oneshot(get_request("/config/model")).await.unwrap();
    let doc = response_json(response).await;
    assert_eq!(doc["active_profile"], "p-fake");
    assert_eq!(doc["profiles"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn config_model_rejects_unknown_active_profile_switch() {
    let dir = tempfile::tempdir().unwrap();
    let (state, _swappable) = swappable_state(dir.path());
    let app = build_router(state);

    let response = app
        .oneshot(profile_request(
            serde_json::json!({ "active_profile": "ghost" }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn config_model_context_window_defaults_and_persists_per_profile() {
    let dir = tempfile::tempdir().unwrap();
    let (state, _swappable) = swappable_state(dir.path());
    let app = build_router(state);

    // A fresh document defaults every profile to the 1M window.
    let response = app
        .clone()
        .oneshot(get_request("/config/model"))
        .await
        .unwrap();
    let value = response_json(response).await;
    assert_eq!(value["context_window"], 1_000_000);
    assert_eq!(value["profiles"][0]["context_window"], 1_000_000);

    // Saving profiles persists a custom `context_window` per profile.
    let response = app
        .oneshot(profile_request(serde_json::json!({
            "profiles": [
                {
                    "id": "p-small",
                    "provider": "openai",
                    "base_url": "http://example.invalid/v1",
                    "model": "gpt-small",
                    "api_key": "sk-small",
                    "context_window": 200_000,
                },
                {
                    "id": "p-big",
                    "provider": "openai",
                    "base_url": "http://example.invalid/v1",
                    "model": "gpt-big",
                    "api_key": "sk-big",
                    "context_window": 1_000_000,
                }
            ],
            "active_profile": "p-small",
        })))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = response_json(response).await;
    assert_eq!(value["context_window"], 200_000);
    assert_eq!(value["profiles"][0]["context_window"], 200_000);
    assert_eq!(value["profiles"][1]["context_window"], 1_000_000);

    let loaded = ModelConfigManager::load(dir.path()).unwrap().unwrap();
    let small = loaded
        .profiles
        .iter()
        .find(|profile| profile.id == "p-small")
        .unwrap();
    assert_eq!(small.config.context_window, 200_000);
    let big = loaded
        .profiles
        .iter()
        .find(|profile| profile.id == "p-big")
        .unwrap();
    assert_eq!(big.config.context_window, 1_000_000);
}

#[tokio::test]
async fn config_model_reasoning_effort_persists() {
    let dir = tempfile::tempdir().unwrap();
    let (state, _swappable) = swappable_state(dir.path());
    let app = build_router(state);

    let response = app
        .clone()
        .oneshot(profile_request(
            serde_json::json!({ "reasoning_effort": "medium" }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response_json(response).await["reasoning_effort"], "medium");

    let loaded = ModelConfigManager::load(dir.path()).unwrap().unwrap();
    assert_eq!(loaded.reasoning_effort, crate::ReasoningEffort::Medium);

    // Unknown effort strings are ignored (effort stays unchanged).
    let response = app
        .oneshot(profile_request(
            serde_json::json!({ "reasoning_effort": "galaxy" }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response_json(response).await["reasoning_effort"], "medium");
}

#[tokio::test]
async fn config_model_test_probes_active_profile() {
    let dir = tempfile::tempdir().unwrap();
    let (state, _swappable) = swappable_state(dir.path());
    let app = build_router(state);

    // The default fake provider answers without network.
    let response = app
        .oneshot(post_json("/config/model/test", serde_json::json!({})))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = response_json(response).await;
    assert_eq!(value["ok"], true);
    assert!(value["reply"].as_str().unwrap().contains("fake provider"));
}

#[tokio::test]
async fn config_model_test_reports_probe_failure_as_not_ok() {
    let dir = tempfile::tempdir().unwrap();
    let (state, _swappable) = swappable_state(dir.path());
    let app = build_router(state);

    // An openai profile pointing at a closed port fails the probe cleanly.
    let response = app
        .oneshot(post_json(
            "/config/model/test",
            serde_json::json!({
                "provider": "openai",
                "base_url": "http://127.0.0.1:1/v1",
                "model": "gpt-x",
                "api_key": "sk-x"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = response_json(response).await;
    assert_eq!(value["ok"], false);
    assert!(value["error"].is_string(), "{value}");
}

#[tokio::test]
async fn config_model_test_404_without_manager() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(demo_state(dir.path()));

    let response = app
        .oneshot(post_json("/config/model/test", serde_json::json!({})))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

// ---- runtime workspace / sandbox configuration ---------------------------

fn runtime_state(dir: &Path) -> AppState {
    let base = demo_state(dir);
    let manager = crate::RuntimeConfigManager::new(crate::RuntimeConfig::new(dir), dir);
    base.with_runtime_config(manager)
}

#[tokio::test]
async fn runtime_config_get_and_post_persists_and_validates() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let app = build_router(runtime_state(dir.path()));

    let response = app
        .clone()
        .oneshot(get_request("/config/runtime"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let initial = response_json(response).await;
    assert_eq!(initial["sandbox_mode"], "workspace_write");
    assert_eq!(initial["approval_mode"], "ask");

    // Valid update persists to runtime-config.json.
    let response = app
        .clone()
        .oneshot(post_json(
            "/config/runtime",
            serde_json::json!({
                "workspace_root": workspace.to_string_lossy(),
                "sandbox_mode": "read_only",
                "approval_mode": "deny_all"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let updated = response_json(response).await;
    assert_eq!(updated["sandbox_mode"], "read_only");
    assert_eq!(updated["approval_mode"], "deny_all");
    assert_eq!(
        updated["workspace_root"],
        workspace.to_string_lossy().as_ref()
    );

    let saved = crate::RuntimeConfigManager::load(dir.path())
        .unwrap()
        .expect("runtime config persisted");
    assert_eq!(saved.sandbox_mode, crate::SandboxMode::ReadOnly);
    assert_eq!(saved.approval_mode, crate::ApprovalMode::DenyAll);
    assert_eq!(saved.workspace_root, workspace.to_string_lossy());

    // Non-existent workspace is rejected with 400 and does not overwrite.
    let response = app
        .clone()
        .oneshot(post_json(
            "/config/runtime",
            serde_json::json!({ "workspace_root": "/definitely/not/a/directory/xyz" }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    // Unknown mode strings are rejected.
    let response = app
        .clone()
        .oneshot(post_json(
            "/config/runtime",
            serde_json::json!({ "sandbox_mode": "yolo" }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let response = app
        .oneshot(post_json(
            "/config/runtime",
            serde_json::json!({ "approval_mode": "perhaps" }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn runtime_config_memory_policy_defaults_updates_and_validates() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(runtime_state(dir.path()));

    let initial = response_json(
        app.clone()
            .oneshot(get_request("/config/runtime"))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(initial["memory_policy"], "explicit_only");

    let response = app
        .clone()
        .oneshot(post_json(
            "/config/runtime",
            serde_json::json!({ "memory_policy": "auto" }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response_json(response).await["memory_policy"], "auto");

    let saved = crate::RuntimeConfigManager::load(dir.path())
        .unwrap()
        .expect("runtime config persisted");
    assert_eq!(saved.memory_policy, crate::MemoryPolicy::Auto);

    // Unknown memory policy values are rejected without overwriting.
    let response = app
        .oneshot(post_json(
            "/config/runtime",
            serde_json::json!({ "memory_policy": "always" }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let still = crate::RuntimeConfigManager::load(dir.path())
        .unwrap()
        .unwrap();
    assert_eq!(still.memory_policy, crate::MemoryPolicy::Auto);
}

#[tokio::test]
async fn runtime_config_404_without_manager() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(demo_state(dir.path()));

    let response = app
        .clone()
        .oneshot(get_request("/config/runtime"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let response = app
        .oneshot(post_json("/config/runtime", serde_json::json!({})))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[test]
fn webui_includes_the_settings_and_session_controls() {
    let html = webui::INDEX_HTML;
    for needle in [
        "Settings",
        "/config/model",
        "/config/model/test",
        "/config/runtime",
        "/runs",
        "/history",
        "opencode",
        "OpenCode Zen",
        "Workspace &amp; Sandbox",
        "reasoningSelect",
        "tokenPill",
        "workspaceMode",
    ] {
        assert!(html.contains(needle), "webui missing `{needle}`");
    }
}

#[test]
fn webui_groups_sessions_by_workspace_and_renders_the_turn_rail() {
    let html = webui::INDEX_HTML;
    for needle in [
        // Workspace-grouped session sidebar.
        "class=\"ws-group",
        "ws-head",
        "ws-name",
        "ws-count",
        "groupRunsByWorkspace",
        "collapsedWorkspaces",
        // Clickable turn-rail dots with scroll tracking.
        "class=\"turn-rail\"",
        "turnRailInner",
        "renderTurnRail",
        "jumpToTurn",
        "scrollIntoView",
        "trackActiveTurn",
        "data-turn-idx",
        // Breadcrumb workspace name.
        "crumbWorkspace",
    ] {
        assert!(html.contains(needle), "webui missing `{needle}`");
    }
    // The rail's jump uses scrollIntoView so a dot click lands on that turn.
    let jump = html
        .split("function jumpToTurn")
        .nth(1)
        .expect("jumpToTurn is defined");
    assert!(
        jump.contains("scrollIntoView"),
        "jumpToTurn must scrollIntoView"
    );
}

#[test]
fn webui_wires_teams_artifacts_and_desktop_panels() {
    let html = webui::INDEX_HTML;
    for needle in [
        "data-tab=\"teams\"",
        "data-tab=\"artifacts\"",
        "data-tab=\"desktop\"",
        "/teams/run",
        "/computer/screenshot",
        "artifactLightbox",
        "artifactUrl",
    ] {
        assert!(html.contains(needle), "webui missing `{needle}`");
    }
}

// ---- workspace binding on sessions --------------------------------------
/// State like [`sqlite_session_state`] whose runs are bound to `workspace`,
/// with the bindings and runtime config persisted under `dir`.
fn workspace_session_state(
    dir: &Path,
    workspace: &Path,
) -> (
    AppState,
    Arc<SqliteStore>,
    crate::sessions::SessionMetaStore,
) {
    let (state, store) = sqlite_session_state(dir);
    let runtime = crate::RuntimeConfigManager::new(crate::RuntimeConfig::new(workspace), dir);
    let meta = crate::sessions::SessionMetaStore::open(dir).unwrap();
    (
        state
            .with_runtime_config(runtime)
            .with_session_meta(meta.clone()),
        store,
        meta,
    )
}

#[tokio::test]
async fn get_runs_reports_the_workspace_each_session_was_created_in() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("zenforge-rs");
    std::fs::create_dir_all(&workspace).unwrap();
    let (state, _store, meta) = workspace_session_state(dir.path(), &workspace);
    let app = build_router(state);

    // A completed run records its binding.
    let response = app
        .clone()
        .oneshot(run_request("/runs?wait=true", "read hello.txt"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let run_id = response_json(response).await["run_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Move the runtime workspace away; the binding must not follow it.
    let other = dir.path().join("elsewhere");
    std::fs::create_dir_all(&other).unwrap();
    let response = app
        .clone()
        .oneshot(post_json(
            "/config/runtime",
            serde_json::json!({ "workspace_root": other.to_string_lossy() }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let origin = workspace.to_string_lossy().into_owned();
    let listed = wait_for_run_listed(&app, &run_id).await;
    assert_eq!(listed["workspace"], origin.as_str(), "{listed}");
    assert_eq!(listed["workspace_name"], "zenforge-rs");

    let response = app
        .oneshot(get_request(&format!("/runs/{run_id}/history")))
        .await
        .unwrap();
    let history = response_json(response).await;
    assert_eq!(history["workspace"], origin.as_str());
    assert_eq!(history["workspace_name"], "zenforge-rs");

    // The binding is durable, not just this process's memory.
    let reopened = crate::sessions::SessionMetaStore::open(dir.path()).unwrap();
    assert_eq!(
        reopened.workspace_of(&run_id).as_deref(),
        Some(origin.as_str())
    );
    assert_eq!(meta.workspace_of(&run_id).as_deref(), Some(origin.as_str()));
}

#[tokio::test]
async fn continuing_a_session_keeps_one_run_row_and_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("zenforge-rs");
    std::fs::create_dir_all(&workspace).unwrap();
    let (state, _store, _meta) = workspace_session_state(dir.path(), &workspace);
    let app = build_router(state);

    let response = app
        .clone()
        .oneshot(run_request("/runs?wait=true", "read hello.txt"))
        .await
        .unwrap();
    let run_id = response_json(response).await["run_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Several follow-up messages land on the same run_id.
    for prompt in ["first follow up", "second follow up"] {
        let response = app
            .clone()
            .oneshot(run_request(
                &format!("/runs/{run_id}/messages?wait=true"),
                prompt,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response_json(response).await["run_id"], run_id.as_str());
    }

    let response = app.clone().oneshot(get_request("/runs")).await.unwrap();
    let value = response_json(response).await;
    let rows: Vec<&serde_json::Value> = value["runs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|run| run["run_id"] == run_id.as_str())
        .collect();
    assert_eq!(
        rows.len(),
        1,
        "continuations must not add sidebar rows: {value}"
    );
    assert_eq!(rows[0]["turn_count"], 3);
    assert_eq!(rows[0]["workspace_name"], "zenforge-rs");

    // An in-memory (never checkpointed) run also keeps one row per session.
    let live = build_router(workspace_session_state(dir.path(), &workspace).0);
    let response = live
        .clone()
        .oneshot(run_request("/runs", "read hello.txt"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let live_id = response_json(response).await["run_id"]
        .as_str()
        .unwrap()
        .to_string();
    let response = live
        .clone()
        .oneshot(run_request(&format!("/runs/{live_id}/messages"), "more"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    assert_eq!(response_json(response).await["run_id"], live_id.as_str());
    let response = live.oneshot(get_request("/runs")).await.unwrap();
    let value = response_json(response).await;
    let count = value["runs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|run| run["run_id"] == live_id.as_str())
        .count();
    assert_eq!(count, 1, "in-memory session must keep one row: {value}");
}

// ---- web retrieval configuration -----------------------------------------

fn web_config_state(dir: &Path) -> AppState {
    let base = demo_state(dir);
    let manager = crate::WebConfigManager::load(dir).unwrap();
    base.with_web_config(manager)
}

#[tokio::test]
async fn web_config_404_without_manager() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(demo_state(dir.path()));

    let response = app
        .clone()
        .oneshot(get_request("/config/web"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let response = app
        .clone()
        .oneshot(post_json("/config/web", serde_json::json!({})))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let response = app
        .oneshot(post_json("/config/web/test", serde_json::json!({})))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn web_config_get_and_post_persist_without_leaking_keys() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(web_config_state(dir.path()));

    // Initial GET exposes defaults and never any secret field.
    let response = app
        .clone()
        .oneshot(get_request("/config/web"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let initial = response_json(response).await;
    assert_eq!(initial["searxng_url"], "");
    assert_eq!(initial["jina_fallback"], false);
    assert_eq!(initial["rrf_merge"], false);
    assert_eq!(initial["exa_api_key_set"], false);
    assert_eq!(initial["tavily_api_key_set"], false);
    assert_eq!(initial["brave_api_key_set"], false);
    assert_eq!(initial["firecrawl_url"], "");

    // POST persists settings and secrets.
    let response = app
        .clone()
        .oneshot(post_json(
            "/config/web",
            serde_json::json!({
                "searxng_url": "https://searx.example",
                "jina_fallback": true,
                "rrf_merge": true,
                "exa_api_key": "exa-secret",
                "tavily_api_key": "tvly-secret",
                "brave_api_key": "brave-secret",
                "firecrawl_url": "http://127.0.0.1:3002/"
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let text = response_text(response).await;
    for secret in ["exa-secret", "tvly-secret", "brave-secret"] {
        assert!(
            !text.contains(secret),
            "POST response leaked {secret}: {text}"
        );
    }
    let updated: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(updated["searxng_url"], "https://searx.example");
    assert_eq!(updated["jina_fallback"], true);
    assert_eq!(updated["rrf_merge"], true);
    assert_eq!(updated["exa_api_key_set"], true);
    assert_eq!(updated["tavily_api_key_set"], true);
    assert_eq!(updated["brave_api_key_set"], true);
    assert_eq!(updated["firecrawl_url"], "http://127.0.0.1:3002");

    // GET never returns any secret value.
    let response = app
        .clone()
        .oneshot(get_request("/config/web"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let get_text = response_text(response).await;
    for secret in ["exa-secret", "tvly-secret", "brave-secret"] {
        assert!(
            !get_text.contains(secret),
            "GET leaked {secret}: {get_text}"
        );
    }

    // Persisted file survives a reload and is owner-only (0600 on Unix).
    let file = dir.path().join(crate::web_config::WEB_CONFIG_FILE);
    assert!(file.exists(), "web-config.json must be written");
    let saved = zf_web::WebConfig::load(dir.path()).unwrap();
    assert_eq!(saved.searxng_url, "https://searx.example");
    assert_eq!(saved.exa_api_key, "exa-secret");
    assert!(saved.jina_fallback && saved.rrf_merge);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "web-config.json must be 0600");
    }

    // Invalid SearXNG URL is rejected with 400 and does not overwrite.
    let response = app
        .oneshot(post_json(
            "/config/web",
            serde_json::json!({ "searxng_url": "ftp://not-valid" }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let reloaded = zf_web::WebConfig::load(dir.path()).unwrap();
    assert_eq!(reloaded.searxng_url, "https://searx.example");
}

#[tokio::test]
async fn web_config_test_endpoint_validates_input_and_reports_structure() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(web_config_state(dir.path()));

    // Unknown kind is rejected with 400.
    let response = app
        .clone()
        .oneshot(post_json(
            "/config/web/test",
            serde_json::json!({ "kind": "bogus" }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let value = response_json(response).await;
    assert!(
        value["error"]
            .as_str()
            .unwrap()
            .contains("unknown test kind"),
        "{value}"
    );

    // Fetch test without a URL is rejected with 400.
    let response = app
        .clone()
        .oneshot(post_json(
            "/config/web/test",
            serde_json::json!({ "kind": "fetch" }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let value = response_json(response).await;
    assert!(
        value["error"].as_str().unwrap().contains("`url`"),
        "{value}"
    );

    // Blank query for a search test is rejected with 400.
    let response = app
        .clone()
        .oneshot(post_json(
            "/config/web/test",
            serde_json::json!({ "kind": "search", "query": "   " }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    // A fetch test to a blocked loopback URL returns 200 with a structured
    // failure (never panics or bypasses SSRF validation).
    let response = app
        .oneshot(post_json(
            "/config/web/test",
            serde_json::json!({ "kind": "fetch", "url": "http://127.0.0.1:9/" }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = response_json(response).await;
    assert_eq!(value["ok"], false);
    assert!(value["error"].as_str().is_some(), "{value}");
    assert!(value["elapsed_ms"].as_u64().is_some(), "{value}");
    assert!(value.get("extractor").is_some(), "{value}");
    assert!(value.get("preview_markdown").is_some(), "{value}");
}

#[test]
fn webui_includes_the_web_search_settings_tab() {
    let html = webui::INDEX_HTML;
    for needle in [
        "/config/web",
        "/config/web/test",
        "Web Search",
        "data-mtab=\"web\"",
        "pane-web",
        "wsSearxng",
        "wsJina",
        "wsRrf",
        "wsTest",
        "Test Search",
        "loadWebConfig",
        "saveWebConfig",
        "testWebSearch",
    ] {
        assert!(html.contains(needle), "webui missing `{needle}`");
    }
}

#[test]
fn webui_renders_artifact_image_markers_inline() {
    let html = webui::INDEX_HTML;
    for needle in [
        "function renderArtifactRef",
        "[artifact:(image|file)",
        "class=\"artifact-img\"",
        "loading=\"lazy\"",
        "?token=${encodeURIComponent(token)}",
        "/artifacts/${id}",
        ".artifact-img",
    ] {
        assert!(html.contains(needle), "webui missing `{needle}`");
    }
    let renderer = html
        .split("function renderArtifactRef")
        .nth(1)
        .expect("renderArtifactRef is defined")
        .split("function renderMarkdown")
        .next()
        .unwrap();
    assert!(
        renderer.contains("<img class=\"artifact-img\""),
        "artifact markers must render an inline image preview"
    );
    assert!(
        renderer.contains("deviceToken()"),
        "image URLs must carry the device token when paired"
    );
}

#[test]
fn webui_includes_the_websocket_mux_wiring() {
    let html = webui::INDEX_HTML;
    for needle in [
        "/ws",
        "sub-approvals",
        "sub-jobs",
        "sub-run",
        "handleRunEventRecord",
        "resolve_approval",
        "cancel_run",
        "WS · Connected",
        "WS · Streaming",
    ] {
        assert!(html.contains(needle), "webui missing `{needle}`");
    }
}

#[test]
fn webui_includes_the_websocket_mux_reconnect_and_fallback() {
    let html = webui::INDEX_HTML;
    for needle in [
        "scheduleReconnect",
        "wsBackoff",
        "10000",
        "startSse",
        "wsOpen()",
    ] {
        assert!(html.contains(needle), "webui missing `{needle}`");
    }
}

#[test]
fn webui_includes_the_bots_drawer_tab() {
    let html = webui::INDEX_HTML;
    for needle in [
        "data-drawer=\"bots\"",
        "data-tab=\"bots\"",
        "/bots",
        "Create Bot",
        "Run Now",
        "renderBots",
        "/toggle",
        "/activity",
        // Bot edit + isolated memories view.
        "data-bot-edit",
        "data-bot-memories",
        "last_scheduled_at",
        "/memories?scope=project&project=",
        "renderBotMemories",
    ] {
        assert!(html.contains(needle), "webui missing `{needle}`");
    }
}

#[test]
fn webui_includes_the_workspace_picker_and_clean_sidebar() {
    let html = webui::INDEX_HTML;
    for needle in [
        // Visual folder picker wired to the browse endpoint and runtime config.
        "workspacePickerModal",
        "/workspaces/browse",
        "workspaceSelect",
        "openWorkspacePicker",
        "Select This Folder",
        "pickWorkspace",
        "renderWorkspacePicker",
        "data-crumb",
        // Topbar inspector trigger with pending approval badge.
        "inspectorApprovals",
        "approvalCount",
    ] {
        assert!(html.contains(needle), "webui missing `{needle}`");
    }
    // The old sidebar navigation buttons moved into the right inspector.
    for removed in [
        "<span class=\"left\">&#9888; Approvals</span>",
        "&#129302; Bots",
        "&#129309; Teams",
        "&#128444; Artifacts",
        "&#128421; Desktop",
        "&#9733; Goals &amp; Memory",
    ] {
        assert!(!html.contains(removed), "webui still has `{removed}`");
    }
}

// ---- built UI directory serving & dev CORS --------------------------------

/// Builds a tiny `ui_dir` with `index.html` and an `assets/app.js`.
fn write_ui_dir(root: &Path) {
    std::fs::create_dir_all(root.join("assets")).unwrap();
    std::fs::write(
        root.join("index.html"),
        "<!doctype html><title>Built UI</title><script src=\"/assets/app.js\"></script>",
    )
    .unwrap();
    std::fs::write(root.join("assets").join("app.js"), "console.log('built');").unwrap();
}

#[tokio::test]
async fn ui_dir_serves_index_and_assets_over_the_embedded_console() {
    let dir = tempfile::tempdir().unwrap();
    let ui = dir.path().join("dist");
    write_ui_dir(&ui);
    let app = build_router(demo_state(dir.path()).with_ui_dir(&ui));

    let response = app.clone().oneshot(get_request("/")).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response
            .headers()
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("text/html"),
        "index must be served as HTML"
    );
    let body = response_text(response).await;
    assert!(body.contains("Built UI"), "{body}");
    assert!(
        !body.contains("Zenforge Console"),
        "embedded console must not win"
    );

    let response = app
        .clone()
        .oneshot(get_request("/assets/app.js"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        content_type.starts_with("text/javascript"),
        "unexpected JS content-type: {content_type}"
    );
    assert_eq!(response_text(response).await, "console.log('built');");

    // Traversal and missing assets answer 404, not files outside the dir.
    std::fs::write(dir.path().join("secret.txt"), "top secret").unwrap();
    let response = app
        .clone()
        .oneshot(get_request("/assets/../../secret.txt"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let response = app
        .oneshot(get_request("/assets/missing.js"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn without_ui_dir_root_keeps_the_embedded_console() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(demo_state(dir.path()));
    let response = app.oneshot(get_request("/")).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response_text(response).await.contains("Zenforge Console"));
}

#[tokio::test]
async fn dev_cors_allows_vite_origin_and_answers_options_preflight() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(demo_state(dir.path()));

    // Preflight from the vite dev server.
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("OPTIONS")
                .uri("/workspace/diff")
                .header("origin", "http://localhost:5173")
                .header("access-control-request-method", "GET")
                .header("access-control-request-headers", "authorization")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        response
            .headers()
            .get("access-control-allow-origin")
            .unwrap()
            .to_str()
            .unwrap(),
        "http://localhost:5173"
    );
    assert!(
        response
            .headers()
            .get("access-control-allow-methods")
            .unwrap()
            .to_str()
            .unwrap()
            .contains("GET")
    );

    // A normal request from the same origin carries the allow-origin header.
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/health")
                .header("origin", "http://127.0.0.1:5173")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get("access-control-allow-origin")
            .unwrap()
            .to_str()
            .unwrap(),
        "http://127.0.0.1:5173"
    );

    // Unknown origins get no CORS grant.
    let response = app
        .oneshot(
            Request::builder()
                .uri("/health")
                .header("origin", "https://evil.example")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response
            .headers()
            .get("access-control-allow-origin")
            .is_none()
    );
}

// ---- persistent child subagents and history error ------------------------
/// A persisted child checkpoint under `run_id` whose first user prompt is
/// `prompt`, saved at `state`'s checkpoint store.
async fn save_checkpoint(
    store: &Arc<zf_store::SqliteStore>,
    run_id: &RunId,
    prompt: &str,
    state: zf_store::CheckpointState,
) {
    use zf_core::Message;
    use zf_store::{Checkpoint, CheckpointStore};

    store
        .save(&Checkpoint {
            run_id: run_id.clone(),
            seq: 4,
            state,
            messages: vec![Message::user(prompt)],
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn get_runs_hides_child_subagents_and_lists_them_under_their_parent() {
    use crate::sessions::{ChildMeta, SessionMetaStore};
    use zf_store::CheckpointState;

    let dir = tempfile::tempdir().unwrap();
    let (state, store) = sqlite_session_state(dir.path());
    let meta = SessionMetaStore::open(dir.path()).unwrap();
    let app = build_router(state.clone().with_session_meta(meta.clone()));

    // Parent conversation created through the normal flow.
    let response = app
        .clone()
        .oneshot(run_request("/runs?wait=true", "read hello.txt"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let parent_id = response_json(response).await["run_id"]
        .as_str()
        .unwrap()
        .to_string();

    // A child subagent linked to the parent, plus a legacy pre-linkage child
    // whose title starts with the built-in `helper` prompt.
    let child_id = RunId("child-subagent-1".to_string());
    save_checkpoint(
        &store,
        &child_id,
        "You are the `coder` teammate.\n\nTask: add a test",
        CheckpointState::Completed,
    )
    .await;
    meta.bind_child(
        &child_id.0,
        ChildMeta {
            parent_run_id: parent_id.clone(),
            role: "coder".to_string(),
            kind: "subagent".to_string(),
        },
    );

    let legacy_id = RunId("legacy-child-1".to_string());
    save_checkpoint(
        &store,
        &legacy_id,
        "You are a general-purpose helper subagent. Complete the task",
        CheckpointState::Completed,
    )
    .await;

    let response = app.clone().oneshot(get_request("/runs")).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = response_json(response).await;
    let run_ids: Vec<&str> = value["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|run| run["run_id"].as_str().unwrap())
        .collect();
    assert!(run_ids.contains(&parent_id.as_str()), "{value}");
    assert!(
        !run_ids.contains(&child_id.0.as_str()),
        "linked child must stay out of the sidebar: {value}"
    );
    assert!(
        !run_ids.contains(&legacy_id.0.as_str()),
        "legacy child title must stay out of the sidebar: {value}"
    );

    let response = app
        .clone()
        .oneshot(get_request(&format!("/runs/{parent_id}/subagents")))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = response_json(response).await;
    let subagents = value["subagents"].as_array().unwrap();
    assert_eq!(subagents.len(), 1, "{value}");
    assert_eq!(subagents[0]["run_id"], child_id.0.as_str());
    assert_eq!(subagents[0]["role"], "coder");
    assert_eq!(subagents[0]["kind"], "subagent");
    assert_eq!(subagents[0]["status"], "completed");
    assert_eq!(subagents[0]["title"], "add a test");
    assert_eq!(subagents[0]["turn_count"], 1);

    // The linkage is durable across a reopen.
    let reopened = SessionMetaStore::open(dir.path()).unwrap();
    let child = reopened
        .child_of(&child_id.0)
        .expect("child linkage persisted");
    assert_eq!(child.parent_run_id, parent_id);
    assert_eq!(child.role, "coder");
}

#[tokio::test]
async fn get_runs_subagents_is_empty_for_an_unknown_parent() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(demo_state(dir.path()));
    let response = app
        .oneshot(get_request("/runs/no-such-parent/subagents"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = response_json(response).await;
    assert_eq!(value["subagents"], serde_json::json!([]));
}

#[tokio::test]
async fn get_run_history_returns_the_latest_run_failed_error() {
    use crate::sessions::SessionMetaStore;
    use zf_store::CheckpointState;

    let dir = tempfile::tempdir().unwrap();
    let (state, store) = sqlite_session_state(dir.path());
    let meta = SessionMetaStore::open(dir.path()).unwrap();
    let state = state
        .with_session_meta(meta)
        .with_checkpoints(Arc::clone(&store) as _);
    let event_log = Arc::clone(&state.event_log);
    let app = build_router(state);

    let run_id = RunId("failed-run-1".to_string());
    save_checkpoint(&store, &run_id, "do the thing", CheckpointState::Failed).await;
    let records = [
        Event::RunStarted {
            run_id: run_id.clone(),
            prompt: "do the thing".to_string(),
        },
        Event::RunFailed {
            error: "model exploded".to_string(),
        },
    ];
    for (index, event) in records.into_iter().enumerate() {
        event_log
            .append(&run_id, &EventRecord::new(index as u64 + 1, event))
            .await
            .unwrap();
    }

    let response = app
        .clone()
        .oneshot(get_request(&format!("/runs/{}/history", run_id.0)))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let history = response_json(response).await;
    assert_eq!(history["status"], "failed");
    assert_eq!(history["error"], "model exploded");

    // A later successful completion clears the recorded error.
    event_log
        .append(
            &run_id,
            &EventRecord::new(
                3,
                Event::RunCompleted {
                    content: "recovered".to_string(),
                },
            ),
        )
        .await
        .unwrap();
    let response = app
        .oneshot(get_request(&format!("/runs/{}/history", run_id.0)))
        .await
        .unwrap();
    let history = response_json(response).await;
    assert!(history["error"].is_null(), "{history}");
}

#[test]
fn insights_capture_and_clear_run_failed_errors() {
    let run_id = RunId("r".to_string());
    let failed = [
        EventRecord::new(
            1,
            Event::RunStarted {
                run_id: run_id.clone(),
                prompt: "p".to_string(),
            },
        ),
        EventRecord::new(
            2,
            Event::RunFailed {
                error: "boom".to_string(),
            },
        ),
    ];
    let insights = crate::sessions::insights_from_records(&failed);
    assert_eq!(insights.error.as_deref(), Some("boom"));

    let mut recovered = failed.to_vec();
    recovered.push(EventRecord::new(
        3,
        Event::RunCompleted {
            content: "ok".to_string(),
        },
    ));
    let insights = crate::sessions::insights_from_records(&recovered);
    assert_eq!(insights.error, None);
}

#[tokio::test]
async fn active_parent_scope_links_child_runs_through_the_hook() {
    use crate::sessions::SessionMetaStore;

    let dir = tempfile::tempdir().unwrap();
    let meta = SessionMetaStore::open(dir.path()).unwrap();
    let hook = crate::child_spawned_hook(&meta, Some("/tmp/workspace"));

    // Outside a parent scope the child has no parent; inside one it does.
    crate::with_active_parent("parent-run-1".to_string(), async {
        hook("child-run-1", "coder", "subagent");
    })
    .await;

    let child = meta.child_of("child-run-1").expect("child recorded");
    assert_eq!(child.parent_run_id, "parent-run-1");
    assert_eq!(child.role, "coder");
    assert_eq!(child.kind, "subagent");
    assert_eq!(
        meta.workspace_of("child-run-1").as_deref(),
        Some("/tmp/workspace")
    );
    assert_eq!(meta.children_of("parent-run-1").len(), 1);
    assert!(meta.child_of("unknown").is_none());
}

/// A model that gives the parent a `task` tool call, holds the child's model
/// call until `release` fires, then answers each turn. Lets a test observe a
/// child subagent while it is genuinely in flight.
struct GatedChildModel {
    calls: std::sync::atomic::AtomicUsize,
    child_started: tokio::sync::mpsc::UnboundedSender<()>,
    release: Arc<tokio::sync::Notify>,
}

#[async_trait::async_trait]
impl ModelClient for GatedChildModel {
    async fn complete(&self, _request: CompletionRequest) -> zf_core::Result<CompletionResponse> {
        use std::sync::atomic::Ordering;
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        if call == 0 {
            // Parent asks to delegate to the `helper` subagent.
            Ok(CompletionResponse::with_tool_calls(
                "",
                vec![ToolCall {
                    call_id: "call-1".into(),
                    name: zf_subagent::TASK_TOOL_NAME.into(),
                    args: serde_json::json!({ "spec": "helper", "task": "do child work" }),
                }],
            ))
        } else if call == 1 {
            // Child is live; hold here until the test has observed `running`.
            self.child_started.send(()).unwrap();
            self.release.notified().await;
            Ok(CompletionResponse::text("child done"))
        } else {
            Ok(CompletionResponse::text("parent done"))
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn running_child_subagent_reports_running_then_completed() {
    use crate::sessions::SessionMetaStore;

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("hello.txt"), "hi\n").unwrap();
    let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
    let release = Arc::new(tokio::sync::Notify::new());
    let model: Arc<dyn ModelClient> = Arc::new(GatedChildModel {
        calls: std::sync::atomic::AtomicUsize::new(0),
        child_started: started_tx,
        release: Arc::clone(&release),
    });

    let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
    let checkpoints = Arc::new(MemoryCheckpointStore::default());
    let config = Config {
        max_steps: 8,
        workspace_root: dir.path().to_path_buf(),
    };

    let meta = SessionMetaStore::open(dir.path()).unwrap();
    let runs = crate::RunStatusTable::default();
    let (spawned, finished) =
        crate::child_status_hooks(&meta, Some(&dir.path().to_string_lossy()), &runs);

    let orchestrator = Arc::new(
        zf_subagent::SubagentOrchestrator::new(
            Arc::clone(&model),
            event_log.clone(),
            Arc::clone(&checkpoints) as Arc<dyn zf_store::CheckpointStore>,
            Arc::new(ToolRegistry::new()),
            config.clone(),
        )
        .with_child_spawned_hook(spawned)
        .with_child_finished_hook(finished),
    );
    let task_tool = zf_subagent::TaskTool::new(
        orchestrator,
        vec![zf_subagent::SubagentSpec {
            name: "helper".into(),
            system_prompt: "You are a helper.".into(),
            allowed_tools: vec![],
        }],
    )
    .unwrap();
    let mut tools = ToolRegistry::new();
    tools.register(task_tool);

    let parent_runner = Runner::new(
        Arc::clone(&model),
        tools,
        event_log.clone(),
        Arc::clone(&checkpoints) as Arc<dyn zf_store::CheckpointStore>,
        config,
    );
    let state = AppState::new(Arc::new(parent_runner), event_log)
        .with_session_meta(meta)
        .with_checkpoints(Arc::clone(&checkpoints) as Arc<dyn zf_store::CheckpointStore>)
        .with_runs(runs);
    let app = build_router(state);

    let response = app
        .clone()
        .oneshot(run_request("/runs", "delegate the work"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let parent_id = response_json(response).await["run_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Wait until the child's model call is in flight.
    tokio::time::timeout(TEST_TIMEOUT, started_rx.recv())
        .await
        .expect("child model call should start")
        .unwrap();

    // While the child runs, the endpoint must report it as `running`, not
    // mistake its non-terminal checkpoint for an `interrupted` zombie.
    let running = tokio::time::timeout(TEST_TIMEOUT, async {
        loop {
            let response = app
                .clone()
                .oneshot(get_request(&format!("/runs/{parent_id}/subagents")))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let value = response_json(response).await;
            let rows = value["subagents"].as_array().unwrap().clone();
            if let Some(row) = rows.first()
                && row["status"] == "running"
            {
                return row.clone();
            }
            assert!(
                rows.is_empty() || rows[0]["status"] != "interrupted",
                "live child must not be reported as interrupted: {value}"
            );
            tokio::time::sleep(POLL_STEP).await;
        }
    })
    .await
    .expect("child subagent should report running");
    assert_eq!(running["role"], "helper");

    // Let the child finish; it must transition to `completed`.
    release.notify_one();
    let completed = tokio::time::timeout(TEST_TIMEOUT, async {
        loop {
            let response = app
                .clone()
                .oneshot(get_request(&format!("/runs/{parent_id}/subagents")))
                .await
                .unwrap();
            let value = response_json(response).await;
            let rows = value["subagents"].as_array().unwrap().clone();
            if let Some(row) = rows.first()
                && row["status"] == "completed"
            {
                return row.clone();
            }
            tokio::time::sleep(POLL_STEP).await;
        }
    })
    .await
    .expect("child subagent should report completed after finishing");
    assert_eq!(completed["run_id"], running["run_id"]);
}

#[tokio::test]
async fn image_turn_resolves_artifact_prompts_default_and_reports_history_metadata() {
    use zf_core::Message;

    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(zf_store::LocalArtifactStore::open(dir.path().join("artifacts")).unwrap());
    let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
    let checkpoints = Arc::new(MemoryCheckpointStore::default());
    // Recording model: captures the first request and answers with text.
    #[derive(Default)]
    struct Recorder {
        seen: std::sync::Mutex<Option<CompletionRequest>>,
    }
    #[async_trait::async_trait]
    impl ModelClient for Recorder {
        async fn complete(
            &self,
            request: CompletionRequest,
        ) -> zf_core::Result<CompletionResponse> {
            *self.seen.lock().unwrap() = Some(request);
            Ok(CompletionResponse::text("I see a screenshot."))
        }
    }
    let model = Arc::new(Recorder::default());
    let runner = Runner::new(
        model.clone(),
        ToolRegistry::with_builtins(dir.path()).unwrap(),
        event_log.clone(),
        checkpoints.clone(),
        Config {
            max_steps: 4,
            workspace_root: dir.path().to_path_buf(),
        },
    );
    let state = AppState::new(Arc::new(runner), event_log)
        .with_artifacts(store.clone())
        .with_checkpoints(checkpoints);
    let app = build_router(state);

    // Upload a blob through the artifact endpoint and reference it by id.
    let payload = "aGVsbG8gd29ybGQ="; // base64("hello world")
    let response = app
        .clone()
        .oneshot(post_json(
            "/artifacts",
            serde_json::json!({
                "filename": "shot.png",
                "mime_type": "image/png",
                "content_base64": payload,
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let meta: zf_store::ArtifactMeta = {
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    };

    // Image-only request: blank prompt defaults to the image prompt.
    let response = app
        .clone()
        .oneshot(post_json(
            "/runs?wait=true",
            serde_json::json!({
                "prompt": "",
                "images": [{
                    "artifact_id": meta.id,
                }],
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let run_id = response_json(response).await["run_id"]
        .as_str()
        .unwrap()
        .to_string();

    let seen = model
        .seen
        .lock()
        .unwrap()
        .clone()
        .expect("the model must have been called");
    let user: &Message = seen
        .messages
        .iter()
        .find(|message| message.role == zf_core::Role::User)
        .expect("a user message is sent");
    assert_eq!(user.content, crate::images::DEFAULT_IMAGE_PROMPT);
    assert_eq!(user.images.len(), 1);
    let image = &user.images[0];
    assert_eq!(image.media_type, "image/png");
    assert_eq!(image.data_base64, payload);
    assert_eq!(image.artifact_id.as_deref(), Some(meta.id.as_str()));
    assert_eq!(image.filename.as_deref(), Some("shot.png"));

    // History reports lightweight metadata: a URL, never raw base64.
    let response = app
        .oneshot(get_request(&format!("/runs/{run_id}/history")))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let history = response_json(response).await;
    let turn = &history["turns"][0];
    let images = turn["images"].as_array().expect("turn carries images");
    assert_eq!(images.len(), 1);
    assert_eq!(images[0]["artifact_id"], meta.id.as_str());
    assert_eq!(images[0]["url"], format!("/artifacts/{}", meta.id));
    assert_eq!(images[0]["media_type"], "image/png");
    assert_eq!(images[0]["filename"], "shot.png");
    assert!(
        images[0].get("data_base64").is_none(),
        "history must not embed raw image bytes: {}",
        images[0]
    );
}

#[tokio::test]
async fn blank_prompt_without_images_is_a_bad_request() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(demo_state(dir.path()));
    let response = app
        .oneshot(post_json("/runs", serde_json::json!({ "prompt": "   " })))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

// ---- conversation deletion ------------------------------------------------

fn delete_request(uri: &str) -> Request<Body> {
    Request::builder()
        .method("DELETE")
        .uri(uri)
        .body(Body::empty())
        .unwrap()
}

#[tokio::test]
async fn delete_run_removes_conversation_and_linked_child_subagents() {
    use crate::sessions::{ChildMeta, SessionMetaStore};

    let dir = tempfile::tempdir().unwrap();
    let (state, store) = sqlite_session_state(dir.path());
    let meta = SessionMetaStore::open(dir.path()).unwrap();
    let state = state.with_session_meta(meta.clone());
    let app = build_router(state.clone());

    let response = app
        .clone()
        .oneshot(run_request("/runs?wait=true", "read hello.txt"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let parent_id = response_json(response).await["run_id"]
        .as_str()
        .unwrap()
        .to_string();

    let child_id = RunId("child-subagent-delete-1".to_string());
    save_checkpoint(
        &store,
        &child_id,
        "You are the `coder` teammate.\n\nTask: add a test",
        zf_store::CheckpointState::Completed,
    )
    .await;
    meta.bind_child(
        &child_id.0,
        ChildMeta {
            parent_run_id: parent_id.clone(),
            role: "coder".to_string(),
            kind: "subagent".to_string(),
        },
    );
    meta.bind(&parent_id, "/tmp/parent-workspace");
    meta.bind(&child_id.0, "/tmp/parent-workspace");

    let session_dir = dir.path().join("sessions").join(&parent_id);
    assert!(
        session_dir.join("events.jsonl").exists(),
        "run should have written a session directory before delete"
    );

    // The parent conversation is readable before deletion.
    let response = app
        .clone()
        .oneshot(get_request(&format!("/runs/{parent_id}/history")))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let response = app
        .clone()
        .oneshot(delete_request(&format!("/runs/{parent_id}")))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let deleted = response_json(response).await;
    assert_eq!(deleted["deleted"], true, "{deleted}");
    assert_eq!(deleted["run_id"], parent_id.as_str());
    assert_eq!(deleted["deleted_children"], 1, "{deleted}");

    // Neither run remains in the listing, history, subagents or checkpoint store.
    let response = app.clone().oneshot(get_request("/runs")).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value = response_json(response).await;
    let run_ids: Vec<&str> = value["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|run| run["run_id"].as_str().unwrap())
        .collect();
    assert!(!run_ids.contains(&parent_id.as_str()), "{value}");
    assert!(!run_ids.contains(&child_id.0.as_str()), "{value}");

    let response = app
        .clone()
        .oneshot(get_request(&format!("/runs/{parent_id}/history")))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let response = app
        .clone()
        .oneshot(get_request(&format!("/runs/{child_id}/history")))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let response = app
        .clone()
        .oneshot(get_request(&format!("/runs/{parent_id}/subagents")))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response_json(response).await["subagents"],
        serde_json::json!([])
    );

    assert!(state.run_status(&parent_id).is_none());
    assert!(state.session_meta.workspace_of(&parent_id).is_none());
    assert!(state.session_meta.child_of(&child_id.0).is_none());
    assert!(
        !session_dir.exists(),
        "session directory should be removed with the run"
    );

    // Deleting the same run again reports it as unknown.
    let response = app
        .oneshot(delete_request(&format!("/runs/{parent_id}")))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn delete_run_rejects_traversal_and_unknown_ids() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(demo_state(dir.path()));

    let response = app
        .clone()
        .oneshot(delete_request("/runs/unknown-run-id"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    for bad in ["%2e%2e", "a%2Fb"] {
        let response = app
            .clone()
            .oneshot(delete_request(&format!("/runs/{bad}")))
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::BAD_REQUEST,
            "run id `{bad}` must be rejected"
        );
    }
}

#[tokio::test]
async fn team_plan_endpoint_derives_schedule_from_goal_and_hardware() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(demo_state(dir.path()).with_data_dir(dir.path()));

    // A research goal defaults to the orchestrator DAG with no worktree.
    let response = app
        .clone()
        .oneshot(post_json(
            "/teams/plan",
            serde_json::json!({ "goal": "Research the codebase and investigate the auth module" }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let plan = response_json(response).await;
    assert_eq!(plan["mode"], "research_swarm");
    assert_eq!(plan["topology"], "orchestrator_dag");
    assert_eq!(plan["use_worktree_isolation"], false);
    assert!(plan["max_concurrency"].as_u64().unwrap() >= 1, "{plan}");

    // A coding goal isolates each worker in a worktree and honors topology.
    let response = app
        .clone()
        .oneshot(post_json(
            "/teams/plan",
            serde_json::json!({
                "goal": "Implement the rate limiter feature and add tests",
                "topology": "recursive_subagent",
            }),
        ))
        .await
        .unwrap();
    let plan = response_json(response).await;
    assert_eq!(plan["mode"], "linear_coding_worktree");
    assert_eq!(plan["topology"], "recursive_subagent");
    assert_eq!(plan["use_worktree_isolation"], true);

    // An empty goal is rejected.
    let response = app
        .oneshot(post_json(
            "/teams/plan",
            serde_json::json!({ "goal": "   " }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn skills_optimize_and_replay_routes_are_mounted() {
    let dir = tempfile::tempdir().unwrap();
    let app = build_router(demo_state(dir.path()).with_data_dir(dir.path()));

    let response = app
        .clone()
        .oneshot(post_json(
            "/skills/optimize",
            serde_json::json!({
                "task_summary": "Reconcile bank statements monthly",
                "steps": ["Download the statement", "Match each transaction"],
                "succeeded": true,
                "tool_calls": 2,
                "tags": ["finance"],
                "auto_promote": true,
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response_json(response).await;
    assert_eq!(body["qualification"]["passed"], true);
    assert!(body["promoted_path"].as_str().is_some(), "{body}");

    let response = app
        .oneshot(get_request(
            "/skills/replay?q=reconcile%20bank%20statements",
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response_json(response).await;
    assert_eq!(body["match"]["name"], "reconcile bank statements monthly");
}
