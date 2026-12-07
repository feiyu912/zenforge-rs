//! HTTP endpoints over the local content-addressed artifact store.
//!
//! * `POST /artifacts` uploads one blob (`content_base64` or `content_text`)
//!   and answers `201` with its [`ArtifactMeta`].
//! * `GET /artifacts` lists metadata, optionally filtered by `?run_id=`.
//! * `GET /artifacts/{id}/meta` returns only the metadata.
//! * `GET /artifacts/{id}` streams the raw bytes with the stored content type
//!   and download headers.
//!
//! Every endpoint answers `404` when no artifact store is configured.

use axum::Json;
use axum::body::Body;
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::Deserialize;
use zf_store::LocalArtifactStore;

use crate::AppState;

/// JSON body limit for the upload route. Axum's 2 MiB default is far below
/// the store's 20 MiB cap plus base64 overhead, so the route lifts it.
pub const UPLOAD_BODY_LIMIT: usize = 32 * 1024 * 1024;

fn store(state: &AppState) -> std::result::Result<&LocalArtifactStore, Response> {
    state.artifacts.as_deref().ok_or_else(not_configured)
}

fn not_configured() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "error": "artifacts are not configured" })),
    )
        .into_response()
}

#[derive(Deserialize)]
pub struct UploadArtifactRequest {
    filename: String,
    mime_type: String,
    #[serde(default)]
    content_base64: Option<String>,
    #[serde(default)]
    content_text: Option<String>,
    #[serde(default)]
    run_id: Option<String>,
}

/// `POST /artifacts` — stores one uploaded blob and returns its metadata.
///
/// `201 Created` with [`ArtifactMeta`]; `400` when the body carries neither
/// `content_base64` nor `content_text`, both at once, or invalid base64; `404`
/// when no artifact store is configured.
pub async fn upload_artifact(
    State(state): State<AppState>,
    Json(body): Json<UploadArtifactRequest>,
) -> Response {
    let store = match store(&state) {
        Ok(store) => store,
        Err(response) => return response,
    };
    let bytes: Vec<u8> = match (body.content_base64, body.content_text) {
        (Some(_), Some(_)) => {
            return bad_request("provide either content_base64 or content_text, not both");
        }
        (Some(encoded), None) => match BASE64.decode(encoded.trim()) {
            Ok(decoded) => decoded,
            Err(error) => return bad_request(format!("invalid content_base64: {error}")),
        },
        (None, Some(text)) => text.into_bytes(),
        (None, None) => return bad_request("content_base64 or content_text is required"),
    };
    if bytes.len() > zf_store::artifact::MAX_ARTIFACT_BYTES {
        return bad_request(format!(
            "artifact too large: {} bytes (max {})",
            bytes.len(),
            zf_store::artifact::MAX_ARTIFACT_BYTES
        ));
    }
    let filename = if body.filename.trim().is_empty() {
        "artifact".to_string()
    } else {
        body.filename
    };
    let mime_type = if body.mime_type.trim().is_empty() {
        "application/octet-stream".to_string()
    } else {
        body.mime_type
    };
    let run_id = body
        .run_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    match store.put(&bytes, mime_type, filename, run_id) {
        Ok(meta) => (StatusCode::CREATED, Json(meta)).into_response(),
        Err(error) => bad_request(error.to_string()),
    }
}

#[derive(Deserialize)]
pub struct ListArtifactsParams {
    #[serde(default)]
    run_id: Option<String>,
}

/// `GET /artifacts` — lists artifact metadata, oldest first, optionally only
/// one run's.
pub async fn list_artifacts(
    State(state): State<AppState>,
    Query(params): Query<ListArtifactsParams>,
) -> Response {
    let store = match store(&state) {
        Ok(store) => store,
        Err(response) => return response,
    };
    let run_id = params
        .run_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    match store.list(run_id) {
        Ok(artifacts) => Json(serde_json::json!({ "artifacts": artifacts })).into_response(),
        Err(error) => server_error(error.to_string()),
    }
}

/// `GET /artifacts/{id}/meta` — metadata only, `404` for an unknown id and
/// `400` for an id that could never be valid.
pub async fn get_artifact_meta(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
) -> Response {
    let store = match store(&state) {
        Ok(store) => store,
        Err(response) => return response,
    };
    match store.get_meta(&id) {
        Ok(Some(meta)) => Json(meta).into_response(),
        Ok(None) => not_found(&id),
        Err(error) => bad_request(error.to_string()),
    }
}

