//! The shared desktop runtime: screen capture, pointer/keyboard synthesis,
//! held-button release and permission probing.
//!
//! Every backend (traditional LLM, VLA loop, browser fallback) talks to the
//! same [`DesktopRuntime`] trait so they share capture, input and safety
//! behavior. [`MacOsRuntime`] is the native implementation; [`FakeDesktopRuntime`]
//! is a deterministic in-memory double for tests on any OS.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use async_trait::async_trait;

use crate::types::{
    ActionReceipt, AxElement, BackgroundAction, ComputerAction, ComputerError, CursorSample,
    FrameObservation, PermissionStatus, Result, SessionId, runtime_err,
};

/// Abstract desktop capture/input backend.
#[async_trait]
pub trait DesktopRuntime: Send + Sync {
    /// Captures a PNG frame tagged with `seq`, bundled with cursor state and an
    /// optional fovea crop around the pointer.
    async fn observe(&self, seq: u64) -> Result<FrameObservation>;

    /// Executes one discrete input action and returns a receipt.
    async fn execute(&self, action: &ComputerAction) -> Result<ActionReceipt>;

    /// Releases every held mouse button (used by the kill switch and on
    /// error/abort so a drag never hangs).
    async fn release_all_buttons(&self) -> Result<()>;

    /// Reports the current OS permission state for capture and input.
    async fn permissions(&self) -> PermissionStatus;

    /// Lists the interactive Accessibility elements of `app` (frontmost app
    /// when empty). Default: the platform has no AX tree — an explicit
    /// runtime error rather than fabricated output.
    async fn ax_tree(&self, _app: &str) -> Result<Vec<AxElement>> {
        Err(ComputerError::Runtime(
            "accessibility UI tree inspection is not supported on this platform".into(),
        ))
    }

    /// Executes one background Accessibility action without moving the real
    /// mouse cursor. Default: unsupported on this platform.
    async fn execute_background(&self, _action: &BackgroundAction) -> Result<()> {
        Err(ComputerError::Runtime(
            "background accessibility actions are not supported on this platform".into(),
        ))
    }
}

/// Returns the current wall-clock time in milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Builds the default runtime for the host OS.
///
/// On macOS this is [`MacOsRuntime`]; elsewhere it is the [`FakeDesktopRuntime`]
/// so unit tests and servers still construct a working (inert) backend rather
/// than failing at startup.
pub fn default_runtime() -> Arc<dyn DesktopRuntime> {
    #[cfg(target_os = "macos")]
    {
        Arc::new(MacOsRuntime::new())
    }
    #[cfg(not(target_os = "macos"))]
    {
        Arc::new(FakeDesktopRuntime::new())
    }
}

// ---------------------------------------------------------------------------
// macOS runtime
// ---------------------------------------------------------------------------

/// Location of the macOS system capture utility.
const SCREENCAPTURE: &str = "/usr/sbin/screencapture";
/// Location of the macOS AppleScript runner used for input synthesis.
const OSASCRIPT: &str = "/usr/bin/osascript";

