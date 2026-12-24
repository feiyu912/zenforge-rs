//! Opt-in desktop computer-use: screenshot and input-synthesis tools plus the
//! operator kill switch (`GET /computer/status`, `POST /computer/kill`,
//! `POST /computer/resume`).
//!
//! Every tool call consults the shared [`ComputerUseController`] first, so the
//! kill switch stops desktop access immediately even for a run already in
//! flight. Tools are only registered by the server binary when the operator
//! passed `--computer-use`; on other platforms the tools answer with a clear
//! "unsupported" error instead of silently doing nothing.
//!
//! On top of the legacy controller sits the Computer Use 2.0 kernel
//! ([`zf_computer_use::ComputerUseController`]): `GET /computer/capabilities`
//! reports permissions, mode, lease holder and VLA health; `GET/POST
//! /computer/config` reads and persists `mode`, `vla_endpoint`,
//! `remote_screenshot_consent` and `max_vla_rtt_ms` in
//! `<data_dir>/computer-config.json`; and the `desktop_vla_task` tool routes a
//! fine-grained pointer/drag task through the VLA with automatic fallback.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use async_trait::async_trait;
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use zf_computer_use::{
    BackgroundAction, ComputerAction, ComputerConfig, ComputerConfigUpdate, ComputerError,
    ComputerUseSession, DesktopRuntime, HttpVlmPolicyBackend, PassthroughPerceptionBackend,
    SessionConfig, SessionCoordinator, SessionHandle, SessionId, SessionSnapshot, SessionState,
    default_runtime, is_sensitive_action,
};
use zf_core::{Result, ZfError};
use zf_store::LocalArtifactStore;
use zf_tools::Tool;

use crate::AppState;
use crate::model_config::{ModelConfigManager, OPENCODE_PUBLIC_KEY, ProviderKind};

/// File name of the persisted computer-use configuration inside the data dir.
pub const COMPUTER_CONFIG_FILE: &str = "computer-config.json";

/// Shared kill-switch state for desktop computer-use tools and HTTP routes.
pub struct ComputerUseController {
    enabled: bool,
    browser_enabled: bool,
    killed: AtomicBool,
}

impl ComputerUseController {
    /// Creates a controller; `enabled` mirrors the `--computer-use` flag and
    /// is reported verbatim by `GET /computer/status`.
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            browser_enabled: false,
            killed: AtomicBool::new(false),
        }
    }

    /// Marks whether the browser automation surface (`--browser`) is active,
    /// reported by `GET /computer/status`.
    pub fn with_browser(mut self, browser_enabled: bool) -> Self {
        self.browser_enabled = browser_enabled;
        self
    }

    /// Whether the operator opted into desktop computer-use at startup.
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Whether the operator opted into browser automation at startup.
    pub fn browser_enabled(&self) -> bool {
        self.browser_enabled
    }

    /// Whether the operator has engaged the kill switch.
    pub fn is_killed(&self) -> bool {
        self.killed.load(Ordering::SeqCst)
    }

    /// Engages the kill switch: every subsequent desktop tool call is refused.
    pub fn kill(&self) {
        self.killed.store(true, Ordering::SeqCst);
    }

    /// Releases the kill switch, re-enabling desktop tool calls.
    pub fn resume(&self) {
        self.killed.store(false, Ordering::SeqCst);
    }
}

/// Owns the Computer Use 2.0 kernel controller, its persisted config file and
/// the live `desktop_vla_task` routing state for one server instance.
///
/// The kernel controller shares its [`zf_computer_use::KillSwitch`] with the
/// legacy [`ComputerUseController`] through [`CrossKillSwitch`]: engaging
/// either `POST /computer/kill` stops both the discrete tools and any VLA
/// loop.
pub struct VlaRuntime {
    controller: zf_computer_use::ComputerUseController,
    legacy: Arc<ComputerUseController>,
    path: PathBuf,
    infra: OnceLock<Arc<zf_infra::InfraManager>>,
    active_session: Mutex<Option<SessionHandle>>,
    last_session_snapshot: Mutex<Option<SessionSnapshot>>,
}

impl VlaRuntime {
    /// Loads `<data_dir>/computer-config.json` (or defaults), builds the
    /// kernel controller around the host desktop runtime, and links its kill
    /// switch to `legacy`.
    pub fn load(data_dir: &Path, legacy: Arc<ComputerUseController>) -> Self {
        let (config, path) = load_config(data_dir);
        let enabled = legacy.is_enabled();
        let kill_switch = zf_computer_use::KillSwitch::new();
        kill_switch_engage_if(&kill_switch, legacy.is_killed());
        let controller = zf_computer_use::ComputerUseController::new(default_runtime(), enabled)
            .with_kill_switch(kill_switch)
            .with_config(config);
        Self {
            controller,
            legacy,
            path,
            infra: OnceLock::new(),
            active_session: Mutex::new(None),
            last_session_snapshot: Mutex::new(None),
        }
    }

    /// Builds an in-memory runtime (no config file) around the host runtime.
    pub fn in_memory(legacy: Arc<ComputerUseController>) -> Self {
        let enabled = legacy.is_enabled();
        let controller = zf_computer_use::ComputerUseController::new(default_runtime(), enabled);
        let path = PathBuf::new();
        Self {
            controller,
            legacy,
            path,
            infra: OnceLock::new(),
            active_session: Mutex::new(None),
            last_session_snapshot: Mutex::new(None),
        }
    }

    /// Registers a running `ComputerUseSession` so HTTP routes can steer,
    /// stop and inspect it.
    pub fn set_active_session(&self, handle: SessionHandle) {
        *self
            .active_session
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(handle);
    }

    /// Clears the active session slot and records its terminal snapshot.
    pub fn clear_active_session(&self, final_snapshot: Option<SessionSnapshot>) {
        *self
            .active_session
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        if let Some(snapshot) = final_snapshot {
            *self
                .last_session_snapshot
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(snapshot);
        }
    }

    /// The live session's snapshot when a session is active, otherwise the
    /// snapshot of the most recently finished session.
    pub fn session_snapshot(&self) -> Option<SessionSnapshot> {
        let active = self
            .active_session
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(SessionHandle::snapshot);
        active.or_else(|| {
            self.last_session_snapshot
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        })
    }

    /// Queues `msg` as a steering update for the active session. Returns
    /// whether the session accepted it.
    pub fn steer_active_session(&self, msg: &str) -> bool {
        self.active_session
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(|handle| handle.steer(msg))
    }

    /// Requests the active session stop at its next safe point. Returns
    /// whether a session was active to stop.
    pub fn stop_active_session(&self) -> bool {
        self.active_session
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(SessionHandle::stop)
    }

    /// Whether a `ComputerUseSession` is currently registered as active.
    pub fn has_active_session(&self) -> bool {
        self.active_session
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    /// Attaches the AI infrastructure manager so `desktop_vla_task` can
    /// auto-start the managed `local-vla` (Dexter-1) worker on demand.
    pub fn attach_infra(&self, infra: Arc<zf_infra::InfraManager>) {
        let _ = self.infra.set(infra);
    }

    /// Ensures the managed `local-vla` worker is running when computer-use is
    /// configured for `Auto` or `LocalVla` and targets the local worker.
    pub async fn ensure_local_vla_started(&self) {
        let cfg = self.config();
        if matches!(
            cfg.mode,
            zf_computer_use::ComputerMode::Traditional | zf_computer_use::ComputerMode::RemoteVla
        ) {
            return;
        }
        let Some(infra) = self.infra.get() else {
            return;
        };
        let Some(worker) = infra.workers().get("local-vla") else {
            return;
        };
        if worker.state == zf_infra::WorkerState::Ready {
            return;
        }
        let endpoint_is_local = cfg.vla_endpoint.is_empty()
            || cfg.vla_endpoint.trim_end_matches('/') == worker.endpoint.trim_end_matches('/');
        if !endpoint_is_local {
            return;
        }
        eprintln!("[zf-server] auto-starting local-vla worker on demand for desktop_vla_task");
        match infra.start_worker("local-vla", None).await {
            Ok(snapshot) if snapshot.state == zf_infra::WorkerState::Ready => {
                if cfg.vla_endpoint.trim_end_matches('/') != snapshot.endpoint.trim_end_matches('/')
                {
                    let _ = self
                        .apply(ComputerConfigUpdate {
                            vla_endpoint: Some(snapshot.endpoint),
                            ..Default::default()
                        })
                        .await;
                }
            }
            Ok(snapshot) => {
                eprintln!(
                    "[zf-server] local-vla worker did not reach Ready during on-demand start (state={:?})",
                    snapshot.state
                );
            }
            Err(error) => {
                eprintln!("[zf-server] on-demand local-vla start failed: {error}");
            }
        }
    }

    /// The kernel controller.
    pub fn controller(&self) -> &zf_computer_use::ComputerUseController {
        &self.controller
    }

    /// Live config snapshot.
    pub fn config(&self) -> ComputerConfig {
        self.controller.config()
    }

    /// Whether the kill switch is engaged (checks the legacy switch so a
    /// `POST /computer/kill` stops VLA routing even when only the legacy
    /// controller holds the flag).
    pub fn is_killed(&self) -> bool {
        self.legacy.is_killed() || self.controller.is_killed()
    }

    /// Engages or releases the shared kill switch and persists nothing (the
    /// switch is runtime-only).
    pub fn set_killed(&self, killed: bool) {
        if killed {
            self.legacy.kill();
            self.controller.kill_switch().engage();
        } else {
            self.legacy.resume();
            self.controller.kill_switch().release();
        }
    }

    /// Validates and applies a partial config update, persists it, and
    /// returns the new snapshot.
    pub async fn apply(
        &self,
        update: ComputerConfigUpdate,
    ) -> std::result::Result<ComputerConfig, String> {
        let parsed = ComputerConfigUpdate {
            mode: update.mode.clone(),
            vla_endpoint: update.vla_endpoint.clone(),
            remote_screenshot_consent: update.remote_screenshot_consent,
            max_vla_rtt_ms: update.max_vla_rtt_ms,
            dry_run: update.dry_run,
            vlm_thinking: update.vlm_thinking,
        };
        let updated = self
            .controller
            .apply_config(parsed)
            .map_err(|error| error.to_string())?;
        self.persist(&updated).await?;
        Ok(updated)
    }

    async fn persist(&self, config: &ComputerConfig) -> std::result::Result<(), String> {
        if self.path.as_os_str().is_empty() {
            return Ok(());
        }
        write_config(&self.path, config).await
    }
}

/// Engages a fresh [`zf_computer_use::KillSwitch`] when the legacy switch
/// already starts killed.
fn kill_switch_engage_if(switch: &zf_computer_use::KillSwitch, killed: bool) {
    if killed {
        switch.engage();
    }
}

/// Loads `<data_dir>/computer-config.json` when present, falling back to
/// defaults on a missing or malformed file.
fn load_config(data_dir: &Path) -> (ComputerConfig, PathBuf) {
    let path = data_dir.join(COMPUTER_CONFIG_FILE);
    match std::fs::read(&path) {
        Ok(bytes) => match serde_json::from_slice::<ComputerConfig>(&bytes) {
            Ok(config) => (config, path),
            Err(error) => {
                eprintln!(
                    "ignoring malformed {}: {error}; using defaults",
                    path.display()
                );
                (ComputerConfig::default(), path)
            }
        },
        Err(_) => (ComputerConfig::default(), path),
    }
}

/// Writes the config to disk (creating the data dir as needed) and restricts
/// the file to the owner on Unix.
async fn write_config(path: &Path, config: &ComputerConfig) -> std::result::Result<(), String> {
    let bytes = serde_json::to_vec_pretty(config)
        .map_err(|error| format!("serialize computer config: {error}"))?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|error| format!("create data dir: {error}"))?;
    }
    tokio::fs::write(path, bytes)
        .await
        .map_err(|error| format!("write {}: {error}", path.display()))?;
    restrict_permissions(path).map_err(|error| format!("chmod {}: {error}", path.display()))?;
    Ok(())
}