/// `GET /artifacts/{id}` — the raw bytes with the stored content type and
/// download headers.
///
/// `X-Content-Type-Options: nosniff` keeps a browser from reinterpreting the
/// bytes, and `Content-Disposition: attachment` stops an uploaded HTML or SVG
/// blob from rendering as a page on this origin.
pub async fn get_artifact(State(state): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    let store = match store(&state) {
        Ok(store) => store,
        Err(response) => return response,
    };
    let (meta, bytes) = match store.read_bytes(&id) {
        Ok(Some(found)) => found,
        Ok(None) => return not_found(&id),
        Err(error) => return bad_request(error.to_string()),
    };
    let mut response = Response::new(Body::from(bytes));
    *response.status_mut() = StatusCode::OK;
    let headers = response.headers_mut();
    if let Ok(value) = header::HeaderValue::from_str(&meta.mime_type) {
        headers.insert(header::CONTENT_TYPE, value);
    } else {
        headers.insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("application/octet-stream"),
        );
    }
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        header::HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        header::HeaderValue::from_str(&format!(
            "attachment; filename=\"{}\"",
            sanitize_filename(&meta.filename)
        ))
        .unwrap_or_else(|_| header::HeaderValue::from_static("attachment")),
    );
    response
}

/// Strips characters that could break out of the quoted filename or smuggle
/// a header line, keeping a sensible fallback for an empty result.
fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|ch| match ch {
            '\r' | '\n' | '"' | '\\' | '/' => '_',
            ch if ch.is_control() => '_',
            ch => ch,
        })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "artifact".to_string()
    } else {
        trimmed.to_string()
    }
}

fn bad_request(message: impl Into<String>) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({ "error": message.into() })),
    )
        .into_response()
}

fn not_found(id: &str) -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "error": format!("unknown artifact `{id}`") })),
    )
        .into_response()
}

fn server_error(message: impl Into<String>) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({ "error": message.into() })),
    )
        .into_response()
}

