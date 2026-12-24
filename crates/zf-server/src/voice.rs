//! Local-first voice input: speech-to-text status and transcription.
//!
//! * `GET /voice/status` reports whether an ASR path is available: a ready
//!   `local-asr` worker, an installed `~/.zenforge/workers/asr/.venv`, or a
//!   configured `ZENFORGE_STT_ENDPOINT`.
//! * `POST /voice/transcribe` accepts JSON `{audio_base64, language?, prompt?}`
//!   and forwards it to the `local-asr` worker (auto-starting a stopped worker
//!   when its local venv exists), else to `ZENFORGE_STT_ENDPOINT`, else
//!   answers `503` so clients fall back to native OS speech recognition.

use std::path::PathBuf;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::Deserialize;
use serde_json::{Value, json};
use zf_infra::{WorkerStartOverrides, WorkerState};

use crate::AppState;

/// Identifier of the managed local ASR worker registered by `zf-infra`.
const LOCAL_ASR_WORKER_ID: &str = "local-asr";
/// Default model reference reported when the local worker is not running.
const DEFAULT_ASR_MODEL: &str = "whisper-large-v3-turbo";
/// Body limit for the transcription route (audio payloads are large).
pub const TRANSCRIBE_BODY_LIMIT: usize = 32 * 1024 * 1024;

#[derive(Deserialize)]
pub struct TranscribeRequest {
    audio_base64: String,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
}

fn venv_installed() -> bool {
    local_asr_venv_dir().is_some_and(|venv| venv.is_dir())
}

fn local_asr_venv_dir() -> Option<PathBuf> {
    zf_core::user_home_dir().map(|home| home.join(".zenforge/workers/asr/.venv"))
}

/// Normalizes a base URL or partial path into an OpenAI-compatible
/// `/v1/audio/transcriptions` endpoint. Returns `None` for blank input.
fn normalize_stt_endpoint(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    Some(if trimmed.ends_with("/audio/transcriptions") {
        trimmed.to_string()
    } else if trimmed.ends_with("/v1") {
        format!("{trimmed}/audio/transcriptions")
    } else {
        format!("{trimmed}/v1/audio/transcriptions")
    })
}

/// `ZENFORGE_STT_ENDPOINT` when set and non-empty, normalized to the
/// OpenAI-compatible `/v1/audio/transcriptions` path.
fn remote_stt_endpoint() -> Option<String> {
    normalize_stt_endpoint(std::env::var("ZENFORGE_STT_ENDPOINT").ok().as_deref())
}

/// `GET /voice/status` — reports the active speech-to-text backend.
pub async fn status(State(state): State<AppState>) -> Json<Value> {
    let worker = state
        .infra
        .as_deref()
        .and_then(|infra| infra.workers().get(LOCAL_ASR_WORKER_ID));
    if let Some(worker) = worker
        && worker.state == WorkerState::Ready
    {
        let model = if worker.model_ref.trim().is_empty() {
            DEFAULT_ASR_MODEL.to_string()
        } else {
            worker.model_ref.clone()
        };
        return Json(json!({ "available": true, "backend": "local-asr", "model": model }));
    }
    if venv_installed() {
        return Json(json!({
            "available": true,
            "backend": "local-asr",
            "model": DEFAULT_ASR_MODEL,
        }));
    }
    if remote_stt_endpoint().is_some() {
        return Json(json!({ "available": true, "backend": "remote", "model": DEFAULT_ASR_MODEL }));
    }
    Json(json!({ "available": false, "backend": "none", "model": DEFAULT_ASR_MODEL }))
}

/// Resolves the transcription endpoint to forward to, auto-starting the
/// stopped `local-asr` worker only when its local venv exists on disk.
async fn resolve_transcription_target(
    state: &AppState,
) -> Result<(String, Option<String>), Response> {
    if let Some(infra) = state.infra.as_deref()
        && let Some(worker) = infra.workers().get(LOCAL_ASR_WORKER_ID)
    {
        if worker.state == WorkerState::Ready && !worker.endpoint.trim().is_empty() {
            return Ok((transcriptions_url(&worker.endpoint), None));
        }
        if worker.state == WorkerState::Stopped && venv_installed() {
            match infra
                .start_worker(LOCAL_ASR_WORKER_ID, Some(WorkerStartOverrides::default()))
                .await
            {
                Ok(snapshot) if snapshot.state == WorkerState::Ready => {
                    return Ok((transcriptions_url(&snapshot.endpoint), None));
                }
                Ok(snapshot) => {
                    eprintln!(
                        "[zf-server] local-asr did not reach Ready during on-demand start (state={:?})",
                        snapshot.state
                    );
                }
                Err(error) => {
                    eprintln!("[zf-server] on-demand local-asr start failed: {error}");
                }
            }
        }
    }
    if let Some(endpoint) = remote_stt_endpoint() {
        let api_key = std::env::var("ZENFORGE_STT_API_KEY")
            .ok()
            .map(|key| key.trim().to_string())
            .filter(|key| !key.is_empty());
        return Ok((endpoint, api_key));
    }
    Err(no_asr_configured())
}