#[cfg(unix)]
fn restrict_permissions(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn restrict_permissions(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

/// `GET /computer/status` — reports the switch state and host platform.
pub(crate) async fn status(State(state): State<AppState>) -> Json<Value> {
    let controller = &state.computer_use;
    let killed = state
        .computer_vla
        .as_ref()
        .map(|vla| vla.is_killed())
        .unwrap_or_else(|| controller.is_killed());
    Json(json!({
        "enabled": controller.is_enabled(),
        "killed": killed,
        "browser_enabled": controller.browser_enabled(),
        "platform": std::env::consts::OS,
    }))
}

/// `POST /computer/screenshot` — captures the desktop on request.
///
/// `400` when desktop computer-use is disabled, `409` when the kill switch is
/// engaged, `500` when the captures or the artifact store fails, and `200`
/// with `{ ok, output, artifact_id, url }` on success.
pub(crate) async fn screenshot(State(state): State<AppState>) -> Response {
    let controller = &state.computer_use;
    if !controller.is_enabled() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "desktop computer-use is disabled" })),
        )
            .into_response();
    }
    if controller.is_killed() {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "desktop computer-use is stopped by the kill switch; resume it first"
            })),
        )
            .into_response();
    }
    let Some(artifacts) = state.artifacts.clone() else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "artifact store is not configured" })),
        )
            .into_response();
    };
    let tool = DesktopScreenshotTool::new(Arc::clone(controller), artifacts);
    match tool.call(json!({})).await {
        Ok(output) => {
            let artifact_id = artifact_id_from_output(&output).unwrap_or_default();
            let url = if artifact_id.is_empty() {
                String::new()
            } else {
                format!("/artifacts/{artifact_id}")
            };
            Json(json!({
                "ok": true,
                "output": output,
                "artifact_id": artifact_id,
                "url": url,
            }))
            .into_response()
        }
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": error.to_string() })),
        )
            .into_response(),
    }
}

/// Extracts the artifact id from a tool's `[artifact:<kind> id=... url=...
/// ...]` reference, or `None` when the output carries no such marker.
fn artifact_id_from_output(output: &str) -> Option<String> {
    let start = output.find("[artifact:")?;
    let rest = &output[start..];
    let end = rest.find(']')?;
    let inner = &rest[..end];
    inner
        .split_whitespace()
        .find_map(|token| token.strip_prefix("id="))
        .map(str::to_string)
}

/// `POST /computer/kill` — engages the kill switch.
pub(crate) async fn kill(State(state): State<AppState>) -> Json<Value> {
    let controller = &state.computer_use;
    controller.kill();
    if let Some(vla) = state.computer_vla.as_ref() {
        vla.set_killed(true);
    }
    Json(json!({
        "enabled": controller.is_enabled(),
        "killed": controller.is_killed(),
    }))
}

/// `POST /computer/resume` — releases the kill switch.
pub(crate) async fn resume(State(state): State<AppState>) -> Json<Value> {
    let controller = &state.computer_use;
    controller.resume();
    if let Some(vla) = state.computer_vla.as_ref() {
        vla.set_killed(false);
    }
    Json(json!({
        "enabled": controller.is_enabled(),
        "killed": controller.is_killed(),
    }))
}

/// `GET /computer/capabilities` — platform, permissions, mode, lease holder,
/// kill-switch state, VLA endpoint health and latency budget.
pub(crate) async fn capabilities(State(state): State<AppState>) -> Response {
    let Some(vla) = state.computer_vla.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "computer-use kernel is not managed" })),
        )
            .into_response();
    };
    let mut report = vla.controller().capability_report().await;
    report.killed = vla.is_killed();
    Json(report).into_response()
}

/// `GET /computer/config` — live `mode`, `vla_endpoint`,
/// `remote_screenshot_consent` and `max_vla_rtt_ms`.
pub(crate) async fn get_config(State(state): State<AppState>) -> Response {
    let Some(vla) = state.computer_vla.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "computer-use kernel is not managed" })),
        )
            .into_response();
    };
    Json(vla.config()).into_response()
}

/// `POST /computer/config` — validates, applies and persists a partial
/// config update. `400` on bad input.
pub(crate) async fn set_config(
    State(state): State<AppState>,
    Json(body): Json<ComputerConfigUpdate>,
) -> Response {
    let Some(vla) = state.computer_vla.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "computer-use kernel is not managed" })),
        )
            .into_response();
    };
    match vla.apply(body).await {
        Ok(config) => Json(config).into_response(),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": error.to_string() })),
        )
            .into_response(),
    }
}

/// `GET /computer/session` — reports whether a `ComputerUseSession` is active
/// and the latest snapshot (live when running, otherwise the last finished).
pub(crate) async fn session_status(State(state): State<AppState>) -> Json<Value> {
    let Some(vla) = state.computer_vla.as_ref() else {
        return Json(json!({ "active": false, "session": null }));
    };
    let active = vla
        .active_session
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .is_some();
    let session = vla.session_snapshot();
    Json(json!({ "active": active, "session": session }))
}

/// `POST /computer/session/steer` — forwards an operator steering message to
/// the active session. `202` when accepted, `409` when no session is active,
/// `400` when the message is blank.
pub(crate) async fn session_steer(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Response {
    let text = ["prompt", "message"]
        .iter()
        .find_map(|key| body.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let Some(text) = text else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "missing non-empty `prompt` or `message`" })),
        )
            .into_response();
    };
    let steered = state
        .computer_vla
        .as_ref()
        .is_some_and(|vla| vla.steer_active_session(&text));
    if steered {
        (
            StatusCode::ACCEPTED,
            Json(json!({ "ok": true, "steered": true })),
        )
            .into_response()
    } else {
        (
            StatusCode::CONFLICT,
            Json(json!({
                "ok": false,
                "steered": false,
                "error": "no active computer-use session"
            })),
        )
            .into_response()
    }
}

/// `POST /computer/session/stop` — requests the active session stop.
pub(crate) async fn session_stop(State(state): State<AppState>) -> Json<Value> {
    let stopped = state
        .computer_vla
        .as_ref()
        .is_some_and(|vla| vla.stop_active_session());
    Json(json!({ "ok": true, "stopped": stopped }))
}

/// Resolves the VLM endpoint + model + optional API key: an explicit
/// `vlm_endpoint` wins, then a ready `local-vlm` managed worker, then
/// `ZENFORGE_VLM_ENDPOINT`, then the active OpenAI-compatible chat model.
fn resolve_vlm_from(
    infra: Option<&zf_infra::InfraManager>,
    model_config: Option<&ModelConfigManager>,
    explicit_endpoint: Option<&str>,
    explicit_model: Option<&str>,
) -> Option<(String, String, Option<String>)> {
    let explicit_endpoint = explicit_endpoint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let explicit_model = explicit_model
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(endpoint) = explicit_endpoint {
        return Some((
            endpoint,
            explicit_model.unwrap_or_else(default_vlm_model),
            None,
        ));
    }
    if let Some(infra) = infra
        && let Some(worker) = infra.workers().get("local-vlm")
        && worker.state == zf_infra::WorkerState::Ready
        && !worker.endpoint.trim().is_empty()
    {
        let model = explicit_model.unwrap_or_else(|| {
            if worker.model_ref.trim().is_empty() {
                default_vlm_model()
            } else {
                worker.model_ref.clone()
            }
        });
        return Some((worker.endpoint, model, None));
    }
    if let Some(endpoint) = std::env::var("ZENFORGE_VLM_ENDPOINT")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    {
        return Some((
            endpoint,
            explicit_model.unwrap_or_else(default_vlm_model),
            None,
        ));
    }
    active_chat_model_vlm(model_config, explicit_model.as_deref())
}

/// Resolves the active OpenAI-compatible chat model (OpenCode / OpenAI) as a
/// VLM fallback `(endpoint, model, api_key)`.
///
/// Returns `None` for the `Fake` and `Anthropic` providers, which are not
/// OpenAI chat-completions wire format.
fn active_chat_model_vlm(
    model_config: Option<&ModelConfigManager>,
    explicit_model: Option<&str>,
) -> Option<(String, String, Option<String>)> {
    let cfg = model_config?.snapshot();
    match cfg.provider {
        ProviderKind::Openai | ProviderKind::Opencode => {}
        ProviderKind::Fake | ProviderKind::Anthropic => return None,
    }
    let endpoint = {
        let base_url = cfg.base_url.trim();
        if base_url.is_empty() {
            cfg.provider.default_base_url().to_string()
        } else {
            base_url.to_string()
        }
    };
    let model = explicit_model
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let configured = cfg.model.trim();
            if configured.is_empty() {
                cfg.provider.default_model().to_string()
            } else {
                configured.to_string()
            }
        });
    let api_key = {
        let key = cfg.api_key.trim();
        if !key.is_empty() {
            Some(key.to_string())
        } else if cfg.provider == ProviderKind::Opencode {
            Some(OPENCODE_PUBLIC_KEY.to_string())
        } else {
            None
        }
    };
    Some((endpoint, model, api_key))
}

/// Ensures the managed `local-vlm` worker is running when no explicit
/// `vlm_endpoint` was passed.
///
/// A stopped `local-vlm` worker is auto-started only when
/// `ZENFORGE_AUTO_START_LOCAL_VLM` is truthy or when the process has no
/// ambient `ZENFORGE_VLM_ENDPOINT` and no active OpenAI-compatible chat
/// model (see [`should_auto_start_local_vlm`]).
/// Returns the ready worker's endpoint + model, or `None`.
async fn ensure_local_vlm(
    infra: Option<&zf_infra::InfraManager>,
    model_config: Option<&ModelConfigManager>,
    explicit_endpoint: Option<&str>,
    explicit_model: Option<&str>,
) -> Option<(String, String, Option<String>)> {
    let explicit = explicit_endpoint
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());
    if explicit {
        return None;
    }
    let infra = infra?;
    let worker = infra.workers().get("local-vlm")?;
    if worker.endpoint.trim().is_empty() {
        return None;
    }
    if worker.state == zf_infra::WorkerState::Stopped {
        let auto_start_flag = std::env::var("ZENFORGE_AUTO_START_LOCAL_VLM")
            .is_ok_and(|value| matches!(value.trim(), "1" | "true" | "yes" | "on"));
        let ambient_endpoint = std::env::var("ZENFORGE_VLM_ENDPOINT").ok();
        let active_chat_model = active_chat_model_vlm(model_config, None).is_some();
        if should_auto_start_local_vlm(
            &worker.state,
            auto_start_flag,
            ambient_endpoint.as_deref(),
            active_chat_model,
        ) {
            eprintln!(
                "[zf-server] auto-starting local-vlm worker on demand for desktop_session_task"
            );
            match infra.start_worker("local-vlm", None).await {
                Ok(snapshot) if snapshot.state == zf_infra::WorkerState::Ready => {}
                Ok(snapshot) => {
                    eprintln!(
                        "[zf-server] local-vlm worker did not reach Ready during on-demand start (state={:?})",
                        snapshot.state
                    );
                    return None;
                }
                Err(error) => {
                    eprintln!("[zf-server] on-demand local-vlm start failed: {error}");
                    return None;
                }
            }
        }
    }
    let worker = infra.workers().get("local-vlm")?;
    if worker.state != zf_infra::WorkerState::Ready || worker.endpoint.trim().is_empty() {
        return None;
    }
    let explicit_model = explicit_model
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let model = explicit_model.unwrap_or_else(|| {
        if worker.model_ref.trim().is_empty() {
            default_vlm_model()
        } else {
            worker.model_ref.clone()
        }
    });
    Some((worker.endpoint, model, None))
}

/// Builds a single-pass VLM [`ComputerUseSession`] from the resolved endpoint,
/// model and optional API key, configured with `max_steps` and
/// `max_duration_ms`. Shared by `desktop_session_task` and
/// `POST /computer/session/start`.
#[allow(clippy::too_many_arguments)]
fn build_vlm_session(
    vla: &VlaRuntime,
    goal: &str,
    endpoint: String,
    model: String,
    api_key: Option<String>,
    max_steps: usize,
    max_duration_ms: u64,
    thinking: bool,
) -> ComputerUseSession {
    // Thinking mode burns reasoning tokens before emitting content, so give it
    // a longer timeout and a larger completion budget than fast mode.
    let timeout_ms = vla
        .config()
        .max_vla_rtt_ms
        .max(if thinking { 45_000 } else { 15_000 });
    let perception: Arc<dyn zf_computer_use::PerceptionBackend> =
        Arc::new(PassthroughPerceptionBackend::new("single-pass"));
    let mut policy = HttpVlmPolicyBackend::new("http-vlm-policy", endpoint, model, timeout_ms)
        .with_thinking(thinking)
        .with_max_tokens(if thinking { 4096 } else { 320 });
    if let Some(key) = api_key {
        policy = policy.with_api_key(key);
    }
    let policy: Arc<dyn zf_computer_use::PolicyBackend> = Arc::new(policy);

    ComputerUseSession::new(
        default_runtime(),
        perception,
        policy,
        SessionCoordinator::new(),
        vla.controller().kill_switch().clone(),
    )
    .with_config(
        SessionConfig::new(goal)
            .with_max_steps(max_steps)
            .with_max_duration_ms(max_duration_ms)
            .with_frame_interval_ms(40)
            .with_pause_on_user_mouse(true)
            .with_max_consecutive_policy_errors(3),
    )
}

