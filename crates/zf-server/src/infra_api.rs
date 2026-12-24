//! AI infrastructure endpoints: hardware status, the model registry, managed
//! worker lifecycle and the capability router.
//!
//! All routes are backed by the shared [`zf_infra::InfraManager`] on
//! [`AppState`]; when no manager is attached (`state.infra` is `None`) they
//! answer `503 Service Unavailable` so a server built without infra stays
//! usable.
//!
//! Routes:
//!
//! * `GET /infra/status` — hardware profile, models, workers, memory budget
//!   and the hardware-aware swarm concurrency recommendation.
//! * `GET /infra/models` / `POST /infra/models` / `DELETE /infra/models/{id}`
//!   — list, upsert and remove model descriptors (`cloud-primary` is
//!   protected from deletion).
//! * `POST /infra/workers/{id}/start` / `POST /infra/workers/{id}/stop` /
//!   `GET /infra/workers/{id}/logs` — managed worker lifecycle. Starting a
//!   `vla-worker` that reaches [`WorkerState::Ready`] automatically syncs its
//!   endpoint into the Computer Use config so `Desktop → Local VLA / Auto`
//!   routes to the managed worker without manual URL copy-pasting.
//! * `POST /infra/route` — deterministic capability routing decision.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::json;
use zf_infra::{
    CapabilityRequest, InfraManager, ModelDescriptor, RoutingDecision, WorkerSnapshot,
    WorkerStartOverrides, WorkerState,
};

use crate::AppState;

/// The built-in cloud descriptor id that may not be deleted through the API.
const CLOUD_PRIMARY_ID: &str = "cloud-primary";
/// Worker kind that hosts a VLA model; its ready endpoint is synced into the
/// Computer Use config.
const VLA_WORKER_KIND: &str = "vla-worker";

fn infra(state: &AppState) -> Result<&Arc<InfraManager>, Response> {
    state.infra.as_ref().ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "infrastructure manager is not configured" })),
        )
            .into_response()
    })
}

/// `GET /infra/status` — the unified infrastructure snapshot.
pub(crate) async fn status(State(state): State<AppState>) -> Response {
    let manager = match infra(&state) {
        Ok(manager) => manager,
        Err(response) => return response,
    };
    Json(manager.status_snapshot()).into_response()
}

/// `GET /infra/models` — every model descriptor in the registry.
pub(crate) async fn list_models(State(state): State<AppState>) -> Response {
    let manager = match infra(&state) {
        Ok(manager) => manager,
        Err(response) => return response,
    };
    Json(json!({ "models": manager.registry().list() })).into_response()
}

/// `POST /infra/models` — upserts a model descriptor after validation.
pub(crate) async fn create_model(
    State(state): State<AppState>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let manager = match infra(&state) {
        Ok(manager) => manager,
        Err(response) => return response,
    };
    let descriptor: ModelDescriptor = match serde_json::from_value(body) {
        Ok(descriptor) => descriptor,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": format!("invalid model descriptor: {error}") })),
            )
                .into_response();
        }
    };
    if descriptor.id.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "model `id` must not be empty" })),
        )
            .into_response();
    }
    if descriptor.name.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "model `name` must not be empty" })),
        )
            .into_response();
    }
    match manager.registry().upsert(descriptor) {
        Ok(saved) => (StatusCode::CREATED, Json(saved)).into_response(),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": error.to_string() })),
        )
            .into_response(),
    }
}

/// `DELETE /infra/models/{id}` — removes a model descriptor.
pub(crate) async fn delete_model(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    let manager = match infra(&state) {
        Ok(manager) => manager,
        Err(response) => return response,
    };
    if id == CLOUD_PRIMARY_ID {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "the built-in `cloud-primary` model cannot be deleted" })),
        )
            .into_response();
    }
    match manager.registry().remove(&id) {
        Ok(true) => Json(json!({ "deleted": true, "id": id })).into_response(),
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("model `{id}` not found") })),
        )
            .into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": error.to_string() })),
        )
            .into_response(),
    }
}