fn transcriptions_url(base: &str) -> String {
    let trimmed = base.trim_end_matches('/');
    if trimmed.ends_with("/audio/transcriptions") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/v1/audio/transcriptions")
    }
}

fn no_asr_configured() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({ "error": "no local or remote ASR configured" })),
    )
        .into_response()
}

fn bad_request(message: String) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({ "error": message }))).into_response()
}

/// `POST /voice/transcribe` — transcribes base64-encoded audio.
pub async fn transcribe(
    State(state): State<AppState>,
    Json(body): Json<TranscribeRequest>,
) -> Response {
    let encoded = body.audio_base64.trim();
    if encoded.is_empty() {
        return bad_request("`audio_base64` is required".to_string());
    }
    if let Err(error) = BASE64.decode(encoded) {
        return bad_request(format!("invalid audio_base64: {error}"));
    }
    let (endpoint, api_key) = match resolve_transcription_target(&state).await {
        Ok(target) => target,
        Err(response) => return response,
    };
    let payload = json!({
        "audio_base64": encoded,
        "language": body.language.unwrap_or_else(|| "auto".to_string()),
        "prompt": body.prompt,
    });
    match forward_transcription(&endpoint, api_key.as_deref(), &payload).await {
        Ok(value) => (StatusCode::OK, Json(value)).into_response(),
        Err(error) => (StatusCode::BAD_GATEWAY, Json(json!({ "error": error }))).into_response(),
    }
}