/// `POST /computer/session/start` — launches a [`ComputerUseSession`] directly
/// against the VLM without going through the outer coding agent.
///
/// `404` when the kernel controller is not managed, `400` on an empty goal,
/// disabled computer-use or an unconfirmed sensitive goal, `409` on an active
/// kill switch or when a session is already running, `503` when no VLM endpoint
/// can be resolved, and `202` with `{ ok, session_id, goal }` once spawned.
pub async fn session_start(
    State(state): State<AppState>,
    Json(body): Json<SessionStartRequest>,
) -> Response {
    let Some(vla) = state.computer_vla.as_ref() else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "computer-use kernel is not managed" })),
        )
            .into_response();
    };
    let goal = body.goal.trim().to_string();
    if goal.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "missing non-empty string field `goal`" })),
        )
            .into_response();
    }
    if !vla.controller().is_enabled() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "desktop computer-use is disabled" })),
        )
            .into_response();
    }
    if let Some(marker) = is_sensitive_action(&goal, None, None)
        && body.confirmed != Some(true)
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": format!(
                    "sensitive goal `{marker}` requires explicit confirmation; retry with `\"confirmed\": true`"
                )
            })),
        )
            .into_response();
    }
    if vla.is_killed() {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "desktop computer-use is stopped by the kill switch; resume it first"
            })),
        )
            .into_response();
    }
    if vla.has_active_session() {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": "a computer-use session is already active" })),
        )
            .into_response();
    }
    let explicit_endpoint = std::env::var("ZENFORGE_VLM_ENDPOINT")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let infra = state.infra.as_deref();
    let model_config = state.model_config.as_ref();
    let local_vlm = ensure_local_vlm(infra, model_config, None, None).await;
    let Some((endpoint, model, api_key)) = local_vlm
        .or_else(|| resolve_vlm_from(infra, model_config, explicit_endpoint.as_deref(), None))
    else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "error": "no vision (VLM) endpoint available; start a `local-vlm` worker, set ZENFORGE_VLM_ENDPOINT, or configure an OpenAI-compatible chat model"
            })),
        )
            .into_response();
    };
    let max_steps = body.max_steps.unwrap_or(10_000);
    let max_duration_ms = body.max_duration_s.unwrap_or(0).saturating_mul(1000);
    let thinking = body.thinking.unwrap_or(vla.config().vlm_thinking);
    let session = build_vlm_session(
        vla.as_ref(),
        &goal,
        endpoint,
        model,
        api_key,
        max_steps,
        max_duration_ms,
        thinking,
    );
    let session_id = session.session_id().0.clone();
    let handle = session.handle();
    vla.set_active_session(handle);
    let vla_for_task = Arc::clone(vla);
    let goal_for_response = goal.clone();
    tokio::spawn(async move {
        let snapshot = session.run().await;
        vla_for_task.clear_active_session(Some(snapshot));
    });
    (
        StatusCode::ACCEPTED,
        Json(json!({ "ok": true, "session_id": session_id, "goal": goal_for_response })),
    )
        .into_response()
}

/// Request body for `POST /computer/session/start`.
#[derive(Debug, Clone, Deserialize)]
pub struct SessionStartRequest {
    pub goal: String,
    pub max_steps: Option<usize>,
    pub max_duration_s: Option<u64>,
    pub confirmed: Option<bool>,
    pub thinking: Option<bool>,
}

/// Shared pre-flight check: refuse when the kill switch is engaged or when
/// the host platform has no desktop backend.
fn guard(controller: &ComputerUseController) -> Result<()> {
    if controller.is_killed() {
        return Err(ZfError::Tool(
            "desktop computer-use is stopped by the kill switch; resume it from the console \
             (POST /computer/resume) before trying again"
                .into(),
        ));
    }
    Ok(())
}

/// Location of the macOS system capture utility.
const SCREENCAPTURE: &str = "/usr/sbin/screencapture";

/// Failure message for a `screencapture` call that exited non-zero, with the
/// macOS permission step needed to make it succeed.
fn screencapture_error(stderr: &str) -> String {
    format!(
        "screencapture failed: {}. Grant Screen Recording permission in macOS System Settings -> Privacy & Security -> Screen Recording for your terminal / ZenForge app, then retry.",
        stderr.trim()
    )
}

/// Failure message for an `osascript` call that exited non-zero, adding the
/// Accessibility guidance when the script was denied permission.
#[cfg(test)]
fn osascript_error(stderr: &str) -> String {
    let detail = stderr.trim();
    let lower = detail.to_ascii_lowercase();
    let hint = if lower.contains("not allowed")
        || lower.contains("assistive")
        || lower.contains("accessibility")
        || lower.contains("no permission")
        || lower.contains("-1743")
    {
        " Grant Accessibility permission in macOS System Settings -> Privacy & Security -> Accessibility for your terminal / ZenForge app, then retry."
    } else {
        ""
    };
    format!("osascript failed: {detail}{hint}")
}

/// Captures the desktop to a PNG and stores it in the local artifact store.
pub struct DesktopScreenshotTool {
    controller: Arc<ComputerUseController>,
    artifacts: Arc<LocalArtifactStore>,
}

impl DesktopScreenshotTool {
    pub fn new(controller: Arc<ComputerUseController>, artifacts: Arc<LocalArtifactStore>) -> Self {
        Self {
            controller,
            artifacts,
        }
    }
}

#[async_trait]
impl Tool for DesktopScreenshotTool {
    fn name(&self) -> &str {
        "desktop_screenshot"
    }

    fn description(&self) -> &str {
        "Capture the current desktop screen as a PNG and return a compact artifact reference."
    }

    fn parameters_schema(&self) -> Value {
        json!({ "type": "object", "properties": {} })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn call(&self, _args: Value) -> Result<String> {
        guard(&self.controller)?;
        if std::env::consts::OS != "macos" {
            return Err(ZfError::Tool(format!(
                "desktop_screenshot requires macOS (host is {})",
                std::env::consts::OS
            )));
        }

        let tmp = std::env::temp_dir().join(format!(
            "zf-screenshot-{}.png",
            uuid::Uuid::now_v7().simple()
        ));
        let output = tokio::process::Command::new(SCREENCAPTURE)
            .arg("-x")
            .arg(&tmp)
            .output()
            .await
            .map_err(|error| ZfError::Tool(format!("failed to run screencapture: {error}")))?;
        if !output.status.success() {
            let _ = std::fs::remove_file(&tmp);
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(ZfError::Tool(screencapture_error(&stderr)));
        }
        let bytes = tokio::fs::read(&tmp)
            .await
            .map_err(|error| ZfError::Tool(format!("failed to read screenshot: {error}")))?;
        let _ = std::fs::remove_file(&tmp);

        let active_run_id = crate::active_parent_run_id();
        let meta = self
            .artifacts
            .put(
                &bytes,
                "image/png",
                "desktop-screenshot.png",
                active_run_id.as_deref(),
            )
            .map_err(|error| ZfError::Tool(format!("failed to store screenshot: {error}")))?;
        Ok(format!(
            "[artifact:image id={} url=/artifacts/{} mime=image/png bytes={}]\n\
             (Note: for interactive visual desktop control — clicking webpage/app UI, popups/X \
             close icons, or playing games on screen — call `desktop_session_task`.)",
            meta.id,
            meta.id,
            bytes.len()
        ))
    }
}

/// Synthesizes one desktop input action (click, type, key, scroll) through the
/// shared [`zf_computer_use::MacOsRuntime`] (native CoreGraphics pointer/scroll
/// events and System Events keyboard synthesis).
pub struct DesktopActionTool {
    controller: Arc<ComputerUseController>,
    vla: Option<Arc<VlaRuntime>>,
}

impl DesktopActionTool {
    pub fn new(controller: Arc<ComputerUseController>) -> Self {
        Self {
            controller,
            vla: None,
        }
    }

    /// Also consults the shared Computer Use 2.0 kernel for `dry_run` previews.
    pub fn with_vla(mut self, vla: Arc<VlaRuntime>) -> Self {
        self.vla = Some(vla);
        self
    }

    /// Whether actions should be previewed instead of executed.
    fn dry_run(&self) -> bool {
        self.vla
            .as_ref()
            .map(|vla| vla.config().dry_run)
            .unwrap_or(false)
    }

    /// Builds the structured dry-run preview for a reviewed action.
    fn preview(&self, action: &str, args: &Value) -> String {
        let target = json!({
            "x": args.get("x"),
            "y": args.get("y"),
            "text": args.get("text"),
            "key": args.get("key"),
            "dx": args.get("dx"),
            "dy": args.get("dy"),
            "url": args.get("url"),
            "app": args.get("app"),
        });
        json!({
            "dry_run": true,
            "planned_action": action,
            "target": target,
            "executed": false,
        })
        .to_string()
    }

    /// Validates the `action` type and `args` into one [`ComputerAction`] for
    /// the shared desktop runtime. Successful calls return the normalized
    /// action name alongside the action.
    fn build_computer_action<'a>(
        &self,
        action: &'a str,
        args: &Value,
    ) -> Result<(&'a str, ComputerAction)> {
        let x = || required_int(args, "x").and_then(int_to_i32("x"));
        let y = || required_int(args, "y").and_then(int_to_i32("y"));
        match action {
            "click" => Ok((action, ComputerAction::Click { x: x()?, y: y()? })),
            "double_click" => Ok((action, ComputerAction::DoubleClick { x: x()?, y: y()? })),
            "right_click" => Ok((action, ComputerAction::RightClick { x: x()?, y: y()? })),
            "move" => Ok((action, ComputerAction::Move { x: x()?, y: y()? })),
            "scroll" => {
                let dx = optional_int(args, "dx")?.unwrap_or(0);
                let dy = optional_int(args, "dy")?.unwrap_or(0);
                if dx == 0 && dy == 0 {
                    return Err(ZfError::Tool(
                        "`scroll` requires a non-zero `dx` or `dy`".into(),
                    ));
                }
                let dx = int_to_i32("dx")(dx)?;
                let dy = int_to_i32("dy")(dy)?;
                Ok((action, ComputerAction::Scroll { dx, dy }))
            }
            "type" => {
                let text = args
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        ZfError::Tool("`type` requires non-empty string field `text`".into())
                    })?;
                Ok((
                    action,
                    ComputerAction::TypeText {
                        text: text.to_string(),
                    },
                ))
            }
            "key" => {
                let key = args
                    .get("key")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        ZfError::Tool("`key` requires non-empty string field `key`".into())
                    })?;
                Ok((
                    action,
                    ComputerAction::KeyCombo {
                        keys: vec![key.to_string()],
                    },
                ))
            }
            "open_url" => {
                let url = args
                    .get("url")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        ZfError::Tool("`open_url` requires non-empty string field `url`".into())
                    })?;
                zf_computer_use::validate_open_url(url)
                    .map_err(|error| ZfError::Tool(error.to_string()))?;
                Ok((
                    action,
                    ComputerAction::OpenUrl {
                        url: url.to_string(),
                    },
                ))
            }
            "open_app" => {
                let app = args
                    .get("app")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        ZfError::Tool("`open_app` requires non-empty string field `app`".into())
                    })?;
                zf_computer_use::validate_open_app(app)
                    .map_err(|error| ZfError::Tool(error.to_string()))?;
                Ok((
                    action,
                    ComputerAction::OpenApp {
                        app: app.to_string(),
                    },
                ))
            }
            other => Err(ZfError::Tool(format!(
                "unsupported desktop action `{other}` (expected click|double_click|right_click|\
                 move|type|key|scroll|open_url|open_app)"
            ))),
        }
    }

    /// Executes one validated action through the shared desktop runtime.
    async fn execute_computer_action(
        &self,
        action: &str,
        computer_action: &ComputerAction,
    ) -> Result<String> {
        let runtime = zf_computer_use::MacOsRuntime::new();
        let receipt = runtime
            .execute(computer_action)
            .await
            .map_err(|error| ZfError::Tool(error.to_string()))?;
        Ok(json!({
            "ok": true,
            "action": action,
            "elapsed_ms": receipt.elapsed_ms,
        })
        .to_string())
    }
}

#[async_trait]
impl Tool for DesktopActionTool {
    fn name(&self) -> &str {
        "desktop_action"
    }