/// `POST /infra/workers/{id}/start` — starts a registered worker, optionally
/// with `WorkerStartOverrides`, and syncs a ready VLA worker's endpoint into
/// the Computer Use config.
pub(crate) async fn start_worker(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Option<Json<serde_json::Value>>,
) -> Response {
    let manager = match infra(&state) {
        Ok(manager) => Arc::clone(manager),
        Err(response) => return response,
    };
    let overrides = match body {
        None => None,
        Some(Json(value)) if value.is_null() => None,
        Some(Json(value)) => match serde_json::from_value::<WorkerStartOverrides>(value) {
            Ok(overrides) => Some(overrides),
            Err(error) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": format!("invalid worker overrides: {error}") })),
                )
                    .into_response();
            }
        },
    };
    match manager.start_worker(&id, overrides).await {
        Ok(snapshot) => {
            if snapshot.state == WorkerState::Ready && snapshot.kind == VLA_WORKER_KIND {
                sync_vla_endpoint(&state, &snapshot).await;
            }
            Json(snapshot).into_response()
        }
        Err(message) => worker_error(message).into_response(),
    }
}

/// `POST /infra/workers/{id}/stop` — stops a managed worker.
pub(crate) async fn stop_worker(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let manager = match infra(&state) {
        Ok(manager) => manager,
        Err(response) => return response,
    };
    match manager.stop_worker(&id).await {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(message) => worker_error(message).into_response(),
    }
}

/// `GET /infra/workers/{id}/logs` — the worker's recent log ring.
pub(crate) async fn worker_logs(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let manager = match infra(&state) {
        Ok(manager) => manager,
        Err(response) => return response,
    };
    if manager.workers().get(&id).is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("worker `{id}` is not registered") })),
        )
            .into_response();
    }
    Json(json!({ "id": id, "logs": manager.workers().logs(&id) })).into_response()
}

/// `POST /infra/route` — picks a model for a capability request.
pub(crate) async fn route(
    State(state): State<AppState>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let manager = match infra(&state) {
        Ok(manager) => manager,
        Err(response) => return response,
    };
    let request: CapabilityRequest = match serde_json::from_value(body) {
        Ok(request) => request,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": format!("invalid capability request: {error}") })),
            )
                .into_response();
        }
    };
    let decision: RoutingDecision = manager.route(&request);
    Json(decision).into_response()
}

/// Maps a [`zf_infra::InfraManager`] worker-lifecycle error string onto the
/// HTTP status an API client expects: unknown workers are `404`, everything
/// else (budget, already running, spawn failure) is `400`.
fn worker_error(message: String) -> (StatusCode, Json<serde_json::Value>) {
    let status = if message.contains("not registered") {
        StatusCode::NOT_FOUND
    } else {
        StatusCode::BAD_REQUEST
    };
    (status, Json(json!({ "error": message })))
}