async fn forward_transcription(
    endpoint: &str,
    api_key: Option<&str>,
    payload: &Value,
) -> Result<Value, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(|error| format!("failed to build HTTP client: {error}"))?;
    let mut request = client.post(endpoint).json(payload);
    if let Some(key) = api_key {
        request = request.bearer_auth(key);
    }
    let response = request
        .send()
        .await
        .map_err(|error| format!("ASR endpoint unreachable at {endpoint}: {error}"))?;
    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|error| format!("failed reading ASR response: {error}"))?;
    if !status.is_success() {
        return Err(format!("ASR endpoint returned HTTP {status}: {text}"));
    }
    serde_json::from_str(&text).map_err(|error| format!("ASR endpoint returned non-JSON: {error}"))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use axum::body::Body;
    use axum::http::{Request, header};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    fn post_transcribe(encoded: &str) -> Request<Body> {
        Request::builder()
            .method("POST")
            .uri("/voice/transcribe")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "audio_base64": encoded, "language": "auto" }).to_string(),
            ))
            .unwrap()
    }

    fn get_status() -> Request<Body> {
        Request::builder()
            .uri("/voice/status")
            .body(Body::empty())
            .unwrap()
    }

    async fn response_json(response: Response) -> Value {
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }

    /// Starts a stub transcription server and returns its base URL plus the
    /// list of received request bodies.
    async fn stub_asr_server() -> (String, Arc<Mutex<Vec<Value>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let received = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&received);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let sink = Arc::clone(&sink);
                tokio::spawn(async move {
                    use tokio::io::{AsyncReadExt, AsyncWriteExt};
                    let mut buffer = vec![0u8; 65536];
                    let read = stream.read(&mut buffer).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&buffer[..read]).to_string();
                    if let Some((head, body)) = request.split_once("\r\n\r\n") {
                        let content_length = head
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(body.len());
                        if body.len() < content_length {
                            let mut rest = vec![0u8; content_length - body.len()];
                            let _ = stream.read_exact(&mut rest).await;
                        }
                        if let Ok(parsed) = serde_json::from_str::<Value>(body) {
                            sink.lock().unwrap().push(parsed);
                        }
                    }
                    let reply = json!({
                        "text": "你好 ZenForge",
                        "language": "zh",
                        "backend": "mock",
                        "model": "mock-asr-v1",
                        "elapsed_ms": 3
                    });
                    let payload = reply.to_string();
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        payload.len(),
                        payload
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        (format!("http://{addr}"), received)
    }

    fn test_state() -> AppState {
        let dir = tempfile::tempdir().unwrap();
        crate::tests::demo_state(dir.path())
    }

    #[tokio::test]
    async fn status_reports_none_when_unconfigured() {
        let state = test_state();
        if remote_stt_endpoint().is_some() || venv_installed() {
            return;
        }
        let response = crate::build_router(state)
            .oneshot(get_status())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let value = response_json(response).await;
        assert_eq!(value["available"], json!(false));
        assert_eq!(value["backend"], json!("none"));
    }

    #[tokio::test]
    async fn status_reports_ready_local_asr_worker() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::tests::demo_state(dir.path());
        let (endpoint, _received) = stub_asr_server().await;
        let workers = zf_infra::WorkerManager::new();
        workers.register(zf_infra::ManagedWorkerSpec {
            id: LOCAL_ASR_WORKER_ID.to_string(),
            name: "Local ASR Worker".to_string(),
            kind: "asr-worker".to_string(),
            command: "sleep".to_string(),
            args: vec!["30".to_string()],
            cwd: None,
            env: std::collections::BTreeMap::new(),
            endpoint: endpoint.clone(),
            health_path: "/health".to_string(),
            memory_mb: 100,
            backend: zf_infra::ComputeBackend::Metal,
            model_ref: "mlx-community/whisper-large-v3-turbo".to_string(),
            capabilities: zf_infra::BackendCapabilities::mlx_lm(),
        });
        workers
            .start(LOCAL_ASR_WORKER_ID, 8_000, None)
            .await
            .unwrap();
        let manager = zf_infra::InfraManager::with_hardware(
            zf_infra::probe_local_hardware(),
            zf_infra::ModelRegistry::in_memory(zf_infra::ComputeBackend::Metal),
            workers,
        );
        let app = crate::build_router(state.with_infra(Arc::new(manager)));
        let response = app.oneshot(get_status()).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let value = response_json(response).await;
        assert_eq!(value["available"], json!(true));
        assert_eq!(value["backend"], json!("local-asr"));
        assert_eq!(
            value["model"],
            json!("mlx-community/whisper-large-v3-turbo")
        );
    }

    #[tokio::test]
    async fn status_reports_remote_when_stt_endpoint_configured() {
        assert_eq!(
            normalize_stt_endpoint(Some("http://10.0.0.5:8000")).as_deref(),
            Some("http://10.0.0.5:8000/v1/audio/transcriptions")
        );
        assert_eq!(
            normalize_stt_endpoint(Some("http://10.0.0.5:8000/v1/")).as_deref(),
            Some("http://10.0.0.5:8000/v1/audio/transcriptions")
        );
        assert_eq!(
            normalize_stt_endpoint(Some("http://10.0.0.5:8000/v1/audio/transcriptions")).as_deref(),
            Some("http://10.0.0.5:8000/v1/audio/transcriptions")
        );
        assert_eq!(normalize_stt_endpoint(Some("   ")), None);
        assert_eq!(normalize_stt_endpoint(None), None);
    }

    #[tokio::test]
    async fn transcribe_returns_503_when_unconfigured() {
        if remote_stt_endpoint().is_some() || venv_installed() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let state = crate::tests::demo_state(dir.path());
        let encoded = BASE64.encode(b"RIFF....WAVE");
        let response = crate::build_router(state)
            .oneshot(post_transcribe(&encoded))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let value = response_json(response).await;
        assert_eq!(value["error"], json!("no local or remote ASR configured"));
    }

    #[tokio::test]
    async fn transcribe_forwards_to_ready_local_asr_worker() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::tests::demo_state(dir.path());
        let (endpoint, received) = stub_asr_server().await;
        let workers = zf_infra::WorkerManager::new();
        workers.register(zf_infra::ManagedWorkerSpec {
            id: LOCAL_ASR_WORKER_ID.to_string(),
            name: "Local ASR Worker".to_string(),
            kind: "asr-worker".to_string(),
            command: "sleep".to_string(),
            args: vec!["30".to_string()],
            cwd: None,
            env: std::collections::BTreeMap::new(),
            endpoint,
            health_path: "/health".to_string(),
            memory_mb: 100,
            backend: zf_infra::ComputeBackend::Metal,
            model_ref: "mlx-community/whisper-large-v3-turbo".to_string(),
            capabilities: zf_infra::BackendCapabilities::mlx_lm(),
        });
        workers
            .start(LOCAL_ASR_WORKER_ID, 8_000, None)
            .await
            .unwrap();
        let manager = zf_infra::InfraManager::with_hardware(
            zf_infra::probe_local_hardware(),
            zf_infra::ModelRegistry::in_memory(zf_infra::ComputeBackend::Metal),
            workers,
        );
        let app = crate::build_router(state.with_infra(Arc::new(manager)));
        let encoded = BASE64.encode(b"RIFF....WAVE");
        let response = app.oneshot(post_transcribe(&encoded)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let value = response_json(response).await;
        assert_eq!(value["text"], json!("你好 ZenForge"));
        let forwarded = received.lock().unwrap().clone();
        assert_eq!(forwarded.len(), 1);
        assert_eq!(forwarded[0]["audio_base64"], json!(encoded));
    }

    #[tokio::test]
    async fn transcribe_rejects_empty_audio() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::tests::demo_state(dir.path());
        let response = crate::build_router(state)
            .oneshot(post_transcribe(""))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
}