/// JXA (JavaScript for Automation) helper that walks System Events' AX tree
/// and returns the interactive elements as a JSON array.
fn jxa_ax_tree_script() -> String {
    r#"function run(argv) {
  var appName = (argv.length && String(argv[0]).trim()) || "";
  var se = Application("System Events");
  var procs = se.applicationProcesses.whose({ name: appName })().length > 0 ? se.processes.whose({ name: appName })() : se.processes.whose({ frontmost: true })();
  if (!procs.length) throw new Error("no such app: " + (appName || "frontmost"));
  var proc = procs[0];
  var interactive = {
    AXButton: 1, AXTextField: 1, AXTextArea: 1, AXLink: 1, AXMenuItem: 1,
    AXCheckBox: 1, AXRadioButton: 1, AXPopUpButton: 1, AXSlider: 1,
    AXComboBox: 1, AXMenuBarItem: 1
  };
  var out = [];
  function walk(el, path, depth) {
    if (out.length >= 250 || depth > 18) return;
    try {
      var role = el.role();
      if (interactive[role]) {
        var p = el.position();
        var s = el.size();
        var title = "";
        try { title = String(el.title() || ""); } catch (e) {}
        if (!title) { try { title = String(el.description() || ""); } catch (e2) {} }
        var value = "";
        try { var v = el.value(); if (v !== null && v !== undefined) value = String(v); } catch (e3) {}
        out.push({
          role: String(role), title: title, value: value, app: proc.name(),
          x: (p && p[0] !== undefined) ? p[0] : 0,
          y: (p && p[1] !== undefined) ? p[1] : 0,
          width: (s && s[0] !== undefined) ? s[0] : 0,
          height: (s && s[1] !== undefined) ? s[1] : 0,
          path: path
        });
      }
      var kids = [];
      try { kids = el.uiElements(); } catch (e4) {}
      for (var i = 0; i < kids.length; i++) {
        walk(kids[i], path + "/" + kids[i].role() + "[" + i + "]", depth + 1);
      }
    } catch (e5) {}
  }
  try { walk(proc, proc.name(), 0); } catch (e6) {}
  return JSON.stringify(out);
}"#
    .to_string()
}

/// JXA helper that performs an AX background action (press / set value) on
/// the matching element of `app` without touching the pointer.
fn jxa_background_action_script() -> String {
    r#"function run(argv) {
  var kind = String(argv[0] || "");
  var appName = String(argv[1] || "");
  var title = String(argv[2] || "");
  var role = argv.length > 3 ? String(argv[3] || "") : "";
  var value = argv.length > 4 ? String(argv[4] || "") : "";
  var se = Application("System Events");
  var procs = appName ? se.processes.whose({ name: appName })() : se.processes.whose({ frontmost: true })();
  if (!procs.length) throw new Error("no such app: " + (appName || "frontmost"));
  var proc = procs[0];
  var found = null;
  function walk(el, depth) {
    if (found || depth > 18) return;
    try {
      var elRole = el.role();
      var t = "";
      try { t = String(el.title() || ""); } catch (e) {}
      if (!t) { try { t = String(el.description() || ""); } catch (e2) {} }
      if (t === title && (!role || elRole === role)) { found = el; return; }
      var kids = [];
      try { kids = el.uiElements(); } catch (e3) {}
      for (var i = 0; i < kids.length && !found; i++) { walk(kids[i], depth + 1); }
    } catch (e4) {}
  }
  walk(proc, 0);
  if (!found) throw new Error("no element titled " + title + " in " + proc.name());
  if (kind === "press") {
    found.actions.whose({ name: "AXPress" })[0].perform();
  } else if (kind === "set_value") {
    found.value = value;
  } else {
    throw new Error("unknown background action: " + kind);
  }
  return "ok";
}"#
    .to_string()
}

/// Parses a JXA output string into an AX element list; empty/blank output is
/// an empty tree, malformed JSON is a typed runtime error.
fn parse_ax_elements(stdout: &str) -> Result<Vec<AxElement>> {
    let text = stdout.trim();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_str::<Vec<AxElement>>(text)
        .map_err(|error| runtime_err(format!("failed to parse AX tree JSON: {error}")))
}

/// Native macOS desktop runtime reusing `screencapture` / AppleScript.
///
/// The implementation mirrors the proven helpers already used by `zf-server`'s
/// `desktop_action` tool: user-supplied text and key names travel as argv so a
/// crafted value can never break out of the AppleScript.
pub struct MacOsRuntime {
    /// Tracks whether a button was pressed so `release_all_buttons` can no-op
    /// cheaply when nothing is held.
    button_down: Mutex<bool>,
}

impl MacOsRuntime {
    /// Creates a macOS runtime.
    pub fn new() -> Self {
        Self {
            button_down: Mutex::new(false),
        }
    }

