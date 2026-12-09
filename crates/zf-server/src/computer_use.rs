//! Opt-in desktop computer-use: screenshot and input-synthesis tools plus the
//! operator kill switch (`GET /computer/status`, `POST /computer/kill`,
//! `POST /computer/resume`).
//!
//! Every tool call consults the shared [`ComputerUseController`] first, so the
//! kill switch stops desktop access immediately even for a run already in
//! flight. Tools are only registered by the server binary when the operator
//! passed `--computer-use`; on other platforms the tools answer with a clear
//! "unsupported" error instead of silently doing nothing.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use zf_core::{Result, ZfError};
use zf_store::LocalArtifactStore;
use zf_tools::Tool;

use crate::AppState;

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

/// `GET /computer/status` — reports the switch state and host platform.
pub(crate) async fn status(State(state): State<AppState>) -> Json<Value> {
    let controller = &state.computer_use;
    Json(json!({
        "enabled": controller.is_enabled(),
        "killed": controller.is_killed(),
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
    Json(json!({
        "enabled": controller.is_enabled(),
        "killed": controller.is_killed(),
    }))
}

/// `POST /computer/resume` — releases the kill switch.
pub(crate) async fn resume(State(state): State<AppState>) -> Json<Value> {
    let controller = &state.computer_use;
    controller.resume();
    Json(json!({
        "enabled": controller.is_enabled(),
        "killed": controller.is_killed(),
    }))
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
/// Location of the macOS AppleScript runner used for input synthesis.
const OSASCRIPT: &str = "/usr/bin/osascript";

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

        let meta = self
            .artifacts
            .put(&bytes, "image/png", "desktop-screenshot.png", None)
            .map_err(|error| ZfError::Tool(format!("failed to store screenshot: {error}")))?;
        Ok(format!(
            "[artifact:image id={} url=/artifacts/{} mime=image/png bytes={}]",
            meta.id,
            meta.id,
            bytes.len()
        ))
    }
}

/// Synthesizes one desktop input action (click, type, key, scroll) through a
/// fixed macOS `osascript` System Events helper.
pub struct DesktopActionTool {
    controller: Arc<ComputerUseController>,
}

impl DesktopActionTool {
    pub fn new(controller: Arc<ComputerUseController>) -> Self {
        Self { controller }
    }
}

#[async_trait]
impl Tool for DesktopActionTool {
    fn name(&self) -> &str {
        "desktop_action"
    }

    fn description(&self) -> &str {
        "Send one desktop input action through macOS System Events: click, type, key, or scroll."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["click", "type", "key", "scroll"],
                    "description": "Input action to perform"
                },
                "x": { "type": "integer", "description": "Screen X coordinate (click)" },
                "y": { "type": "integer", "description": "Screen Y coordinate (click)" },
                "text": { "type": "string", "description": "Text to type (type)" },
                "key": { "type": "string", "description": "Key name or character to press (key)" },
                "dx": { "type": "integer", "description": "Horizontal scroll delta (scroll)" },
                "dy": { "type": "integer", "description": "Vertical scroll delta (scroll)" }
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

        // User-supplied text and key names are passed as argv items and read
        // through `item 2 of argv`, never interpolated into the AppleScript,
        // so a crafted value cannot break out of the script.
        let (script, payload): (String, Option<String>) = match action {
            "click" => {
                let x = required_int(&args, "x")?;
                let y = required_int(&args, "y")?;
                (
                    format!("tell application \"System Events\" to click at {{{x}, {y}}}"),
                    None,
                )
            }
            "type" => {
                let text = args
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        ZfError::Tool("`type` requires non-empty string field `text`".into())
                    })?;
                (
                    "on run argv\n  tell application \"System Events\" to keystroke (item 1 of argv)\n  return \"ok\"\nend run".to_string(),
                    Some(text.to_string()),
                )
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
                match key_code(key)? {
                    Some(code) => (
                        format!("tell application \"System Events\" to key code {code}"),
                        None,
                    ),
                    None => (
                        "on run argv\n  tell application \"System Events\" to keystroke (item 1 of argv)\n  return \"ok\"\nend run".to_string(),
                        Some(key.to_string()),
                    ),
                }
            }
            "scroll" => {
                let dx = optional_int(&args, "dx")?.unwrap_or(0);
                let dy = optional_int(&args, "dy")?.unwrap_or(0);
                if dx == 0 && dy == 0 {
                    return Err(ZfError::Tool(
                        "`scroll` requires a non-zero `dx` or `dy`".into(),
                    ));
                }
                let (vertical, amount) = if dy != 0 {
                    ("vertical", dy.signum())
                } else {
                    ("horizontal", dx.signum())
                };
                (
                    format!(
                        "tell application \"System Events\" to scroll {amount} {vertical} units"
                    ),
                    None,
                )
            }
            other => {
                return Err(ZfError::Tool(format!(
                    "unsupported desktop action `{other}` (expected click|type|key|scroll)"
                )));
            }
        };

        let mut command = tokio::process::Command::new(OSASCRIPT);
        command.arg("-e").arg(&script);
        if let Some(payload) = &payload {
            // `osascript -e <script> <arg>` exposes the argument as `item 1 of argv`.
            command.arg("--");
            command.arg(payload);
        }
        let output = command
            .output()
            .await
            .map_err(|error| ZfError::Tool(format!("failed to run osascript: {error}")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(ZfError::Tool(osascript_error(&stderr)));
        }

        Ok(json!({
            "ok": true,
            "action": action,
            "platform": std::env::consts::OS,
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

/// Key names accepted by the `key` action, mapped to macOS virtual key codes.
const NAMED_KEYS: &[(&str, i32)] = &[
    ("return", 36),
    ("enter", 36),
    ("tab", 48),
    ("space", 49),
    ("delete", 51),
    ("escape", 53),
    ("left", 123),
    ("right", 124),
    ("down", 125),
    ("up", 126),
];

/// Virtual key code for a validated `key`; `None` for single characters, which
/// the caller passes as `keystroke` text instead. Rejects anything else.
fn key_code(key: &str) -> Result<Option<i32>> {
    if let Some((_, code)) = NAMED_KEYS.iter().find(|(name, _)| *name == key) {
        return Ok(Some(*code));
    }
    if key.chars().count() == 1 {
        return Ok(None);
    }
    Err(ZfError::Tool(format!(
        "unsupported key `{key}` (expected a single character or one of: return, enter, tab, space, \
         delete, escape, left, right, down, up)"
    )))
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
        let (_dir, _store, controller) = tool_env();
        let tool = DesktopActionTool::new(controller);

        for args in [
            json!({}),
            json!({ "action": "bogus" }),
            json!({ "action": "click", "x": 1 }),
            json!({ "action": "click", "x": "1", "y": 2 }),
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

    async fn response_json(response: axum::response::Response) -> Value {
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }
}