    fn description(&self) -> &str {
        "Send one desktop action: click, double_click, right_click, move, type, key, scroll, \
         open_url, or open_app. Key combos use `+` (e.g. `cmd+l`, `cmd+shift+t`). \
         Use `open_url` or `open_app` to launch/focus a browser or desktop app instead of \
         `shell`, because `shell` is sandboxed."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": [
                        "click",
                        "double_click",
                        "right_click",
                        "move",
                        "type",
                        "key",
                        "scroll",
                        "open_url",
                        "open_app"
                    ],
                    "description": "Input action to perform"
                },
                "x": { "type": "integer", "description": "Screen X coordinate (click/double_click/right_click/move)" },
                "y": { "type": "integer", "description": "Screen Y coordinate (click/double_click/right_click/move)" },
                "text": { "type": "string", "description": "Text to type (type)" },
                "key": { "type": "string", "description": "Key name, character or `+`-delimited combo to press (key), e.g. `return`, `escape`, `cmd+l`, `cmd+shift+t`" },
                "dx": { "type": "integer", "description": "Horizontal scroll delta (scroll)" },
                "dy": { "type": "integer", "description": "Vertical scroll delta (scroll)" },
                "url": { "type": "string", "description": "http:// or https:// URL to open in the default browser (open_url)" },
                "app": { "type": "string", "description": "Application name to launch or bring to the front (open_app)" },
                "confirmed": {
                    "type": "boolean",
                    "description": "Explicit operator confirmation required for sensitive actions (delete/pay/purchase/checkout/rm -rf/…)"
                }
            },
            "required": ["action"]
        })
    }

    async fn call(&self, args: Value) -> Result<String> {
        guard(&self.controller)?;
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ZfError::Tool("missing string field `action`".into()))?;
        if !self.controller.is_enabled() {
            return Err(ZfError::Tool(
                "desktop computer-use is disabled; start the server with --computer-use".into(),
            ));
        }
        let confirmed = args
            .get("confirmed")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        // High-risk targets (Delete/Pay/rm -rf/Cmd+Backspace/…) need explicit
        // operator confirmation across the action name, typed text and key.
        let text = args.get("text").and_then(Value::as_str).unwrap_or("");
        let key = args.get("key").and_then(Value::as_str).unwrap_or("");
        let url = args.get("url").and_then(Value::as_str).unwrap_or("");
        let app = args.get("app").and_then(Value::as_str).unwrap_or("");
        let probe = match action {
            "type" => ComputerAction::TypeText { text: text.into() },
            "key" => ComputerAction::KeyCombo {
                keys: vec![key.into()],
            },
            "open_url" => ComputerAction::OpenUrl { url: url.into() },
            "open_app" => ComputerAction::OpenApp { app: app.into() },
            other => ComputerAction::TypeText {
                text: format!("{other} {text} {key}"),
            },
        };
        if let Some(marker) = is_sensitive_action("", Some(&probe), None)
            && !confirmed
        {
            return Err(ZfError::Tool(format!(
                "sensitive desktop action `{marker}` requires explicit confirmation; \
                 retry with `\"confirmed\": true`"
            )));
        }

        // Validate the action arguments before the dry-run shortcut so a
        // malformed request is rejected the same way in both modes.
        let (normalized, computer_action) = self.build_computer_action(action, &args)?;

        // Dry-run mode previews the action without touching the OS.
        if self.dry_run() {
            return Ok(self.preview(normalized, &args));
        }

        self.execute_computer_action(normalized, &computer_action)
            .await
    }
}

/// Lists the interactive elements of a macOS app's Accessibility (AX) UI tree.
///
/// Works with Accessibility permission alone (no Screen Recording needed);
/// the agent uses the returned titles/roles to issue background actions.
pub struct DesktopAxTreeTool {
    vla: Arc<VlaRuntime>,
}

impl DesktopAxTreeTool {
    pub fn new(vla: Arc<VlaRuntime>) -> Self {
        Self { vla }
    }
}

#[async_trait]
impl Tool for DesktopAxTreeTool {
    fn name(&self) -> &str {
        "desktop_ax_tree"
    }

    fn description(&self) -> &str {
        "Inspect the frontmost or named macOS app's native Accessibility UI tree (menus, toolbars, \
         native buttons/fields). Skips webpage DOM (AXWebArea) to stay fast — for webpage buttons, \
         popups, X close buttons, or browser games, call `desktop_vla_task` directly instead."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "app": {
                    "type": "string",
                    "description": "Target application name (empty inspects the frontmost app)"
                }
            }
        })
    }

    fn is_read_only(&self) -> bool {
        true
    }

    async fn call(&self, args: Value) -> Result<String> {
        if self.vla.is_killed() {
            return Err(ZfError::Tool(
                "desktop computer-use is stopped by the kill switch; resume it from the console \
                 (POST /computer/resume) before trying again"
                    .into(),
            ));
        }
        if !self.vla.legacy.is_enabled() {
            return Err(ZfError::Tool(
                "desktop computer-use is disabled; start the server with --computer-use".into(),
            ));
        }
        let app = args
            .get("app")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let elements = self
            .vla
            .controller()
            .ax_tree(app)
            .await
            .map_err(|error| match error {
                ComputerError::Killed => ZfError::Tool(
                    "desktop computer-use is stopped by the kill switch; resume it from the \
                     console (POST /computer/resume) before trying again"
                        .into(),
                ),
                other => ZfError::Tool(other.to_string()),
            })?;
        Ok(json!({ "app": app, "elements": elements }).to_string())
    }
}

/// Performs a background Accessibility action (`press` or `set_value`) on a
/// target app's UI element without moving the real mouse cursor.
pub struct DesktopBackgroundActionTool {
    vla: Arc<VlaRuntime>,
}

impl DesktopBackgroundActionTool {
    pub fn new(vla: Arc<VlaRuntime>) -> Self {
        Self { vla }
    }
}

#[async_trait]
impl Tool for DesktopBackgroundActionTool {
    fn name(&self) -> &str {
        "desktop_background_action"
    }

    fn description(&self) -> &str {
        "Press a button/link/menu item or set a text field's value in a macOS app in the \
         background via Accessibility (AXPress / AXValue), without moving the user's mouse. \
         Honors dry-run preview, the kill switch and the sensitive-action confirmation guard."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["press", "set_value"],
                    "description": "Background AX action to perform"
                },
                "app": {
                    "type": "string",
                    "description": "Target application name (empty targets the frontmost app)"
                },
                "title": {
                    "type": "string",
                    "description": "Accessible title of the target element"
                },
                "role": {
                    "type": "string",
                    "description": "Optional AX role to narrow the match, e.g. AXButton"
                },
                "value": {
                    "type": "string",
                    "description": "Value to set (set_value)"
                },
                "confirmed": {
                    "type": "boolean",
                    "description": "Explicit confirmation for sensitive targets (delete/pay/checkout/…)"
                }
            },
            "required": ["action", "title"]
        })
    }

    async fn call(&self, args: Value) -> Result<String> {
        if self.vla.is_killed() {
            return Err(ZfError::Tool(
                "desktop computer-use is stopped by the kill switch; resume it from the console \
                 (POST /computer/resume) before trying again"
                    .into(),
            ));
        }
        if !self.vla.legacy.is_enabled() {
            return Err(ZfError::Tool(
                "desktop computer-use is disabled; start the server with --computer-use".into(),
            ));
        }
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ZfError::Tool("missing string field `action`".into()))?;
        let app = args
            .get("app")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let title = args
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ZfError::Tool("missing non-empty string field `title`".into()))?
            .to_string();
        let confirmed = args
            .get("confirmed")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let background = match action {
            "press" => BackgroundAction::AxPress {
                app: app.clone(),
                title: title.clone(),
                role: args
                    .get("role")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
            },
            "set_value" => BackgroundAction::AxSetValue {
                app: app.clone(),
                title: title.clone(),
                value: args
                    .get("value")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            },
            other => {
                return Err(ZfError::Tool(format!(
                    "unsupported background action `{other}` (expected press|set_value)"
                )));
            }
        };

        if let Some(marker) = is_sensitive_action("", None, Some(&background))
            && !confirmed
        {
            return Err(ZfError::Tool(format!(
                "sensitive background action `{marker}` requires explicit confirmation; \
                 retry with `\"confirmed\": true`"
            )));
        }

        let target = json!({ "app": app, "title": title });
        if self.vla.config().dry_run {
            return Ok(json!({
                "dry_run": true,
                "planned_action": action,
                "target": target,
                "executed": false,
            })
            .to_string());
        }

        self.vla
            .controller()
            .execute_background(SessionId::new(), &background)
            .await
            .map_err(|error| match error {
                ComputerError::Killed => ZfError::Tool(
                    "desktop computer-use is stopped by the kill switch; resume it from the \
                     console (POST /computer/resume) before trying again"
                        .into(),
                ),
                other => ZfError::Tool(other.to_string()),
            })?;
        Ok(json!({ "ok": true, "action": action, "target": target }).to_string())
    }
}

/// Runs a fine-grained pointer/drag task through the Computer Use 2.0 kernel.
///
/// Delegates to [`zf_computer_use::ComputerUseController::vla_task`]: routes by
/// the persisted `mode`, gates remote endpoints on `remote_screenshot_consent`,
/// enforces the latency budget and the shared kill switch, and falls back to
/// the traditional path automatically (in `Auto` mode) when the VLA is
/// unconfigured, unconsented, unhealthy or fails.
pub struct DesktopVlaTaskTool {
    runtime: Arc<VlaRuntime>,
}

impl DesktopVlaTaskTool {
    pub fn new(runtime: Arc<VlaRuntime>) -> Self {
        Self { runtime }
    }
}

#[async_trait]
impl Tool for DesktopVlaTaskTool {
    fn name(&self) -> &str {
        "desktop_vla_task"
    }

    fn description(&self) -> &str {
        "Visually locate and operate on-screen elements using the local Dexter-1 VLA vision-action \
         model: click buttons/links inside webpages, dismiss popups or modals (e.g. close an X \
         button), interact with canvas/browser games, or drag sliders. Prefer this whenever \
         `desktop_ax_tree` does not list the target UI element, instead of guessing coordinates \
         with `desktop_action(click)`."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "instruction": {
                    "type": "string",
                    "description": "Short, concrete pointer/drag instruction for the VLA"
                },
                "max_cycles": {
                    "type": "integer",
                    "description": "Maximum observe/predict cycles (defaults to 30)",
                    "minimum": 0
                },
                "confirmed": {
                    "type": "boolean",
                    "description": "Explicit operator confirmation for sensitive instructions (delete/pay/rm -rf/…)"
                }
            },
            "required": ["instruction"]
        })
    }

    async fn call(&self, args: Value) -> Result<String> {
        if self.runtime.is_killed() {
            return Err(ZfError::Tool(
                "desktop computer-use is stopped by the kill switch; resume it from the console \
                 (POST /computer/resume) before trying again"
                    .into(),
            ));
        }
        if !self.runtime.legacy.is_enabled() {
            return Err(ZfError::Tool(
                "desktop computer-use is disabled; start the server with --computer-use".into(),
            ));
        }
        let instruction = args
            .get("instruction")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ZfError::Tool("missing non-empty string field `instruction`".into()))?;
        let confirmed = args
            .get("confirmed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if let Some(marker) = is_sensitive_action(instruction, None, None)
            && !confirmed
        {
            return Err(ZfError::Tool(format!(
                "sensitive instruction `{marker}` requires explicit confirmation; \
                 retry with `\"confirmed\": true`"
            )));
        }
        if self.runtime.config().dry_run {
            return Ok(json!({
                "dry_run": true,
                "planned_action": "vla_task",
                "target": instruction,
                "executed": false,
            })
            .to_string());
        }
        let max_cycles = optional_int(&args, "max_cycles")?.unwrap_or(0);
        let max_cycles = if max_cycles < 0 {
            0
        } else {
            max_cycles as usize
        };
        self.runtime.ensure_local_vla_started().await;
        let outcome = self
            .runtime
            .controller()
            .vla_task(SessionId::new(), instruction, max_cycles)
            .await
            .map_err(|error| match error {
                ComputerError::Killed => ZfError::Tool(
                    "desktop computer-use is stopped by the kill switch; resume it from the \
                     console (POST /computer/resume) before trying again"
                        .into(),
                ),
                other => ZfError::Tool(other.to_string()),
            })?;
        Ok(serde_json::to_value(&outcome)
            .map_err(|error| ZfError::Tool(format!("serialize task outcome: {error}")))?
            .to_string())
    }
}

/// Runs a full observe → perceive → decide → act [`ComputerUseSession`] loop
/// against the desktop.
///
/// Perception and policy are delegated to an OpenAI-compatible vision model
/// in single-pass mode (an explicit `vlm_endpoint`, a ready `local-vlm`
/// managed worker, `ZENFORGE_VLM_ENDPOINT`, or the active OpenAI-compatible
/// chat model). The session handle is registered on the shared [`VlaRuntime`]
/// while the loop runs so `POST /computer/session/steer`,
/// `POST /computer/session/stop`, `GET /computer/session` and
/// `POST /runs/{id}/steer` can reach it mid-session.
pub struct DesktopSessionTaskTool {
    runtime: Arc<VlaRuntime>,
    infra: Option<Arc<zf_infra::InfraManager>>,
    model_config: Option<ModelConfigManager>,
}