/// Convenience for the server's tests and callers: the metadata type this
/// module returns.
pub use zf_store::ArtifactMeta as ArtifactMetadata;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AppState, build_router};
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use std::sync::Arc;
    use tower::ServiceExt;
    use zf_core::Config;
    use zf_model::FakeModel;
    use zf_runtime::Runner;
    use zf_store::{ArtifactMeta, JsonlEventLog, MemoryCheckpointStore};
    use zf_tools::ToolRegistry;

    fn artifact_app(dir: &std::path::Path) -> axum::Router {
        let store = Arc::new(LocalArtifactStore::open(dir.join("artifacts")).unwrap());
        let event_log = Arc::new(JsonlEventLog::new(dir.join("sessions")));
        let runner = Runner::new(
            Arc::new(FakeModel::new(vec![])),
            ToolRegistry::new(),
            event_log.clone(),
            Arc::new(MemoryCheckpointStore::default()),
            Config {
                max_steps: 2,
                workspace_root: dir.to_path_buf(),
            },
        );
        let state = AppState::new(Arc::new(runner), event_log).with_artifacts(store);
        build_router(state)
    }

    fn post_json(uri: &str, body: serde_json::Value) -> Request<Body> {
        Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    fn get(uri: &str) -> Request<Body> {
        Request::builder().uri(uri).body(Body::empty()).unwrap()
    }

    #[tokio::test]
    async fn upload_roundtrip_lists_and_serves_raw_bytes_with_safety_headers() {
        let dir = tempfile::tempdir().unwrap();
        let app = artifact_app(dir.path());

        let response = app
            .clone()
            .oneshot(post_json(
                "/artifacts",
                serde_json::json!({
                    "filename": "report.txt",
                    "mime_type": "text/plain",
                    "content_text": "hello artifact",
                    "run_id": "run-1",
                }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let meta: ArtifactMeta = {
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            serde_json::from_slice(&bytes).unwrap()
        };
        assert_eq!(meta.filename, "report.txt");
        assert_eq!(meta.mime_type, "text/plain");
        assert_eq!(meta.run_id.as_deref(), Some("run-1"));
        assert_eq!(meta.size_bytes, 14);

        // Listing filters by run id.
        let response = app
            .clone()
            .oneshot(get("/artifacts?run_id=run-1"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value = {
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            serde_json::from_slice(&bytes).unwrap()
        };
        let listed = body["artifacts"].as_array().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0]["id"], meta.id.as_str());

        let response = app
            .clone()
            .oneshot(get("/artifacts?run_id=other-run"))
            .await
            .unwrap();
        let body: serde_json::Value = {
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            serde_json::from_slice(&bytes).unwrap()
        };
        assert!(body["artifacts"].as_array().unwrap().is_empty());

        // GET /artifacts/{id} returns the bytes plus safety headers.
        let response = app
            .clone()
            .oneshot(get(&format!("/artifacts/{}", meta.id)))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "text/plain"
        );
        assert_eq!(
            response
                .headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .unwrap(),
            "nosniff"
        );
        let disposition = response
            .headers()
            .get(header::CONTENT_DISPOSITION)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert!(disposition.contains("attachment"), "{disposition}");
        assert!(disposition.contains("report.txt"), "{disposition}");
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&bytes[..], b"hello artifact");

        // GET /artifacts/{id}/meta returns the metadata.
        let response = app
            .clone()
            .oneshot(get(&format!("/artifacts/{}/meta", meta.id)))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let fetched: ArtifactMeta = {
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            serde_json::from_slice(&bytes).unwrap()
        };
        assert_eq!(fetched, meta);
    }

    #[tokio::test]
    async fn upload_accepts_base64_and_rejects_oversized_or_unknown_artifacts() {
        let dir = tempfile::tempdir().unwrap();
        let app = artifact_app(dir.path());

        let payload = BASE64.encode(b"\x00\x01binary\xff");
        let response = app
            .clone()
            .oneshot(post_json(
                "/artifacts",
                serde_json::json!({
                    "filename": "blob.bin",
                    "mime_type": "application/octet-stream",
                    "content_base64": payload,
                }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let meta: ArtifactMeta = {
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            serde_json::from_slice(&bytes).unwrap()
        };
        assert_eq!(meta.size_bytes, 9);
        let response = app
            .clone()
            .oneshot(get(&format!("/artifacts/{}", meta.id)))
            .await
            .unwrap();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&bytes[..], b"\x00\x01binary\xff");

        // Neither content field is a bad request.
        let response = app
            .clone()
            .oneshot(post_json(
                "/artifacts",
                serde_json::json!({ "filename": "x", "mime_type": "text/plain" }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        // Over the 20 MiB cap is rejected.
        let oversized = vec![0u8; zf_store::artifact::MAX_ARTIFACT_BYTES + 1];
        let response = app
            .clone()
            .oneshot(post_json(
                "/artifacts",
                serde_json::json!({
                    "filename": "big.bin",
                    "mime_type": "application/octet-stream",
                    "content_base64": BASE64.encode(&oversized),
                }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        // Unknown and traversal ids are rejected, never served.
        let response = app
            .clone()
            .oneshot(get("/artifacts/art_missing"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let response = app
            .clone()
            .oneshot(get("/artifacts/..%2F..%2Fetc%2Fpasswd/meta"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn endpoints_answer_404_without_an_artifact_store() {
        let dir = tempfile::tempdir().unwrap();
        let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
        let runner = Runner::new(
            Arc::new(FakeModel::new(vec![])),
            ToolRegistry::new(),
            event_log.clone(),
            Arc::new(MemoryCheckpointStore::default()),
            Config {
                max_steps: 2,
                workspace_root: dir.path().to_path_buf(),
            },
        );
        let app = build_router(AppState::new(Arc::new(runner), event_log));
        for request in [
            get("/artifacts"),
            get("/artifacts/art_x"),
            get("/artifacts/art_x/meta"),
            post_json(
                "/artifacts",
                serde_json::json!({
                    "filename": "x",
                    "mime_type": "text/plain",
                    "content_text": "x",
                }),
            ),
        ] {
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
        }
    }

    #[tokio::test]
    async fn filename_is_sanitized_in_content_disposition() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(LocalArtifactStore::open(dir.path().join("artifacts")).unwrap());
        let event_log = Arc::new(JsonlEventLog::new(dir.path().join("sessions")));
        let runner = Runner::new(
            Arc::new(FakeModel::new(vec![])),
            ToolRegistry::new(),
            event_log.clone(),
            Arc::new(MemoryCheckpointStore::default()),
            Config {
                max_steps: 2,
                workspace_root: dir.path().to_path_buf(),
            },
        );
        let app = build_router(AppState::new(Arc::new(runner), event_log).with_artifacts(store));

        let response = app
            .clone()
            .oneshot(post_json(
                "/artifacts",
                serde_json::json!({
                    "filename": "evil\ndisposition.txt",
                    "mime_type": "text/plain",
                    "content_text": "x",
                }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let meta: ArtifactMeta = {
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            serde_json::from_slice(&bytes).unwrap()
        };
        let response = app
            .oneshot(get(&format!("/artifacts/{}", meta.id)))
            .await
            .unwrap();
        let disposition = response
            .headers()
            .get(header::CONTENT_DISPOSITION)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert!(!disposition.contains('\n'), "{disposition}");
        assert!(
            disposition.contains("evil_disposition.txt"),
            "{disposition}"
        );
    }
}