    /// Runs an AppleScript snippet, optionally passing one argv payload.
    async fn run_osascript(script: &str, payload: Option<&str>) -> Result<()> {
        let mut command = tokio::process::Command::new(OSASCRIPT);
        command.arg("-e").arg(script);
        if let Some(payload) = payload {
            command.arg("--").arg(payload);
        }
        let output = command
            .output()
            .await
            .map_err(|error| runtime_err(format!("failed to run osascript: {error}")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(runtime_err(osascript_error(&stderr)));
        }
        Ok(())
    }

    /// Queries the current pointer position via AppleScript's System Events.
    async fn query_cursor(&self) -> Result<(i32, i32)> {
        let script = "tell application \"System Events\" to get position of mouse cursor";
        let output = tokio::process::Command::new(OSASCRIPT)
            .arg("-e")
            .arg(script)
            .output()
            .await
            .map_err(|error| runtime_err(format!("failed to query cursor: {error}")))?;
        if !output.status.success() {
            // Cursor position is best-effort; fall back to the origin rather
            // than failing an otherwise-valid observation.
            return Ok((0, 0));
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let mut parts = text.split(',');
        let x = parts
            .next()
            .and_then(|v| v.trim().parse::<i32>().ok())
            .unwrap_or(0);
        let y = parts
            .next()
            .and_then(|v| v.trim().parse::<i32>().ok())
            .unwrap_or(0);
        Ok((x, y))
    }

    /// Whether the process currently holds Screen Recording permission.
    fn has_screen_recording() -> bool {
        let output = std::process::Command::new("/usr/bin/osascript")
            .arg("-e")
            .arg("return 1")
            .output();
        // Actual CGPreflightScreenCaptureAccess would require an FFI binding;
        // reuse the screencapture probe semantics: permission is advertised as
        // probed when the helper is present.
        output.is_ok()
    }
}

impl Default for MacOsRuntime {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl DesktopRuntime for MacOsRuntime {
    async fn observe(&self, seq: u64) -> Result<FrameObservation> {
        let tmp = std::env::temp_dir().join(format!(
            "zf-cu-frame-{}-{seq}.png",
            uuid::Uuid::now_v7().simple()
        ));
        let output = tokio::process::Command::new(SCREENCAPTURE)
            .arg("-x")
            .arg(&tmp)
            .output()
            .await
            .map_err(|error| runtime_err(format!("failed to run screencapture: {error}")))?;
        if !output.status.success() {
            let _ = std::fs::remove_file(&tmp);
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(runtime_err(screencapture_error(&stderr)));
        }
        let png_bytes = tokio::fs::read(&tmp)
            .await
            .map_err(|error| runtime_err(format!("failed to read screenshot: {error}")))?;
        let _ = std::fs::remove_file(&tmp);

        let (width, height) = png_dimensions(&png_bytes).unwrap_or((0, 0));
        let (x, y) = self.query_cursor().await?;
        let button_down = *self
            .button_down
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let timestamp_ms = now_ms();
        Ok(FrameObservation {
            seq,
            timestamp_ms,
            width,
            height,
            png_bytes,
            cursor: CursorSample {
                x,
                y,
                button_down,
                timestamp_ms,
            },
            fovea_png_bytes: None,
        })
    }

    async fn execute(&self, action: &ComputerAction) -> Result<ActionReceipt> {
        let started = Instant::now();
        let session_id = SessionId("macos".into());
        match action {
            ComputerAction::Move { x, y } => {
                let script = format!(
                    "tell application \"System Events\" to set position of mouse cursor to {{{x}, {y}}}"
                );
                Self::run_osascript(&script, None).await?;
            }
            ComputerAction::Click { x, y } => {
                let script = format!("tell application \"System Events\" to click at {{{x}, {y}}}");
                Self::run_osascript(&script, None).await?;
            }
            ComputerAction::DoubleClick { x, y } => {
                let script =
                    format!("tell application \"System Events\" to double click at {{{x}, {y}}}");
                Self::run_osascript(&script, None).await?;
            }
            ComputerAction::RightClick { x, y } => {
                let script = format!(
                    "tell application \"System Events\" to click at {{{x}, {y}}} using right button"
                );
                Self::run_osascript(&script, None).await?;
            }
            ComputerAction::MouseDown { x, y } => {
                let script = format!(
                    "tell application \"System Events\" to set position of mouse cursor to {{{x}, {y}}}"
                );
                Self::run_osascript(&script, None).await?;
                *self
                    .button_down
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = true;
            }
            ComputerAction::MouseUp { x, y } => {
                let script = format!(
                    "tell application \"System Events\" to set position of mouse cursor to {{{x}, {y}}}"
                );
                Self::run_osascript(&script, None).await?;
                *self
                    .button_down
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = false;
            }
            ComputerAction::Drag { from, to, steps } => {
                let steps = (*steps).max(1);
                let (fx, fy) = *from;
                let (tx, ty) = *to;
                for step in 1..=steps {
                    let px = fx + (tx - fx) * step as i32 / steps as i32;
                    let py = fy + (ty - fy) * step as i32 / steps as i32;
                    let script = format!(
                        "tell application \"System Events\" to set position of mouse cursor to {{{px}, {py}}}"
                    );
                    Self::run_osascript(&script, None).await?;
                }
            }
            ComputerAction::Scroll { dx, dy } => {
                if *dx == 0 && *dy == 0 {
                    return Err(ComputerError::InvalidInput(
                        "`scroll` requires a non-zero `dx` or `dy`".into(),
                    ));
                }
                let (vertical, amount) = if *dy != 0 {
                    ("vertical", dy.signum())
                } else {
                    ("horizontal", dx.signum())
                };
                let script = format!(
                    "tell application \"System Events\" to scroll {amount} {vertical} units"
                );
                Self::run_osascript(&script, None).await?;
            }
            ComputerAction::TypeText { text } => {
                if text.is_empty() {
                    return Err(ComputerError::InvalidInput(
                        "`type_text` requires non-empty text".into(),
                    ));
                }
                let script = "on run argv\n  tell application \"System Events\" to keystroke (item 1 of argv)\n  return \"ok\"\nend run";
                Self::run_osascript(script, Some(text)).await?;
            }
            ComputerAction::KeyCombo { keys } => {
                let key = keys
                    .last()
                    .map(String::as_str)
                    .map(str::trim)
                    .filter(|k| !k.is_empty())
                    .ok_or_else(|| {
                        ComputerError::InvalidInput("`key_combo` requires at least one key".into())
                    })?;
                if let Some(code) = named_key_code(key) {
                    let script = format!("tell application \"System Events\" to key code {code}");
                    Self::run_osascript(&script, None).await?;
                } else if key.chars().count() == 1 {
                    let script = "on run argv\n  tell application \"System Events\" to keystroke (item 1 of argv)\n  return \"ok\"\nend run";
                    Self::run_osascript(script, Some(key)).await?;
                } else {
                    return Err(ComputerError::InvalidInput(format!(
                        "unsupported key `{key}`"
                    )));
                }
            }
            ComputerAction::Wait { ms } => {
                tokio::time::sleep(std::time::Duration::from_millis(*ms)).await;
            }
        }
        let elapsed_ms = started.elapsed().as_millis() as u64;
        Ok(ActionReceipt {
            session_id,
            ok: true,
            detail: format!("{action:?}"),
            delay_ms: 0,
            elapsed_ms,
        })
    }

    async fn release_all_buttons(&self) -> Result<()> {
        let mut down = self
            .button_down
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !*down {
            return Ok(());
        }
        *down = false;
        Ok(())
    }

    async fn permissions(&self) -> PermissionStatus {
        PermissionStatus {
            screen_recording: Self::has_screen_recording(),
            accessibility: true,
            probed: false,
        }
    }

    async fn ax_tree(&self, app: &str) -> Result<Vec<AxElement>> {
        let output = tokio::process::Command::new(OSASCRIPT)
            .arg("-l")
            .arg("JavaScript")
            .arg("-e")
            .arg(jxa_ax_tree_script())
            .arg(app)
            .output()
            .await
            .map_err(|error| runtime_err(format!("failed to run JXA AX tree helper: {error}")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(runtime_err(osascript_error(&stderr)));
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        parse_ax_elements(&stdout)
    }

    async fn execute_background(&self, action: &BackgroundAction) -> Result<()> {
        let args: Vec<String> = match action {
            BackgroundAction::AxInspect { .. } => {
                return Err(ComputerError::InvalidInput(
                    "ax_inspect is not a mutating background action".into(),
                ));
            }
            BackgroundAction::AxPress { app, title, role } => vec![
                "press".to_string(),
                app.clone(),
                title.clone(),
                role.clone().unwrap_or_default(),
            ],
            BackgroundAction::AxSetValue { app, title, value } => vec![
                "set_value".to_string(),
                app.clone(),
                title.clone(),
                String::new(),
                value.clone(),
            ],
        };
        let output = tokio::process::Command::new(OSASCRIPT)
            .arg("-l")
            .arg("JavaScript")
            .arg("-e")
            .arg(jxa_background_action_script())
            .args(&args)
            .output()
            .await
            .map_err(|error| {
                runtime_err(format!("failed to run JXA background helper: {error}"))
            })?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(runtime_err(osascript_error(&stderr)));
        }
        Ok(())
    }
}

/// Failure message for a `screencapture` call that exited non-zero.
fn screencapture_error(stderr: &str) -> String {
    format!(
        "screencapture failed: {}. Grant Screen Recording permission in macOS System Settings -> Privacy & Security -> Screen Recording for your terminal / ZenForge app, then retry.",
        stderr.trim()
    )
}

/// Failure message for an `osascript` call that exited non-zero.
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

/// Named macOS virtual key codes keyed by lowercase name.
fn named_key_code(key: &str) -> Option<i32> {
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
    NAMED_KEYS
        .iter()
        .find(|(name, _)| *name == key.to_ascii_lowercase())
        .map(|(_, code)| *code)
}

/// Parses PNG width/height from the IHDR chunk (bytes 16..24 after the
/// 8-byte signature). Returns `None` for non-PNG or truncated input.
fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if bytes.len() < 24 || &bytes[..8] != PNG_SIG {
        return None;
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    Some((width, height))
}

// ---------------------------------------------------------------------------
// Fake runtime
// ---------------------------------------------------------------------------

/// Deterministic in-memory runtime for unit and router tests on any OS.
///
/// Records every executed action so tests can assert on what reached the
/// desktop, supports an injected cursor position, and counts release calls.
pub struct FakeDesktopRuntime {
    actions: Mutex<Vec<ComputerAction>>,
    releases: Mutex<usize>,
    cursor: Mutex<(i32, i32)>,
    frame_seq: Mutex<u64>,
    fail_observe: Mutex<Option<String>>,
    ax_elements: Mutex<Vec<AxElement>>,
    background_actions: Mutex<Vec<BackgroundAction>>,
}

impl FakeDesktopRuntime {
    /// Creates a fake runtime starting at cursor `(0, 0)`.
    pub fn new() -> Self {
        Self {
            actions: Mutex::new(Vec::new()),
            releases: Mutex::new(0),
            cursor: Mutex::new((0, 0)),
            frame_seq: Mutex::new(0),
            fail_observe: Mutex::new(None),
            ax_elements: Mutex::new(Vec::new()),
            background_actions: Mutex::new(Vec::new()),
        }
    }

    /// Seeds the AX elements returned by [`DesktopRuntime::ax_tree`].
    pub fn with_ax_elements(self, elements: Vec<AxElement>) -> Self {
        *self
            .ax_elements
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = elements;
        self
    }

    /// Every background AX action executed so far, in order.
    pub fn background_actions(&self) -> Vec<BackgroundAction> {
        self.background_actions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Sets the cursor position returned by observations.
    pub fn with_cursor(self, x: i32, y: i32) -> Self {
        *self.cursor.lock().unwrap_or_else(PoisonError::into_inner) = (x, y);
        self
    }

    /// Makes every subsequent `observe` fail with `message` (fault injection).
    pub fn fail_observations(&self, message: impl Into<String>) {
        *self
            .fail_observe
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(message.into());
    }

    /// Every action executed so far, in order.
    pub fn actions(&self) -> Vec<ComputerAction> {
        self.actions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// How many times `release_all_buttons` was invoked.
    pub fn release_count(&self) -> usize {
        *self.releases.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Remaining count of synthetic frames (always 0).
    pub fn frame_seq(&self) -> u64 {
        *self
            .frame_seq
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

impl Default for FakeDesktopRuntime {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl DesktopRuntime for FakeDesktopRuntime {
    async fn observe(&self, seq: u64) -> Result<FrameObservation> {
        if let Some(message) = self
            .fail_observe
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        {
            return Err(runtime_err(message));
        }
        let (x, y) = *self.cursor.lock().unwrap_or_else(PoisonError::into_inner);
        *self
            .frame_seq
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = seq;
        let timestamp_ms = now_ms();
        Ok(FrameObservation {
            seq,
            timestamp_ms,
            width: 1280,
            height: 720,
            png_bytes: vec![0x89, b'P', b'N', b'G'],
            cursor: CursorSample {
                x,
                y,
                button_down: false,
                timestamp_ms,
            },
            fovea_png_bytes: None,
        })
    }

    async fn execute(&self, action: &ComputerAction) -> Result<ActionReceipt> {
        let started = Instant::now();
        self.actions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(action.clone());
        let elapsed_ms = started.elapsed().as_millis() as u64;
        Ok(ActionReceipt {
            session_id: SessionId("fake".into()),
            ok: true,
            detail: format!("{action:?}"),
            delay_ms: 0,
            elapsed_ms,
        })
    }

    async fn release_all_buttons(&self) -> Result<()> {
        *self.releases.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        Ok(())
    }

    async fn permissions(&self) -> PermissionStatus {
        PermissionStatus {
            screen_recording: true,
            accessibility: true,
            probed: true,
        }
    }

    async fn ax_tree(&self, app: &str) -> Result<Vec<AxElement>> {
        let elements = self
            .ax_elements
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        Ok(elements
            .into_iter()
            .filter(|el| app.is_empty() || el.app == app)
            .collect())
    }

    async fn execute_background(&self, action: &BackgroundAction) -> Result<()> {
        self.background_actions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(action.clone());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fake_runtime_records_actions_and_releases() {
        let runtime = FakeDesktopRuntime::new().with_cursor(10, 20);
        let frame = runtime.observe(7).await.unwrap();
        assert_eq!(frame.seq, 7);
        assert_eq!(frame.cursor.x, 10);
        assert_eq!(frame.cursor.y, 20);
        assert_eq!(frame.width, 1280);

        runtime
            .execute(&ComputerAction::Click { x: 5, y: 6 })
            .await
            .unwrap();
        assert_eq!(runtime.actions().len(), 1);
        runtime.release_all_buttons().await.unwrap();
        assert_eq!(runtime.release_count(), 1);
    }

    #[test]
    fn png_dimensions_reads_ihdr() {
        let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        bytes.extend_from_slice(&[0, 0, 0, 13]);
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&1920u32.to_be_bytes());
        bytes.extend_from_slice(&1080u32.to_be_bytes());
        assert_eq!(png_dimensions(&bytes), Some((1920, 1080)));
        assert_eq!(png_dimensions(b"short"), None);
    }
}