/// Copies a ready VLA worker's endpoint into the attached Computer Use
/// kernel config (`vla_endpoint`), persisting it so `Desktop → Local VLA /
/// Auto` routes to the managed worker with no manual copy-paste.
async fn sync_vla_endpoint(state: &AppState, snapshot: &WorkerSnapshot) {
    let Some(vla) = state.computer_vla.as_ref() else {
        return;
    };
    let endpoint = snapshot.endpoint.trim();
    if endpoint.is_empty() || vla.config().vla_endpoint == endpoint {
        return;
    }
    let update = zf_computer_use::ComputerConfigUpdate {
        vla_endpoint: Some(endpoint.to_string()),
        ..Default::default()
    };
    if let Err(error) = vla.apply(update).await {
        eprintln!(
            "infra: failed to sync ready VLA worker `{}` endpoint into computer-config: {error}",
            snapshot.id
        );
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::sync::Arc;

    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use zf_infra::probe_local_hardware;
    use zf_infra::{
        ComputeBackend, InfraManager, ManagedWorkerSpec, ModelCapability, ModelDescriptor,
        ModelRegistry, WorkerManager,
    };

    use crate::{AppState, build_router};

    fn request(method: &str, uri: &str) -> Request<Body> {
        Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::empty())
            .unwrap()
    }

    fn json_request(method: &str, uri: &str, body: Value) -> Request<Body> {
        Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    async fn response_json(response: axum::response::Response) -> Value {
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn demo_state_with_infra(dir: &Path) -> AppState {
        crate::tests::demo_state(dir).with_infra(Arc::new(InfraManager::in_memory()))
    }

    fn remote_cuda_descriptor() -> ModelDescriptor {
        ModelDescriptor {
            id: "remote-5070ti-vla".to_string(),
            name: "Remote RTX 5070 Ti VLA".to_string(),
            backend: ComputeBackend::Cuda,
            capabilities: vec![ModelCapability::Vision, ModelCapability::GuiVla],
            memory_mb: 0,
            context_window: 32_768,
            endpoint: Some("http://192.168.1.40:8765".to_string()),
            model_ref: "Qwen/Qwen2.5-VL-7B-Instruct".to_string(),
            worker_id: None,
            enabled: true,
            builtin: false,
        }
    }

    #[tokio::test]
    async fn status_reports_hardware_models_and_swarm_concurrency() {
        let dir = tempfile::tempdir().unwrap();
        let app = build_router(demo_state_with_infra(dir.path()));

        let response = app.oneshot(request("GET", "/infra/status")).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response_json(response).await;

        let hardware = &body["hardware"];
        assert_eq!(hardware["os"], json!(std::env::consts::OS));
        assert_eq!(hardware["arch"], json!(std::env::consts::ARCH));
        assert!(hardware["cpu_cores"].as_u64().unwrap() >= 1, "{body}");
        assert!(!hardware["accelerators"].as_array().unwrap().is_empty());
        assert!(hardware["primary_local_backend"].is_string(), "{body}");

        let models = body["models"].as_array().unwrap();
        assert!(
            models
                .iter()
                .any(|model| model["id"] == json!("cloud-primary"))
        );
        assert!(body["workers"].is_array(), "{body}");
        assert!(body["allocated_memory_mb"].is_u64(), "{body}");
        assert!(body["vram_budget_mb"].is_u64(), "{body}");
        assert!(
            body["recommended_swarm_concurrency"].as_u64().unwrap() >= 2,
            "{body}"
        );
    }

    #[tokio::test]
    async fn model_roundtrip_registers_remote_cuda_node_and_rejects_deleting_builtin() {
        let dir = tempfile::tempdir().unwrap();
        let app = build_router(demo_state_with_infra(dir.path()));

        let descriptor = remote_cuda_descriptor();
        let response = app
            .clone()
            .oneshot(json_request(
                "POST",
                "/infra/models",
                serde_json::to_value(&descriptor).unwrap(),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let created = response_json(response).await;
        assert_eq!(created["id"], json!("remote-5070ti-vla"));
        assert_eq!(created["backend"], json!("cuda"));
        assert_eq!(created["endpoint"], json!("http://192.168.1.40:8765"));
        assert_eq!(created["capabilities"], json!(["vision", "gui_vla"]));

        let response = app
            .clone()
            .oneshot(request("GET", "/infra/models"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let listed = response_json(response).await;
        let models = listed["models"].as_array().unwrap();
        assert!(
            models
                .iter()
                .any(|model| model["id"] == json!("remote-5070ti-vla"))
        );

        // The built-in cloud-primary cannot be deleted.
        let response = app
            .clone()
            .oneshot(request("DELETE", "/infra/models/cloud-primary"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(response_json(response).await["error"].is_string());

        let response = app
            .clone()
            .oneshot(request("DELETE", "/infra/models/remote-5070ti-vla"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let deleted = response_json(response).await;
        assert_eq!(deleted["deleted"], json!(true));
        assert_eq!(deleted["id"], json!("remote-5070ti-vla"));

        let response = app
            .clone()
            .oneshot(request("DELETE", "/infra/models/remote-5070ti-vla"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        // Invalid payloads are rejected with 400.
        let mut empty_id = descriptor.clone();
        empty_id.id = "  ".to_string();
        let response = app
            .clone()
            .oneshot(json_request(
                "POST",
                "/infra/models",
                serde_json::to_value(&empty_id).unwrap(),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let mut empty_name = descriptor;
        empty_name.name = String::new();
        let response = app
            .oneshot(json_request(
                "POST",
                "/infra/models",
                serde_json::to_value(&empty_name).unwrap(),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn route_falls_back_for_gui_vla_and_defaults_interactive_to_cloud() {
        let dir = tempfile::tempdir().unwrap();
        let app = build_router(demo_state_with_infra(dir.path()));

        let response = app
            .clone()
            .oneshot(json_request(
                "POST",
                "/infra/route",
                json!({
                    "capability": "gui_vla",
                    "priority": "computer_use_realtime",
                    "prefer_local": false,
                    "latency_sensitive": true,
                    "min_context_window": null
                }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let decision = response_json(response).await;
        assert_eq!(decision["model_id"], json!("cloud-primary"));
        assert_eq!(decision["backend"], json!("cloud_api"));
        assert_eq!(decision["fallback_used"], json!(true));
        assert!(
            decision["reason"]
                .as_str()
                .unwrap()
                .contains("no local VLA worker ready"),
            "{decision}"
        );

        let response = app
            .oneshot(json_request(
                "POST",
                "/infra/route",
                json!({
                    "capability": "text",
                    "priority": "interactive"
                }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let decision = response_json(response).await;
        assert_eq!(decision["model_id"], json!("cloud-primary"));
        assert_eq!(decision["fallback_used"], json!(false));
        assert_eq!(
            decision["reason"],
            json!("cloud default for Interactive Text request")
        );
    }

    #[tokio::test]
    async fn start_worker_syncs_ready_vla_endpoint_into_computer_config() {
        // A tiny stdlib HTTP server standing in for `GET /health -> 200` so
        // the worker manager reaches `Ready` without needing Python.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let health = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let _ = tokio::io::AsyncWriteExt::write_all(
                    &mut stream,
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                )
                .await;
            }
        });
        let endpoint = format!("http://{addr}");

        let dir = tempfile::tempdir().unwrap();
        let workers = WorkerManager::new();
        workers.register(ManagedWorkerSpec {
            id: "local-vla".to_string(),
            name: "Local VLA Worker".to_string(),
            kind: "vla-worker".to_string(),
            command: "sleep".to_string(),
            args: vec!["30".to_string()],
            cwd: None,
            env: BTreeMap::new(),
            endpoint: endpoint.clone(),
            health_path: "/health".to_string(),
            memory_mb: 100,
            backend: ComputeBackend::Cpu,
            model_ref: "mock-vla".to_string(),
            capabilities: zf_infra::BackendCapabilities::default(),
        });
        let hardware = probe_local_hardware();
        let manager = InfraManager::with_hardware(
            hardware,
            ModelRegistry::in_memory(ComputeBackend::Cpu),
            workers,
        );
        let state = crate::tests::demo_state_with_computer_use(dir.path(), true)
            .with_infra(Arc::new(manager));
        let vla = Arc::clone(state.computer_vla.as_ref().unwrap());
        let app = build_router(state);

        assert_eq!(vla.config().vla_endpoint, "");

        let response = app
            .clone()
            .oneshot(request("POST", "/infra/workers/local-vla/start"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let snapshot = response_json(response).await;
        assert_eq!(snapshot["state"], json!("ready"));
        assert_eq!(snapshot["endpoint"], json!(endpoint));

        // The ready VLA worker's endpoint landed in the computer-use config
        // (and was persisted to computer-config.json).
        assert_eq!(vla.config().vla_endpoint, endpoint);
        let persisted = std::fs::read_to_string(dir.path().join("computer-config.json")).unwrap();
        let persisted: Value = serde_json::from_str(&persisted).unwrap();
        assert_eq!(persisted["vla_endpoint"], json!(endpoint));

        // Logs endpoint answers for a registered worker.
        let response = app
            .clone()
            .oneshot(request("GET", "/infra/workers/local-vla/logs"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let logs = response_json(response).await;
        assert_eq!(logs["id"], json!("local-vla"));
        assert!(logs["logs"].is_array());

        // Unknown workers report 404.
        let response = app
            .clone()
            .oneshot(request("POST", "/infra/workers/missing/start"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        let response = app
            .clone()
            .oneshot(request("GET", "/infra/workers/missing/logs"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        // Stopping the worker returns it to `stopped`.
        let response = app
            .oneshot(request("POST", "/infra/workers/local-vla/stop"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response_json(response).await["state"], json!("stopped"));
        health.abort();
    }

    #[tokio::test]
    async fn endpoints_report_503_without_infra_manager() {
        let dir = tempfile::tempdir().unwrap();
        let app = build_router(crate::tests::demo_state(dir.path()));

        for (method, uri, body) in [
            ("GET", "/infra/status", None),
            ("GET", "/infra/models", None),
            ("POST", "/infra/models", Some(json!({}))),
            ("POST", "/infra/route", Some(json!({}))),
            ("DELETE", "/infra/models/cloud-primary", None),
            ("POST", "/infra/workers/local-vla/start", None),
            ("POST", "/infra/workers/local-vla/stop", None),
            ("GET", "/infra/workers/local-vla/logs", None),
        ] {
            let response = match body {
                Some(body) => app.clone().oneshot(json_request(method, uri, body)).await,
                None => app.clone().oneshot(request(method, uri)).await,
            }
            .unwrap();
            assert_eq!(
                response.status(),
                StatusCode::SERVICE_UNAVAILABLE,
                "{method} {uri}"
            );
        }
    }
}