impl DesktopSessionTaskTool {
    pub fn new(runtime: Arc<VlaRuntime>) -> Self {
        Self {
            runtime,
            infra: None,
            model_config: None,
        }
    }

    /// Also consults the shared infrastructure manager to discover a ready
    /// `local-vlm` worker endpoint.
    pub fn with_infra(mut self, infra: Arc<zf_infra::InfraManager>) -> Self {
        self.infra = Some(infra);
        self
    }

    /// Also consults the active multimodal chat model as a VLM fallback.
    pub fn with_model_config(mut self, model_config: ModelConfigManager) -> Self {
        self.model_config = Some(model_config);
        self
    }

    /// Resolves the VLM endpoint + model + optional API key: an explicit
    /// `vlm_endpoint` wins, then a ready `local-vlm` managed worker, then
    /// `ZENFORGE_VLM_ENDPOINT`, then the active OpenAI-compatible chat model.
    fn resolve_vlm(&self, args: &Value) -> Option<(String, String, Option<String>)> {
        resolve_vlm_from(
            self.infra.as_deref(),
            self.model_config.as_ref(),
            args.get("vlm_endpoint").and_then(Value::as_str),
            args.get("vlm_model").and_then(Value::as_str),
        )
    }

    /// Ensures the managed `local-vlm` worker is running when the caller did
    /// not pass an explicit `vlm_endpoint`.
    ///
    /// A stopped `local-vlm` worker is auto-started only when
    /// `ZENFORGE_AUTO_START_LOCAL_VLM` is truthy or when the process has no
    /// ambient `ZENFORGE_VLM_ENDPOINT` and no active OpenAI-compatible chat
    /// model (see [`should_auto_start_local_vlm`]).
    /// Returns the ready worker's endpoint + model, or `None`.
    async fn ensure_local_vlm(&self, args: &Value) -> Option<(String, String, Option<String>)> {
        ensure_local_vlm(
            self.infra.as_deref(),
            self.model_config.as_ref(),
            args.get("vlm_endpoint").and_then(Value::as_str),
            args.get("vlm_model").and_then(Value::as_str),
        )
        .await
    }
}

/// Default vision model name when the endpoint does not carry one.
fn default_vlm_model() -> String {
    "default".to_string()
}

/// Decides whether a `local-vlm` worker in `state` should be auto-started on
/// demand for `desktop_session_task`.
///
/// Only a `Stopped` worker is ever auto-started. When neither an ambient
/// `ZENFORGE_VLM_ENDPOINT` nor an active OpenAI-compatible chat model is
/// configured the local worker is the only way `desktop_session_task` can
/// find a VLM, so it starts by default. An ambient endpoint or active chat
/// model means the operator already configured a VLM; that deployment is
/// never silently replaced unless `ZENFORGE_AUTO_START_LOCAL_VLM` is on.
fn should_auto_start_local_vlm(
    state: &zf_infra::WorkerState,
    auto_start_flag: bool,
    ambient_endpoint: Option<&str>,
    active_chat_model: bool,
) -> bool {
    if *state != zf_infra::WorkerState::Stopped {
        return false;
    }
    let ambient_configured = ambient_endpoint.is_some_and(|value| !value.trim().is_empty());
    auto_start_flag || (!ambient_configured && !active_chat_model)
}

#[async_trait]
impl Tool for DesktopSessionTaskTool {
    fn name(&self) -> &str {
        "desktop_session_task"
    }

    fn description(&self) -> &str {
        "Primary tool for interactive visual desktop tasks: click buttons/links inside webpages \
         or app UI, dismiss popups and X close icons, and continuously play games using the \
         active multimodal vision model. Runs a single-pass observe -> decide -> act loop \
         toward a natural-language goal, honors the kill switch, dry-run mode and the \
         sensitive-action confirmation guard, and can be steered or stopped mid-session."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "goal": {
                    "type": "string",
                    "description": "Natural-language goal the session should accomplish on screen"
                },
                "vlm_endpoint": {
                    "type": "string",
                    "description": "OpenAI-compatible vision endpoint (defaults to a ready local-vlm worker, else ZENFORGE_VLM_ENDPOINT)"
                },
                "vlm_model": {
                    "type": "string",
                    "description": "Model name sent to the VLM endpoint"
                },
                "max_steps": {
                    "type": "integer",
                    "description": "Maximum observe/decide/act cycles (defaults to 10000)",
                    "minimum": 0
                },
                "max_duration_s": {
                    "type": "integer",
                    "description": "Maximum wall-clock run time in seconds (defaults to 0 = unlimited)",
                    "minimum": 0
                },
                "confirmed": {
                    "type": "boolean",
                    "description": "Explicit operator confirmation for sensitive goals (delete/pay/rm -rf/…)"
                }
            },
            "required": ["goal"]
        })
    }

    async fn call(&self, args: Value) -> Result<String> {
        if self.runtime.is_killed() {
            return Err(ZfError::Tool(
                "desktop computer-use is stopped by the kill switch; resume it from the console \
                 (POST /computer/resume) before trying again"
                    .into(),
            ));
        }
        if !self.runtime.legacy.is_enabled() {
            return Err(ZfError::Tool(
                "desktop computer-use is disabled; start the server with --computer-use".into(),
            ));
        }
        let goal = args
            .get("goal")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ZfError::Tool("missing non-empty string field `goal`".into()))?;
        let confirmed = args
            .get("confirmed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if let Some(marker) = is_sensitive_action(goal, None, None)
            && !confirmed
        {
            return Err(ZfError::Tool(format!(
                "sensitive goal `{marker}` requires explicit confirmation; \
                 retry with `\"confirmed\": true`"
            )));
        }
        let max_steps = optional_int(&args, "max_steps")?.unwrap_or(10_000);
        let max_steps = usize::try_from(max_steps.max(0)).unwrap_or(usize::MAX);
        let max_duration_s = optional_int(&args, "max_duration_s")?.unwrap_or(0);
        let max_duration_s = u64::try_from(max_duration_s.max(0)).unwrap_or(u64::MAX);

        if self.runtime.config().dry_run {
            return Ok(json!({
                "dry_run": true,
                "planned_action": "session_task",
                "target": goal,
                "executed": false,
            })
            .to_string());
        }

        let local_vlm = self.ensure_local_vlm(&args).await;

        let Some((endpoint, model, api_key)) = local_vlm.or_else(|| self.resolve_vlm(&args)) else {
            return Err(ZfError::Tool(
                "no vision (VLM) endpoint available for `desktop_session_task`: start a \
                 `local-vlm` worker, pass `vlm_endpoint`, set ZENFORGE_VLM_ENDPOINT, or \
                 configure an OpenAI-compatible chat model"
                    .into(),
            ));
        };

        let session = build_vlm_session(
            &self.runtime,
            goal,
            endpoint,
            model,
            api_key,
            max_steps,
            max_duration_s.saturating_mul(1000),
            self.runtime.config().vlm_thinking,
        );
        let handle = session.handle();
        self.runtime.set_active_session(handle);
        let snapshot = session.run().await;
        self.runtime.clear_active_session(Some(snapshot.clone()));

        let summary = snapshot
            .detail
            .clone()
            .unwrap_or_else(|| format!("session {:?}", snapshot.state));
        let done = snapshot.state == SessionState::Completed;
        Ok(json!({
            "ok": done,
            "session": snapshot,
            "summary": summary,
        })
        .to_string())
    }
}

fn required_int(args: &Value, field: &str) -> Result<i64> {
    match args.get(field) {
        Some(value) => value
            .as_i64()
            .ok_or_else(|| ZfError::Tool(format!("field `{field}` must be an integer"))),
        None => Err(ZfError::Tool(format!("missing integer field `{field}`"))),
    }
}

fn optional_int(args: &Value, field: &str) -> Result<Option<i64>> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_i64()
            .map(Some)
            .ok_or_else(|| ZfError::Tool(format!("field `{field}` must be an integer"))),
    }
}

/// Narrows a validated JSON integer to the `i32` coordinates/deltas used by
/// [`ComputerAction`].
fn int_to_i32(field: &'static str) -> impl Fn(i64) -> Result<i32> {
    move |value| {
        i32::try_from(value)
            .map_err(|_| ZfError::Tool(format!("field `{field}` is out of range for i32")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    fn tool_env() -> (
        tempfile::TempDir,
        Arc<LocalArtifactStore>,
        Arc<ComputerUseController>,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(LocalArtifactStore::open(dir.path().join("artifacts")).unwrap());
        let controller = Arc::new(ComputerUseController::new(true));
        (dir, store, controller)
    }

    #[test]
    fn permission_failures_carry_actionable_macos_guidance() {
        let screen = screencapture_error("could not create image from display");
        assert!(
            screen.contains("could not create image from display"),
            "{screen}"
        );
        assert!(screen.contains("Screen Recording"), "{screen}");
        assert!(screen.contains("Privacy & Security"), "{screen}");

        let denied = osascript_error(
            "execution error: System Events got an error: osascript is not allowed assistive access. (-1719)",
        );
        assert!(denied.contains("not allowed"), "{denied}");
        assert!(denied.contains("Accessibility"), "{denied}");
        assert!(denied.contains("Privacy & Security"), "{denied}");

        // A non-permission failure stays unadorned.
        let other = osascript_error("syntax error: Expected end of line");
        assert!(!other.contains("Accessibility"), "{other}");
    }

    #[tokio::test]
    async fn kill_switch_blocks_screenshot_and_action() {
        let (_dir, store, controller) = tool_env();
        controller.kill();
        assert!(controller.is_killed());

        let shot = DesktopScreenshotTool::new(Arc::clone(&controller), Arc::clone(&store));
        let error = shot.call(json!({})).await.unwrap_err().to_string();
        assert!(error.contains("kill switch"), "{error}");

        let action = DesktopActionTool::new(Arc::clone(&controller));
        let error = action
            .call(json!({ "action": "click", "x": 1, "y": 2 }))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("kill switch"), "{error}");

        controller.resume();
        assert!(!controller.is_killed());
        let error = action
            .call(json!({ "action": "bogus" }))
            .await
            .unwrap_err()
            .to_string();
        assert!(!error.contains("kill switch"), "{error}");
    }

    #[tokio::test]
    async fn action_tool_rejects_invalid_action_and_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::tests::demo_state_with_computer_use(dir.path(), true);
        let vla = Arc::clone(state.computer_vla.as_ref().unwrap());
        let legacy = Arc::clone(&state.computer_use);
        let tool = DesktopActionTool::new(legacy).with_vla(Arc::clone(&vla));

        for args in [
            json!({}),
            json!({ "action": "bogus" }),
            json!({ "action": "click", "x": 1 }),
            json!({ "action": "click", "x": "1", "y": 2 }),
            json!({ "action": "double_click", "x": 1 }),
            json!({ "action": "right_click", "y": 2 }),
            json!({ "action": "move", "x": 1 }),
            json!({ "action": "type" }),
            json!({ "action": "type", "text": "" }),
            json!({ "action": "key" }),
            json!({ "action": "key", "key": "not-a-key" }),
            json!({ "action": "scroll", "dx": 0, "dy": 0 }),
            json!({ "action": "scroll", "dy": "down" }),
        ] {
            assert!(
                tool.call(args.clone()).await.is_err(),
                "expected rejection for {args}"
            );
        }
    }

    #[tokio::test]
    async fn action_tool_previews_key_combo_combos_in_dry_run() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::tests::demo_state_with_computer_use(dir.path(), true);
        let vla = Arc::clone(state.computer_vla.as_ref().unwrap());
        let legacy = Arc::clone(&state.computer_use);
        let tool = DesktopActionTool::new(legacy).with_vla(Arc::clone(&vla));

        vla.apply(ComputerConfigUpdate {
            dry_run: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();

        let output = tool
            .call(json!({ "action": "key", "key": "cmd+l" }))
            .await
            .unwrap();
        let preview: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(preview["dry_run"], json!(true));
        assert_eq!(preview["planned_action"], json!("key"));
        assert_eq!(preview["executed"], json!(false));
        assert_eq!(preview["target"]["key"], json!("cmd+l"));

        // The sensitive-action guard recognizes `cmd+backspace` and requires
        // explicit confirmation before previewing.
        let error = tool
            .call(json!({ "action": "key", "key": "cmd+backspace" }))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("confirmation"), "{error}");

        // Validation still runs before the dry-run preview.
        assert!(
            tool.call(json!({ "action": "click", "x": 1 }))
                .await
                .is_err()
        );

        // All declared actions round-trip through the action builder.
        for args in [
            json!({ "action": "click", "x": 5, "y": 6 }),
            json!({ "action": "double_click", "x": 5, "y": 6 }),
            json!({ "action": "right_click", "x": 5, "y": 6 }),
            json!({ "action": "move", "x": 5, "y": 6 }),
            json!({ "action": "type", "text": "hello" }),
            json!({ "action": "key", "key": "return" }),
            json!({ "action": "key", "key": "cmd+shift+t" }),
            json!({ "action": "scroll", "dx": 0, "dy": 3 }),
            json!({ "action": "open_url", "url": "https://example.com" }),
            json!({ "action": "open_app", "app": "Safari" }),
        ] {
            let output = tool.call(args.clone()).await.unwrap();
            let preview: Value = serde_json::from_str(&output).unwrap();
            assert_eq!(preview["dry_run"], json!(true), "{args}");
            assert_eq!(preview["executed"], json!(false), "{args}");
        }
    }

    #[tokio::test]
    async fn status_kill_and_resume_endpoints_toggle_the_switch() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::tests::demo_state_with_computer_use(dir.path(), true);
        let app = crate::build_router(state);

        let response = app
            .clone()
            .oneshot(request("GET", "/computer/status"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response_json(response).await;
        assert_eq!(body["enabled"], json!(true));
        assert_eq!(body["killed"], json!(false));
        assert_eq!(body["platform"], json!(std::env::consts::OS));

        let response = app
            .clone()
            .oneshot(request("POST", "/computer/kill"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response_json(response).await;
        assert_eq!(body["killed"], json!(true));

        let response = app
            .clone()
            .oneshot(request("GET", "/computer/status"))
            .await
            .unwrap();
        assert_eq!(response_json(response).await["killed"], json!(true));

        let response = app
            .clone()
            .oneshot(request("POST", "/computer/resume"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response_json(response).await["killed"], json!(false));

        let response = app
            .clone()
            .oneshot(request("GET", "/computer/status"))
            .await
            .unwrap();
        assert_eq!(response_json(response).await["killed"], json!(false));
    }

    #[tokio::test]
    async fn status_defaults_to_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let app = crate::build_router(crate::tests::demo_state(dir.path()));

        let response = app
            .oneshot(request("GET", "/computer/status"))
            .await
            .unwrap();
        let body = response_json(response).await;
        assert_eq!(body["enabled"], json!(false));
        assert_eq!(body["killed"], json!(false));
        assert_eq!(body["browser_enabled"], json!(false));
        assert_eq!(body["platform"], json!(std::env::consts::OS));
    }

    #[tokio::test]
    async fn screenshot_rejects_disabled_and_killed_states() {
        let dir = tempfile::tempdir().unwrap();
        let disabled = crate::build_router(crate::tests::demo_state(dir.path()));
        let response = disabled
            .clone()
            .oneshot(request("POST", "/computer/screenshot"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(response_json(response).await["error"].is_string());

        let enabled_state = crate::tests::demo_state_with_computer_use(dir.path(), true)
            .with_artifacts(Arc::new(
                LocalArtifactStore::open(dir.path().join("artifacts")).unwrap(),
            ));
        let app = crate::build_router(enabled_state);
        let response = app
            .clone()
            .oneshot(request("POST", "/computer/kill"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let response = app
            .oneshot(request("POST", "/computer/screenshot"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert!(response_json(response).await["error"].is_string());
    }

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

    #[tokio::test]
    async fn capabilities_reports_platform_mode_and_ok_health() {
        let dir = tempfile::tempdir().unwrap();
        let app = crate::build_router(crate::tests::demo_state_with_computer_use(dir.path(), true));

        let response = app
            .oneshot(request("GET", "/computer/capabilities"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response_json(response).await;
        assert_eq!(body["platform"], json!(std::env::consts::OS));
        assert_eq!(body["enabled"], json!(true));
        assert_eq!(body["killed"], json!(false));
        assert_eq!(body["mode"], json!("auto"));
        assert_eq!(body["effective_mode"], json!("traditional"));
        assert_eq!(body["remote_screenshot_consent"], json!(false));
        assert_eq!(body["max_vla_rtt_ms"], json!(1500));
        assert!(body["vla_endpoint"].is_null());
        assert!(body["lease_holder"].is_null());
        assert!(body["permissions"].is_object());
    }

    #[tokio::test]
    async fn config_roundtrips_and_persists_to_disk() {
        let dir = tempfile::tempdir().unwrap();
        let app = crate::build_router(crate::tests::demo_state_with_computer_use(dir.path(), true));

        let response = app
            .clone()
            .oneshot(request("GET", "/computer/config"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response_json(response).await;
        assert_eq!(body["mode"], json!("auto"));
        assert_eq!(body["vla_endpoint"], json!(""));
        assert_eq!(body["remote_screenshot_consent"], json!(false));
        assert_eq!(body["max_vla_rtt_ms"], json!(1500));

        let response = app
            .clone()
            .oneshot(json_request(
                "POST",
                "/computer/config",
                json!({
                    "mode": "local_vla",
                    "vla_endpoint": "http://127.0.0.1:8765",
                    "remote_screenshot_consent": true,
                    "max_vla_rtt_ms": 900
                }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response_json(response).await;
        assert_eq!(body["mode"], json!("local_vla"));
        assert_eq!(body["vla_endpoint"], json!("http://127.0.0.1:8765"));
        assert_eq!(body["remote_screenshot_consent"], json!(true));
        assert_eq!(body["max_vla_rtt_ms"], json!(900));

        let response = app
            .clone()
            .oneshot(request("GET", "/computer/config"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response_json(response).await;
        assert_eq!(body["mode"], json!("local_vla"));
        assert_eq!(body["vla_endpoint"], json!("http://127.0.0.1:8765"));
        assert_eq!(body["remote_screenshot_consent"], json!(true));
        assert_eq!(body["max_vla_rtt_ms"], json!(900));

        let persisted = std::fs::read_to_string(dir.path().join(COMPUTER_CONFIG_FILE)).unwrap();
        let persisted: Value = serde_json::from_str(&persisted).unwrap();
        assert_eq!(persisted["mode"], json!("local_vla"));
        assert_eq!(persisted["vla_endpoint"], json!("http://127.0.0.1:8765"));
        assert_eq!(persisted["remote_screenshot_consent"], json!(true));
        assert_eq!(persisted["max_vla_rtt_ms"], json!(900));

        // A partial update keeps the stored values it does not mention.
        let response = app
            .clone()
            .oneshot(json_request(
                "POST",
                "/computer/config",
                json!({ "max_vla_rtt_ms": 1200 }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response_json(response).await;
        assert_eq!(body["mode"], json!("local_vla"));
        assert_eq!(body["vla_endpoint"], json!("http://127.0.0.1:8765"));
        assert_eq!(body["remote_screenshot_consent"], json!(true));
        assert_eq!(body["max_vla_rtt_ms"], json!(1200));
    }

    #[tokio::test]
    async fn config_rejects_invalid_mode_and_endpoint() {
        let dir = tempfile::tempdir().unwrap();
        let app = crate::build_router(crate::tests::demo_state_with_computer_use(dir.path(), true));

        for payload in [
            json!({ "mode": "bogus" }),
            json!({ "vla_endpoint": "ftp://nope" }),
            json!({ "max_vla_rtt_ms": 0 }),
        ] {
            let response = app
                .clone()
                .oneshot(json_request("POST", "/computer/config", payload.clone()))
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                StatusCode::BAD_REQUEST,
                "expected 400 for {payload}"
            );
            assert!(response_json(response).await["error"].is_string());
        }
    }

    #[tokio::test]
    async fn capabilities_and_config_return_404_without_kernel() {
        let dir = tempfile::tempdir().unwrap();
        let app = crate::build_router(crate::tests::demo_state(dir.path()));

        for uri in ["/computer/capabilities", "/computer/config"] {
            let response = app.clone().oneshot(request("GET", uri)).await.unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{uri}");
        }
    }

    #[tokio::test]
    async fn kill_switch_is_shared_between_legacy_and_kernel_and_task_tool() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::tests::demo_state_with_computer_use(dir.path(), true);
        let vla = Arc::clone(state.computer_vla.as_ref().unwrap());
        let app = crate::build_router(state);

        // Engage through the HTTP route, verify the kernel sees it.
        app.clone()
            .oneshot(request("POST", "/computer/kill"))
            .await
            .unwrap();
        assert!(vla.is_killed());
        let response = app
            .clone()
            .oneshot(request("GET", "/computer/capabilities"))
            .await
            .unwrap();
        assert_eq!(response_json(response).await["killed"], json!(true));

        // The task tool refuses while the kill switch is engaged.
        let tool = DesktopVlaTaskTool::new(Arc::clone(&vla));
        let error = tool
            .call(json!({ "instruction": "drag the slider" }))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("kill switch"), "{error}");

        app.clone()
            .oneshot(request("POST", "/computer/resume"))
            .await
            .unwrap();
        assert!(!vla.is_killed());
        let response = app
            .clone()
            .oneshot(request("GET", "/computer/capabilities"))
            .await
            .unwrap();
        assert_eq!(response_json(response).await["killed"], json!(false));

        // With no VLA endpoint configured, Auto mode falls back to traditional.
        let output = tool
            .call(json!({ "instruction": "drag the slider" }))
            .await
            .unwrap();
        let outcome: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(outcome["backend"], json!("traditional"));
        assert!(outcome["fallback_reason"].is_string());
    }

    #[tokio::test]
    async fn vla_task_tool_requires_instruction_and_enabled_server() {
        let dir = tempfile::tempdir().unwrap();
        let enabled = crate::tests::demo_state_with_computer_use(dir.path(), true);
        let vla = Arc::clone(enabled.computer_vla.as_ref().unwrap());
        let tool = DesktopVlaTaskTool::new(vla);
        assert!(tool.call(json!({})).await.is_err());
        assert!(tool.call(json!({ "instruction": "   " })).await.is_err());

        let disabled = crate::tests::demo_state_with_computer_use(dir.path(), false);
        let vla = Arc::clone(disabled.computer_vla.as_ref().unwrap());
        let tool = DesktopVlaTaskTool::new(vla);
        let error = tool
            .call(json!({ "instruction": "click" }))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("disabled"), "{error}");
    }

    #[tokio::test]
    async fn dry_run_config_roundtrips_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let app = crate::build_router(crate::tests::demo_state_with_computer_use(dir.path(), true));

        let response = app
            .clone()
            .oneshot(request("GET", "/computer/config"))
            .await
            .unwrap();
        assert_eq!(response_json(response).await["dry_run"], json!(false));

        let response = app
            .clone()
            .oneshot(json_request(
                "POST",
                "/computer/config",
                json!({ "dry_run": true }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response_json(response).await["dry_run"], json!(true));

        let response = app
            .clone()
            .oneshot(request("GET", "/computer/config"))
            .await
            .unwrap();
        assert_eq!(response_json(response).await["dry_run"], json!(true));

        let persisted = std::fs::read_to_string(dir.path().join(COMPUTER_CONFIG_FILE)).unwrap();
        let persisted: Value = serde_json::from_str(&persisted).unwrap();
        assert_eq!(persisted["dry_run"], json!(true));
        // The capability report carries the dry-run flag too.
        let response = app
            .oneshot(request("GET", "/computer/capabilities"))
            .await
            .unwrap();
        assert_eq!(response_json(response).await["dry_run"], json!(true));
    }

    #[tokio::test]
    async fn desktop_action_previews_in_dry_run_and_guards_sensitive_targets() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::tests::demo_state_with_computer_use(dir.path(), true);
        let vla = Arc::clone(state.computer_vla.as_ref().unwrap());
        let legacy = Arc::clone(&state.computer_use);
        let tool = DesktopActionTool::new(legacy).with_vla(Arc::clone(&vla));

        // Turn on dry-run via the shared kernel config.
        vla.apply(ComputerConfigUpdate {
            dry_run: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();

        let output = tool
            .call(json!({ "action": "click", "x": 5, "y": 6 }))
            .await
            .unwrap();
        let preview: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(preview["dry_run"], json!(true));
        assert_eq!(preview["planned_action"], json!("click"));
        assert_eq!(preview["executed"], json!(false));

        // Sensitive action without confirmation is refused even in dry-run.
        let error = tool
            .call(json!({ "action": "type", "text": "delete everything" }))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("confirmation"), "{error}");

        // With confirmed: true it proceeds to the dry-run preview.
        let output = tool
            .call(json!({ "action": "type", "text": "delete everything", "confirmed": true }))
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&output).unwrap()["dry_run"],
            json!(true)
        );
    }

    #[test]
    fn desktop_action_schema_advertises_open_url_and_open_app() {
        let controller = Arc::new(ComputerUseController::new(true));
        let tool = DesktopActionTool::new(controller);

        let schema = tool.parameters_schema();
        let actions = schema["properties"]["action"]["enum"].as_array().unwrap();
        for action in [
            "click",
            "double_click",
            "right_click",
            "move",
            "type",
            "key",
            "scroll",
            "open_url",
            "open_app",
        ] {
            assert!(
                actions.iter().any(|value| value == action),
                "missing action `{action}` in {schema}"
            );
        }
        assert!(schema["properties"]["url"]["type"] == json!("string"));
        assert!(schema["properties"]["app"]["type"] == json!("string"));
        assert!(
            schema["properties"]["key"]["description"]
                .as_str()
                .unwrap()
                .contains("cmd+l"),
            "{schema}"
        );

        let description = tool.description();
        assert!(description.contains("open_url"), "{description}");
        assert!(description.contains("open_app"), "{description}");
        assert!(description.contains("sandboxed"), "{description}");
    }

    #[tokio::test]
    async fn desktop_action_previews_open_url_and_open_app_in_dry_run() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::tests::demo_state_with_computer_use(dir.path(), true);
        let vla = Arc::clone(state.computer_vla.as_ref().unwrap());
        let legacy = Arc::clone(&state.computer_use);
        let tool = DesktopActionTool::new(legacy).with_vla(Arc::clone(&vla));

        vla.apply(ComputerConfigUpdate {
            dry_run: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();

        let output = tool
            .call(json!({ "action": "open_url", "url": "https://example.com" }))
            .await
            .unwrap();
        let preview: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(preview["dry_run"], json!(true));
        assert_eq!(preview["planned_action"], json!("open_url"));
        assert_eq!(preview["executed"], json!(false));
        assert_eq!(preview["target"]["url"], json!("https://example.com"));

        let output = tool
            .call(json!({ "action": "open_app", "app": "Safari" }))
            .await
            .unwrap();
        let preview: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(preview["dry_run"], json!(true));
        assert_eq!(preview["planned_action"], json!("open_app"));
        assert_eq!(preview["executed"], json!(false));
        assert_eq!(preview["target"]["app"], json!("Safari"));
    }

    #[tokio::test]
    async fn open_actions_reject_invalid_arguments_before_spawning_open() {
        let controller = Arc::new(ComputerUseController::new(true));
        let tool = DesktopActionTool::new(controller);

        for args in [
            json!({ "action": "open_url" }),
            json!({ "action": "open_url", "url": "   " }),
            json!({ "action": "open_url", "url": "file:///etc/passwd" }),
            json!({ "action": "open_url", "url": "javascript:alert(1)" }),
            json!({ "action": "open_app" }),
            json!({ "action": "open_app", "app": "   " }),
            json!({ "action": "open_app", "app": "-a" }),
            json!({ "action": "open_app", "app": "../Safari" }),
        ] {
            let error = tool.call(args.clone()).await.unwrap_err().to_string();
            assert!(
                error.contains("open_url") || error.contains("open_app"),
                "expected open_url/open_app rejection for {args}, got {error}"
            );
        }
    }

    #[tokio::test]
    async fn ax_and_background_tools_preview_and_guard() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::tests::demo_state_with_computer_use(dir.path(), true);
        let vla = Arc::clone(state.computer_vla.as_ref().unwrap());

        let ax_tool = DesktopAxTreeTool::new(Arc::clone(&vla));
        // Driving the AX tree is read-only; under the kill switch it must
        // refuse before touching the host runtime (no osascript is spawned).
        vla.set_killed(true);
        let error = ax_tool
            .call(json!({ "app": "Finder" }))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("kill switch"), "{error}");
        vla.set_killed(false);

        vla.apply(ComputerConfigUpdate {
            dry_run: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();

        let bg = DesktopBackgroundActionTool::new(Arc::clone(&vla));
        let output = bg
            .call(json!({ "action": "press", "app": "Notes", "title": "Save" }))
            .await
            .unwrap();
        let preview: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(preview["dry_run"], json!(true));
        assert_eq!(preview["executed"], json!(false));

        // Sensitive background target requires confirmation.
        let error = bg
            .call(json!({ "action": "press", "app": "Shop", "title": "Pay" }))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("confirmation"), "{error}");
        let output = bg
            .call(json!({ "action": "press", "app": "Shop", "title": "Pay", "confirmed": true }))
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&output).unwrap()["dry_run"],
            json!(true)
        );

        // Kill switch stops both new tools.
        vla.set_killed(true);
        let error = ax_tool.call(json!({})).await.unwrap_err().to_string();
        assert!(error.contains("kill switch"), "{error}");
        let error = bg
            .call(json!({ "action": "press", "title": "Save" }))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("kill switch"), "{error}");
    }

    #[tokio::test]
    async fn vla_task_tool_previews_in_dry_run() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::tests::demo_state_with_computer_use(dir.path(), true);
        let vla = Arc::clone(state.computer_vla.as_ref().unwrap());
        vla.apply(ComputerConfigUpdate {
            dry_run: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();
        let tool = DesktopVlaTaskTool::new(Arc::clone(&vla));
        let output = tool
            .call(json!({ "instruction": "drag the slider" }))
            .await
            .unwrap();
        let preview: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(preview["dry_run"], json!(true));
        assert_eq!(preview["planned_action"], json!("vla_task"));
        assert_eq!(preview["executed"], json!(false));

        // Sensitive instruction requires confirmation.
        let error = tool
            .call(json!({ "instruction": "delete the selected note" }))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("confirmation"), "{error}");
    }

    async fn response_json(response: axum::response::Response) -> Value {
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn session_start_validates_goal_enabled_kill_switch_and_active_session() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::tests::demo_state_with_computer_use(dir.path(), true);
        let vla = Arc::clone(state.computer_vla.as_ref().unwrap());
        let app = crate::build_router(state);

        // Empty goal -> 400.
        let response = app
            .clone()
            .oneshot(json_request(
                "POST",
                "/computer/session/start",
                json!({ "goal": "   " }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        // Sensitive goal without confirmation -> 400.
        let response = app
            .clone()
            .oneshot(json_request(
                "POST",
                "/computer/session/start",
                json!({ "goal": "delete all files" }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        // Kill switch -> 409.
        vla.set_killed(true);
        let response = app
            .clone()
            .oneshot(json_request(
                "POST",
                "/computer/session/start",
                json!({ "goal": "open the settings dialog" }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        vla.set_killed(false);

        // An already-active session -> 409.
        let session = ComputerUseSession::new(
            Arc::new(zf_computer_use::FakeDesktopRuntime::new()),
            Arc::new(zf_computer_use::PassthroughPerceptionBackend::new("test")),
            Arc::new(TestDonePolicy),
            zf_computer_use::SessionCoordinator::new(),
            zf_computer_use::KillSwitch::new(),
        );
        vla.set_active_session(session.handle());
        let response = app
            .oneshot(json_request(
                "POST",
                "/computer/session/start",
                json!({ "goal": "open the settings dialog" }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);

        // Disabled -> 400.
        let disabled_dir = tempfile::tempdir().unwrap();
        let disabled = crate::tests::demo_state_with_computer_use(disabled_dir.path(), false);
        let disabled_app = crate::build_router(disabled);
        let response = disabled_app
            .oneshot(json_request(
                "POST",
                "/computer/session/start",
                json!({ "goal": "open the settings dialog" }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn session_status_reports_inactive_initially() {
        let dir = tempfile::tempdir().unwrap();
        let app = crate::build_router(crate::tests::demo_state_with_computer_use(dir.path(), true));

        let response = app
            .oneshot(request("GET", "/computer/session"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response_json(response).await;
        assert_eq!(body["active"], json!(false));
        assert!(body["session"].is_null());
    }

    #[tokio::test]
    async fn session_steer_returns_conflict_when_idle_and_accepts_when_active() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::tests::demo_state_with_computer_use(dir.path(), true);
        let vla = Arc::clone(state.computer_vla.as_ref().unwrap());
        let app = crate::build_router(state);

        let response = app
            .clone()
            .oneshot(json_request(
                "POST",
                "/computer/session/steer",
                json!({ "prompt": "click the blue button" }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);

        let response = app
            .clone()
            .oneshot(json_request(
                "POST",
                "/computer/session/steer",
                json!({ "prompt": "   " }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        // A registered session handle accepts the steer mid-session.
        let coordinator = zf_computer_use::SessionCoordinator::new();
        let kill_switch = zf_computer_use::KillSwitch::new();
        let session = ComputerUseSession::new(
            Arc::new(zf_computer_use::FakeDesktopRuntime::new()),
            Arc::new(zf_computer_use::PassthroughPerceptionBackend::new("test")),
            Arc::new(TestDonePolicy),
            coordinator,
            kill_switch,
        );
        let handle = session.handle();
        vla.set_active_session(handle);
        let response = app
            .clone()
            .oneshot(json_request(
                "POST",
                "/computer/session/steer",
                json!({ "message": "use the keyboard" }),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        let body = response_json(response).await;
        assert_eq!(body["steered"], json!(true));

        let response = app
            .clone()
            .oneshot(request("GET", "/computer/session"))
            .await
            .unwrap();
        let body = response_json(response).await;
        assert_eq!(body["active"], json!(true));
        assert_eq!(body["session"]["last_steer"], json!("use the keyboard"));
        assert_eq!(body["session"]["state"], json!("idle"));
    }

    #[tokio::test]
    async fn session_stop_requests_stop_and_reports_stopped_flag() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::tests::demo_state_with_computer_use(dir.path(), true);
        let vla = Arc::clone(state.computer_vla.as_ref().unwrap());
        let app = crate::build_router(state);

        // Idle: stop is a no-op that reports stopped=false.
        let response = app
            .clone()
            .oneshot(request("POST", "/computer/session/stop"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response_json(response).await;
        assert_eq!(body["ok"], json!(true));
        assert_eq!(body["stopped"], json!(false));

        let session = ComputerUseSession::new(
            Arc::new(zf_computer_use::FakeDesktopRuntime::new()),
            Arc::new(zf_computer_use::PassthroughPerceptionBackend::new("test")),
            Arc::new(TestDonePolicy),
            zf_computer_use::SessionCoordinator::new(),
            zf_computer_use::KillSwitch::new(),
        );
        vla.set_active_session(session.handle());

        let response = app
            .oneshot(request("POST", "/computer/session/stop"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response_json(response).await;
        assert_eq!(body["ok"], json!(true));
        assert_eq!(body["stopped"], json!(true));
    }

    #[tokio::test]
    async fn session_slot_helpers_clear_and_retain_final_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::tests::demo_state_with_computer_use(dir.path(), true);
        let vla = Arc::clone(state.computer_vla.as_ref().unwrap());

        let session = ComputerUseSession::new(
            Arc::new(zf_computer_use::FakeDesktopRuntime::new()),
            Arc::new(zf_computer_use::PassthroughPerceptionBackend::new("test")),
            Arc::new(TestDonePolicy),
            zf_computer_use::SessionCoordinator::new(),
            zf_computer_use::KillSwitch::new(),
        );
        let handle = session.handle();
        vla.set_active_session(handle);
        assert!(!vla.steer_active_session("   "));
        assert!(vla.steer_active_session("go left"));

        let final_snapshot = session.run().await;
        vla.clear_active_session(Some(final_snapshot.clone()));
        assert!(!vla.steer_active_session("late message"));
        assert!(!vla.stop_active_session());
        assert_eq!(vla.session_snapshot(), Some(final_snapshot));
    }

    #[tokio::test]
    async fn desktop_session_task_dry_run_previews_without_running() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::tests::demo_state_with_computer_use(dir.path(), true);
        let vla = Arc::clone(state.computer_vla.as_ref().unwrap());
        vla.apply(ComputerConfigUpdate {
            dry_run: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();
        let tool = DesktopSessionTaskTool::new(Arc::clone(&vla));

        assert!(tool.call(json!({})).await.is_err());
        assert!(tool.call(json!({ "goal": "  " })).await.is_err());

        let output = tool
            .call(json!({ "goal": "open the settings dialog" }))
            .await
            .unwrap();
        let preview: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(preview["dry_run"], json!(true));
        assert_eq!(preview["planned_action"], json!("session_task"));
        assert_eq!(preview["executed"], json!(false));
        assert_eq!(preview["target"], json!("open the settings dialog"));
        assert!(vla.session_snapshot().is_none());
    }

    #[tokio::test]
    async fn desktop_session_task_guards_sensitive_goals_and_kill_switch() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::tests::demo_state_with_computer_use(dir.path(), true);
        let vla = Arc::clone(state.computer_vla.as_ref().unwrap());
        vla.apply(ComputerConfigUpdate {
            dry_run: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();
        let tool = DesktopSessionTaskTool::new(Arc::clone(&vla));

        // A sensitive goal needs explicit confirmation even in dry-run.
        let error = tool
            .call(json!({ "goal": "delete all files in the folder" }))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("confirmation"), "{error}");
        let output = tool
            .call(json!({
                "goal": "delete all files in the folder",
                "confirmed": true
            }))
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&output).unwrap()["dry_run"],
            json!(true)
        );

        // Kill switch refuses before any validation or dry-run preview.
        vla.set_killed(true);
        let error = tool
            .call(json!({ "goal": "open the settings dialog" }))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("kill switch"), "{error}");
        vla.set_killed(false);

        // A disabled server refuses as well.
        let disabled = crate::tests::demo_state_with_computer_use(dir.path(), false);
        let disabled_vla = Arc::clone(disabled.computer_vla.as_ref().unwrap());
        let disabled_tool = DesktopSessionTaskTool::new(disabled_vla);
        let error = disabled_tool
            .call(json!({ "goal": "open the settings dialog" }))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("disabled"), "{error}");
    }

    #[tokio::test]
    async fn desktop_session_task_without_vlm_endpoint_returns_clear_error() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::tests::demo_state_with_computer_use(dir.path(), true);
        let vla = Arc::clone(state.computer_vla.as_ref().unwrap());
        // Only run the real loop path when no ambient endpoint is configured.
        if std::env::var("ZENFORGE_VLM_ENDPOINT").is_ok_and(|v| !v.trim().is_empty()) {
            return;
        }
        let tool = DesktopSessionTaskTool::new(Arc::clone(&vla));
        let error = tool
            .call(json!({ "goal": "open the settings dialog" }))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("VLM"), "{error}");
        assert!(error.contains("ZENFORGE_VLM_ENDPOINT"), "{error}");
    }

    /// Builds a `DesktopSessionTaskTool` backed by an `InfraManager` with a
    /// registered `local-vlm` worker (optionally started against a stub
    /// `/health` server).
    async fn session_tool_with_local_vlm(
        vla: Arc<VlaRuntime>,
        endpoint: &str,
        start: bool,
    ) -> DesktopSessionTaskTool {
        let workers = zf_infra::WorkerManager::new();
        workers.register(zf_infra::ManagedWorkerSpec {
            id: "local-vlm".to_string(),
            name: "Local VLM Worker".to_string(),
            kind: "vlm-worker".to_string(),
            command: "sleep".to_string(),
            args: vec!["30".to_string()],
            cwd: None,
            env: std::collections::BTreeMap::new(),
            endpoint: endpoint.to_string(),
            health_path: "/health".to_string(),
            memory_mb: 100,
            backend: zf_infra::ComputeBackend::Metal,
            model_ref: "mlx-community/Qwen2.5-VL-7B-Instruct-4bit".to_string(),
            capabilities: zf_infra::BackendCapabilities::mlx_lm(),
        });
        if start {
            workers.start("local-vlm", 8_000, None).await.unwrap();
        }
        let manager = zf_infra::InfraManager::with_hardware(
            zf_infra::probe_local_hardware(),
            zf_infra::ModelRegistry::in_memory(zf_infra::ComputeBackend::Metal),
            workers,
        );
        DesktopSessionTaskTool::new(vla).with_infra(Arc::new(manager))
    }

    /// A stub HTTP server answering 200 OK on every request, standing in for
    /// the VLM worker's `/health` probe.
    async fn stub_health_server() -> (String, tokio::sync::oneshot::Sender<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, mut rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut rx => break,
                    Ok((mut stream, _)) = listener.accept() => {
                        let _ = tokio::io::AsyncWriteExt::write_all(
                            &mut stream,
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                        )
                        .await;
                    }
                }
            }
        });
        (format!("http://{addr}"), tx)
    }

    #[tokio::test]
    async fn resolve_vlm_prefers_explicit_endpoint_then_ready_local_vlm() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::tests::demo_state_with_computer_use(dir.path(), true);
        let vla = Arc::clone(state.computer_vla.as_ref().unwrap());
        let (endpoint, _shutdown) = stub_health_server().await;
        let tool = session_tool_with_local_vlm(Arc::clone(&vla), &endpoint, true).await;

        // An explicit `vlm_endpoint` always wins and pairs with the default model.
        let (resolved, model, key) = tool
            .resolve_vlm(&json!({ "vlm_endpoint": "http://10.0.0.5:8000" }))
            .unwrap();
        assert_eq!(resolved, "http://10.0.0.5:8000");
        assert_eq!(model, default_vlm_model());
        assert!(key.is_none());

        // With no explicit endpoint, a ready `local-vlm` worker is used with
        // its model_ref.
        let (resolved, model, key) = tool.resolve_vlm(&json!({})).unwrap();
        assert_eq!(resolved, endpoint);
        assert_eq!(model, "mlx-community/Qwen2.5-VL-7B-Instruct-4bit");
        assert!(key.is_none());

        // An explicit model overrides the worker's model_ref.
        let (_, model, _) = tool
            .resolve_vlm(&json!({ "vlm_model": "custom-vlm" }))
            .unwrap();
        assert_eq!(model, "custom-vlm");
    }

    #[tokio::test]
    async fn ensure_local_vlm_returns_ready_worker_without_starting() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::tests::demo_state_with_computer_use(dir.path(), true);
        let vla = Arc::clone(state.computer_vla.as_ref().unwrap());
        let (endpoint, _shutdown) = stub_health_server().await;
        let tool = session_tool_with_local_vlm(Arc::clone(&vla), &endpoint, true).await;

        // Already Ready: returns the endpoint + model directly.
        let (resolved, model, key) = tool.ensure_local_vlm(&json!({})).await.unwrap();
        assert_eq!(resolved, endpoint);
        assert_eq!(model, "mlx-community/Qwen2.5-VL-7B-Instruct-4bit");
        assert!(key.is_none());

        // An explicit `vlm_endpoint` opts out of the local-worker path.
        assert!(
            tool.ensure_local_vlm(&json!({ "vlm_endpoint": "http://10.0.0.5:8000" }))
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn ensure_local_vlm_auto_starts_stopped_worker() {
        // Policy: only a Stopped worker starts; no ambient endpoint, no
        // active OpenAI-compatible chat model, or an explicit auto-start flag
        // enables it, a configured remote endpoint or active chat model does
        // not unless the flag is on.
        assert!(should_auto_start_local_vlm(
            &zf_infra::WorkerState::Stopped,
            false,
            None,
            false
        ));
        assert!(should_auto_start_local_vlm(
            &zf_infra::WorkerState::Stopped,
            false,
            Some("   "),
            false
        ));
        assert!(should_auto_start_local_vlm(
            &zf_infra::WorkerState::Stopped,
            true,
            Some("http://10.0.0.5:8000"),
            false
        ));
        assert!(!should_auto_start_local_vlm(
            &zf_infra::WorkerState::Stopped,
            false,
            Some("http://10.0.0.5:8000"),
            false
        ));
        assert!(!should_auto_start_local_vlm(
            &zf_infra::WorkerState::Stopped,
            false,
            None,
            true
        ));
        assert!(should_auto_start_local_vlm(
            &zf_infra::WorkerState::Stopped,
            true,
            None,
            true
        ));
        assert!(!should_auto_start_local_vlm(
            &zf_infra::WorkerState::Ready,
            true,
            None,
            false
        ));
        assert!(!should_auto_start_local_vlm(
            &zf_infra::WorkerState::Error,
            true,
            None,
            false
        ));

        // End-to-end: a Stopped worker with a 200-OK health probe reaches
        // `Ready` and yields its endpoint + model (unless an ambient remote
        // endpoint redirects resolution elsewhere).
        let ambient_remote = std::env::var("ZENFORGE_VLM_ENDPOINT")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        if ambient_remote.is_some()
            && !std::env::var("ZENFORGE_AUTO_START_LOCAL_VLM")
                .is_ok_and(|v| matches!(v.trim(), "1" | "true" | "yes" | "on"))
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let state = crate::tests::demo_state_with_computer_use(dir.path(), true);
        let vla = Arc::clone(state.computer_vla.as_ref().unwrap());
        let (endpoint, _shutdown) = stub_health_server().await;
        let tool = session_tool_with_local_vlm(Arc::clone(&vla), &endpoint, false).await;
        assert_eq!(
            tool.infra
                .as_ref()
                .unwrap()
                .workers()
                .get("local-vlm")
                .unwrap()
                .state,
            zf_infra::WorkerState::Stopped
        );
        let (resolved, model, key) = tool
            .ensure_local_vlm(&json!({}))
            .await
            .expect("stopped local-vlm should auto-start");
        assert_eq!(resolved, endpoint);
        assert_eq!(model, "mlx-community/Qwen2.5-VL-7B-Instruct-4bit");
        assert!(key.is_none());
        assert_eq!(
            tool.infra
                .as_ref()
                .unwrap()
                .workers()
                .get("local-vlm")
                .unwrap()
                .state,
            zf_infra::WorkerState::Ready
        );
    }

    #[tokio::test]
    async fn session_task_tool_reuses_active_opencode_chat_model_as_vlm_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::tests::demo_state_with_computer_use(dir.path(), true);
        let vla = Arc::clone(state.computer_vla.as_ref().unwrap());
        let swappable = Arc::new(zf_model::SwappableModelClient::new(Arc::new(
            zf_model::FakeModel::new(vec![]),
        )));
        let manager = crate::model_config::ModelConfigManager::new(
            swappable,
            crate::model_config::ModelConfig {
                provider: ProviderKind::Opencode,
                base_url: "https://opencode.ai/zen/v1".into(),
                model: "hy4-flash".into(),
                api_key: "sk-opencode-bearer".into(),
                ..crate::model_config::ModelConfig::fake()
            },
            dir.path(),
        );

        // No local-vlm worker and no explicit endpoint: the active OpenCode
        // chat model is resolved as the VLM fallback.
        let tool = DesktopSessionTaskTool::new(Arc::clone(&vla)).with_model_config(manager.clone());
        let (endpoint, model, key) = tool.resolve_vlm(&json!({})).unwrap();
        assert_eq!(endpoint, "https://opencode.ai/zen/v1");
        assert_eq!(model, "hy4-flash");
        assert_eq!(key.as_deref(), Some("sk-opencode-bearer"));

        // An explicit model overrides the configured chat model.
        let (_, model, _) = tool
            .resolve_vlm(&json!({ "vlm_model": "deepseek-v4.1-flash" }))
            .unwrap();
        assert_eq!(model, "deepseek-v4.1-flash");

        // A blank key on the OpenCode provider falls back to the public key.
        let public = crate::model_config::ModelConfig {
            provider: ProviderKind::Opencode,
            base_url: String::new(),
            model: String::new(),
            api_key: String::new(),
            ..crate::model_config::ModelConfig::fake()
        };
        let public_manager = crate::model_config::ModelConfigManager::new(
            Arc::new(zf_model::SwappableModelClient::new(Arc::new(
                zf_model::FakeModel::new(vec![]),
            ))),
            public,
            dir.path(),
        );
        let public_tool =
            DesktopSessionTaskTool::new(Arc::clone(&vla)).with_model_config(public_manager);
        let (endpoint, model, key) = public_tool.resolve_vlm(&json!({})).unwrap();
        assert_eq!(endpoint, ProviderKind::Opencode.default_base_url());
        assert_eq!(model, ProviderKind::Opencode.default_model());
        assert_eq!(key.as_deref(), Some(OPENCODE_PUBLIC_KEY));

        // An explicit `vlm_endpoint` still wins over the active chat model.
        let (endpoint, _, key) = tool
            .resolve_vlm(&json!({ "vlm_endpoint": "http://10.0.0.5:8000" }))
            .unwrap();
        assert_eq!(endpoint, "http://10.0.0.5:8000");
        assert!(key.is_none());

        // A ready local-vlm worker still wins over the active chat model.
        let (worker_endpoint, _shutdown) = stub_health_server().await;
        let worker_tool = session_tool_with_local_vlm(Arc::clone(&vla), &worker_endpoint, true)
            .await
            .with_model_config(manager);
        let (endpoint, _, key) = worker_tool.resolve_vlm(&json!({})).unwrap();
        assert_eq!(endpoint, worker_endpoint);
        assert!(key.is_none());
    }

    /// Minimal policy for tests: completes on the first decision.
    struct TestDonePolicy;

    #[async_trait]
    impl zf_computer_use::PolicyBackend for TestDonePolicy {
        fn name(&self) -> &str {
            "test-done"
        }

        async fn decide(
            &self,
            _goal: &str,
            _perception: &zf_computer_use::PerceptionSnapshot,
            _history: &[String],
            _steer: Option<&str>,
        ) -> zf_computer_use::Result<zf_computer_use::PolicyDecision> {
            Ok(zf_computer_use::PolicyDecision::Done {
                summary: "done".to_string(),
            })
        }
    }
}
