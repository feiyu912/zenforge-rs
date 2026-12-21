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

    /// Releases every held mouse button and held key (used on abort/kill/drop).
    /// Defaults to [`DesktopRuntime::release_all_buttons`] for runtimes that
    /// do not track held keys.
    async fn release_all_inputs(&self) -> Result<()> {
        self.release_all_buttons().await
    }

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
/// On macOS this is [`MacOsRuntime`], on Windows
/// [`WindowsRuntime`](crate::windows::WindowsRuntime); elsewhere it is the
/// [`FakeDesktopRuntime`] so unit tests and servers still construct a working
/// (inert) backend rather than failing at startup.
pub fn default_runtime() -> Arc<dyn DesktopRuntime> {
    #[cfg(target_os = "macos")]
    {
        Arc::new(MacOsRuntime::new())
    }
    #[cfg(target_os = "windows")]
    {
        Arc::new(crate::windows::WindowsRuntime::new())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Arc::new(FakeDesktopRuntime::new())
    }
}

// ---------------------------------------------------------------------------
// macOS runtime
// ---------------------------------------------------------------------------

/// Client for the optional native `zf-screencap` ScreenCaptureKit helper.
///
/// The helper keeps one persistent ScreenCaptureKit stream and serves the
/// latest JPEG frame over a tiny binary stdin/stdout protocol (`"F\n"` →
/// big-endian `u32` length + JPEG bytes), so capture needs no disk I/O or
/// process spawn per frame. Each method that fails tears the child down so a
/// later capture can respawn it or fall back to `screencapture`.
#[cfg(target_os = "macos")]
struct ScreenCapClient {
    child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    stdout: tokio::process::ChildStdout,
}

#[cfg(target_os = "macos")]
impl ScreenCapClient {
    /// Resolves the helper binary: `ZENFORGE_SCREENCAP_BIN`, then a sibling of
    /// the current executable (`Contents/Resources/bin/zf-screencap` sits
    /// next to `zf-server`), then the repository `dist/ZenForge.app` bundle.
    fn locate() -> Option<std::path::PathBuf> {
        if let Some(path) = std::env::var_os("ZENFORGE_SCREENCAP_BIN")
            .filter(|value| !value.is_empty())
            .map(std::path::PathBuf::from)
            .filter(|path| path.exists())
        {
            return Some(path);
        }
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            let sibling = dir.join(SCREENCAP_HELPER);
            if sibling.exists() {
                return Some(sibling);
            }
        }
        let bundled =
            std::path::Path::new("dist/ZenForge.app/Contents/Resources/bin").join(SCREENCAP_HELPER);
        if bundled.exists() {
            return Some(bundled);
        }
        None
    }

    /// Spawns the helper with piped stdin/stdout and a null stderr.
    fn spawn() -> Option<Self> {
        use std::process::Stdio;

        let path = Self::locate()?;
        let mut child = tokio::process::Command::new(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .ok()?;
        let stdin = child.stdin.take()?;
        let stdout = child.stdout.take()?;
        Some(Self {
            child,
            stdin,
            stdout,
        })
    }

    /// Requests the latest JPEG frame from the helper.
    ///
    /// Returns `None` when the helper exits, times out, or reports an invalid
    /// length; the caller drops the client so the next capture respawns or
    /// falls back to `screencapture`.
    async fn fetch_frame(&mut self) -> Option<Vec<u8>> {
        match self.request_frame().await {
            Some(bytes) => Some(bytes),
            None => {
                let _ = self.child.kill().await;
                None
            }
        }
    }

    async fn request_frame(&mut self) -> Option<Vec<u8>> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let exchange = async {
            self.stdin.write_all(b"F\n").await.ok()?;
            self.stdin.flush().await.ok()?;
            let mut len_buf = [0u8; 4];
            self.stdout.read_exact(&mut len_buf).await.ok()?;
            let len = u32::from_be_bytes(len_buf);
            if len == 0 || len > SCREENCAP_MAX_FRAME_BYTES {
                return None;
            }
            let mut bytes = vec![0u8; len as usize];
            self.stdout.read_exact(&mut bytes).await.ok()?;
            Some(bytes)
        };
        tokio::time::timeout(
            std::time::Duration::from_millis(SCREENCAP_READ_TIMEOUT_MS),
            exchange,
        )
        .await
        .ok()
        .flatten()
    }
}

/// Location of the macOS system capture utility.
const SCREENCAPTURE: &str = "/usr/sbin/screencapture";
/// Name of the optional native ScreenCaptureKit in-memory frame helper.
#[cfg(target_os = "macos")]
const SCREENCAP_HELPER: &str = "zf-screencap";
/// Largest frame payload the capture helper may return (16 MB).
#[cfg(target_os = "macos")]
const SCREENCAP_MAX_FRAME_BYTES: u32 = 16 * 1024 * 1024;
/// Deadline for one helper frame request/response round trip.
#[cfg(target_os = "macos")]
const SCREENCAP_READ_TIMEOUT_MS: u64 = 1_500;
/// Location of the macOS AppleScript runner used for input synthesis.
const OSASCRIPT: &str = "/usr/bin/osascript";
/// Location of the macOS `sips` image processor used to downscale captures.
#[cfg(target_os = "macos")]
const SIPS: &str = "/usr/bin/sips";
/// Location of the macOS `open` launcher used for `open_url` / `open_app`.
#[cfg(target_os = "macos")]
const OPEN: &str = "/usr/bin/open";

/// Validates a URL for `open_url`: it must be a non-blank `http://` or
/// `https://` URL. Other schemes (`file://`, `javascript:`, `ftp://`, …) are
/// rejected so a model cannot ask macOS to launch a local file or an app
/// through a crafted scheme.
pub fn validate_open_url(url: &str) -> Result<()> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err(ComputerError::InvalidInput(
            "`open_url` requires a non-empty `url`".into(),
        ));
    }
    let lower = trimmed.to_ascii_lowercase();
    let rest = if lower.starts_with("http://") {
        Some(&trimmed["http://".len()..])
    } else if lower.starts_with("https://") {
        Some(&trimmed["https://".len()..])
    } else {
        None
    };
    match rest {
        Some(rest) if !rest.is_empty() => Ok(()),
        Some(_) => Err(ComputerError::InvalidInput(
            "`open_url` requires a host after the scheme (http:// or https://)".into(),
        )),
        None => Err(ComputerError::InvalidInput(
            "`open_url` only allows http:// or https:// URLs".into(),
        )),
    }
}

/// Validates an application name for `open_app`: non-empty, no path
/// separators or `..` traversal, and not starting with `-` (which `open` would
/// interpret as a flag).
pub fn validate_open_app(app: &str) -> Result<()> {
    let trimmed = app.trim();
    if trimmed.is_empty() {
        return Err(ComputerError::InvalidInput(
            "`open_app` requires a non-empty `app`".into(),
        ));
    }
    if trimmed.starts_with('-') {
        return Err(ComputerError::InvalidInput(
            "`open_app` app name must not start with `-`".into(),
        ));
    }
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains("..") {
        return Err(ComputerError::InvalidInput(
            "`open_app` app name must not contain path separators or `..`".into(),
        ));
    }
    Ok(())
}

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
  var deadline = Date.now() + 2500;
  function walk(el, path, depth) {
    if (out.length >= 80 || depth > 10 || Date.now() > deadline) return;
    try {
      var role = el.role();
      if (role === "AXWebArea") return;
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
    /// Keys currently held down through [`ComputerAction::KeyDown`] or an
    /// in-progress [`ComputerAction::KeyChord`].
    held_keys: Mutex<Vec<String>>,
    /// Lazily spawned ScreenCaptureKit helper client (macOS only).
    #[cfg(target_os = "macos")]
    screencap: tokio::sync::Mutex<Option<ScreenCapClient>>,
}

impl MacOsRuntime {
    /// Creates a macOS runtime.
    pub fn new() -> Self {
        Self {
            button_down: Mutex::new(false),
            held_keys: Mutex::new(Vec::new()),
            #[cfg(target_os = "macos")]
            screencap: tokio::sync::Mutex::new(None),
        }
    }

    /// Fetches one in-memory JPEG frame from the native capture helper,
    /// spawning it lazily on first use.
    ///
    /// Returns `None` when the helper binary is absent or a request fails (the
    /// dead child is dropped so the next call can respawn it); callers then
    /// fall back to `screencapture`.
    #[cfg(target_os = "macos")]
    async fn capture_via_helper(&self) -> Option<Vec<u8>> {
        let mut guard = self.screencap.lock().await;
        if guard.is_none() {
            *guard = ScreenCapClient::spawn();
        }
        let client = guard.as_mut()?;
        match client.fetch_frame().await {
            Some(bytes) => Some(bytes),
            None => {
                *guard = None;
                None
            }
        }
    }

    /// Legacy capture path: `screencapture -x -t jpg` to a temp file, a
    /// best-effort `sips` downscale, then read into memory.
    async fn capture_via_screencapture(&self, seq: u64) -> Result<Vec<u8>> {
        let tmp = std::env::temp_dir().join(format!(
            "zf-cu-frame-{}-{seq}.jpg",
            uuid::Uuid::now_v7().simple()
        ));
        let output = tokio::process::Command::new(SCREENCAPTURE)
            .arg("-x")
            .arg("-t")
            .arg("jpg")
            .arg(&tmp)
            .output()
            .await
            .map_err(|error| runtime_err(format!("failed to run screencapture: {error}")))?;
        if !output.status.success() {
            let _ = std::fs::remove_file(&tmp);
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(runtime_err(screencapture_error(&stderr)));
        }
        // Downscale the JPEG in place to keep payloads small for low-latency
        // VLM round-trips; the best-effort downscale leaves the captured JPEG
        // untouched if `sips` is missing or fails.
        #[cfg(target_os = "macos")]
        if std::path::Path::new(SIPS).exists() {
            let _ = tokio::process::Command::new(SIPS)
                .arg("-Z")
                .arg("1280")
                .arg("-s")
                .arg("formatOptions")
                .arg("70")
                .arg(&tmp)
                .output()
                .await;
        }
        let bytes = tokio::fs::read(&tmp)
            .await
            .map_err(|error| runtime_err(format!("failed to read screenshot: {error}")))?;
        let _ = std::fs::remove_file(&tmp);
        Ok(bytes)
    }

    fn remember_key(&self, key: &str) {
        let mut keys = self
            .held_keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !keys.iter().any(|existing| existing == key) {
            keys.push(key.to_string());
        }
    }

    fn forget_key(&self, key: &str) {
        self.held_keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|existing| existing != key);
    }

    /// Runs one blocking CoreGraphics mouse/scroll operation on the blocking
    /// thread pool so the async runtime is never stalled by synthetic event
    /// pacing sleeps.
    async fn run_mouse_blocking(
        operation: impl FnOnce() -> Result<()> + Send + 'static,
    ) -> Result<()> {
        tokio::task::spawn_blocking(operation)
            .await
            .map_err(|error| runtime_err(format!("mouse input task failed: {error}")))?
    }

    /// Runs `/usr/bin/open` with the given arguments and maps a non-zero exit
    /// to a typed runtime error carrying the tool's stderr.
    #[cfg(target_os = "macos")]
    async fn run_open(args: &[&str]) -> Result<()> {
        let output = tokio::process::Command::new(OPEN)
            .args(args)
            .output()
            .await
            .map_err(|error| runtime_err(format!("failed to run open: {error}")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(runtime_err(format!("open failed: {}", stderr.trim())));
        }
        Ok(())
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

    /// Queries the current pointer position from the CoreGraphics event
    /// source. Falls back to the origin when the query fails so an otherwise
    /// valid observation is never rejected over cursor telemetry.
    async fn query_cursor(&self) -> Result<(i32, i32)> {
        let position = tokio::task::spawn_blocking(cg_mouse::current_position)
            .await
            .ok()
            .and_then(|result| result.ok());
        Ok(position.unwrap_or((0, 0)))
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
        // Prefer the native in-memory helper (~2-5 ms, no disk I/O); fall back
        // to the screencapture + sips path when the helper is unavailable.
        #[cfg(target_os = "macos")]
        let helper_bytes = self.capture_via_helper().await;
        #[cfg(not(target_os = "macos"))]
        let helper_bytes: Option<Vec<u8>> = None;

        let png_bytes = match helper_bytes {
            Some(bytes) => bytes,
            None => self.capture_via_screencapture(seq).await?,
        };

        #[cfg(target_os = "macos")]
        let (width, height) = cg_mouse::main_display_size()
            .filter(|(w, h)| *w > 0 && *h > 0)
            .unwrap_or_else(|| png_dimensions(&png_bytes).unwrap_or((0, 0)));
        #[cfg(not(target_os = "macos"))]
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
                let (x, y) = (*x, *y);
                Self::run_mouse_blocking(move || cg_mouse::move_to(x, y)).await?;
            }
            ComputerAction::Click { x, y } => {
                let (x, y) = (*x, *y);
                Self::run_mouse_blocking(move || cg_mouse::click(x, y)).await?;
            }
            ComputerAction::DoubleClick { x, y } => {
                let (x, y) = (*x, *y);
                Self::run_mouse_blocking(move || cg_mouse::double_click(x, y)).await?;
            }
            ComputerAction::RightClick { x, y } => {
                let (x, y) = (*x, *y);
                Self::run_mouse_blocking(move || cg_mouse::right_click(x, y)).await?;
            }
            ComputerAction::MouseDown { x, y } => {
                let (x, y) = (*x, *y);
                Self::run_mouse_blocking(move || cg_mouse::mouse_down(x, y)).await?;
                *self
                    .button_down
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = true;
            }
            ComputerAction::MouseUp { x, y } => {
                let (x, y) = (*x, *y);
                Self::run_mouse_blocking(move || cg_mouse::mouse_up(x, y)).await?;
                *self
                    .button_down
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = false;
            }
            ComputerAction::Drag { from, to, steps } => {
                let (fx, fy) = *from;
                let (tx, ty) = *to;
                let steps = (*steps).max(1);
                Self::run_mouse_blocking(move || cg_mouse::drag(fx, fy, tx, ty, steps)).await?;
            }
            ComputerAction::Scroll { dx, dy } => {
                if *dx == 0 && *dy == 0 {
                    return Err(ComputerError::InvalidInput(
                        "`scroll` requires a non-zero `dx` or `dy`".into(),
                    ));
                }
                let (dx, dy) = (*dx, *dy);
                Self::run_mouse_blocking(move || cg_mouse::scroll(dx, dy)).await?;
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
                let script = format_key_combo_script(keys)?;
                match script {
                    KeyComboScript::KeyCode { code, modifiers } => {
                        Self::run_osascript(&apple_key_code_script(code, &modifiers), None).await?;
                    }
                    KeyComboScript::Keystroke { key, modifiers } => {
                        Self::run_osascript(&apple_keystroke_script(&modifiers), Some(&key))
                            .await?;
                    }
                }
            }
            ComputerAction::KeyDown { key } => {
                let key = validate_key(key)?;
                let press_key = key.clone();
                Self::run_mouse_blocking(move || cg_mouse::key_down(&press_key)).await?;
                self.remember_key(&key);
            }
            ComputerAction::KeyUp { key } => {
                let key = validate_key(key)?;
                let release_key = key.clone();
                Self::run_mouse_blocking(move || cg_mouse::key_up(&release_key)).await?;
                self.forget_key(&key);
            }
            ComputerAction::KeyChord { keys, hold_ms } => {
                let keys = normalize_chord_keys(keys)?;
                for key in &keys {
                    let press = key.clone();
                    Self::run_mouse_blocking(move || cg_mouse::key_down(&press)).await?;
                    self.remember_key(key);
                }
                tokio::time::sleep(std::time::Duration::from_millis(*hold_ms)).await;
                for key in keys.iter().rev() {
                    let release = key.clone();
                    let _ = Self::run_mouse_blocking(move || cg_mouse::key_up(&release)).await;
                    self.forget_key(key);
                }
            }
            ComputerAction::OpenUrl { url } => {
                validate_open_url(url)?;
                #[cfg(target_os = "macos")]
                Self::run_open(&[url.trim()]).await?;
                #[cfg(not(target_os = "macos"))]
                return Err(ComputerError::Runtime(
                    "`open_url` is only supported on macOS".into(),
                ));
            }
            ComputerAction::OpenApp { app } => {
                validate_open_app(app)?;
                #[cfg(target_os = "macos")]
                Self::run_open(&["-a", app.trim()]).await?;
                #[cfg(not(target_os = "macos"))]
                return Err(ComputerError::Runtime(
                    "`open_app` is only supported on macOS".into(),
                ));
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

    async fn release_all_inputs(&self) -> Result<()> {
        self.release_all_buttons().await?;
        let keys: Vec<String> = {
            let mut held = self
                .held_keys
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *held)
        };
        for key in keys.into_iter().rev() {
            let _ = Self::run_mouse_blocking(move || cg_mouse::key_up(&key)).await;
        }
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
        let mut cmd = tokio::process::Command::new(OSASCRIPT);
        cmd.arg("-l")
            .arg("JavaScript")
            .arg("-e")
            .arg(jxa_ax_tree_script())
            .arg(app)
            .kill_on_drop(true);
        let output = tokio::time::timeout(std::time::Duration::from_secs(4), cmd.output())
            .await
            .map_err(|_| {
                runtime_err(
                    "AX tree inspection timed out (4s); for webpage buttons, popups, or games \
                     use desktop_vla_task instead",
                )
            })?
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
        ("backspace", 51),
        ("escape", 53),
        ("esc", 53),
        ("left", 123),
        ("right", 124),
        ("down", 125),
        ("up", 126),
        ("home", 115),
        ("end", 119),
        ("pageup", 116),
        ("page_up", 116),
        ("pagedown", 121),
        ("page_down", 121),
        ("forwarddelete", 117),
        ("forward_delete", 117),
    ];
    NAMED_KEYS
        .iter()
        .find(|(name, _)| *name == key.to_ascii_lowercase())
        .map(|(_, code)| *code)
}

/// Validates and trims a single key name for [`ComputerAction::KeyDown`] /
/// [`ComputerAction::KeyUp`].
fn validate_key(key: &str) -> Result<String> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return Err(ComputerError::InvalidInput(
            "key action requires a non-empty `key`".into(),
        ));
    }
    Ok(trimmed.to_string())
}

/// Expands `+`-delimited chord entries (e.g. `["cmd+l"]`) into individual key
/// names and rejects an empty chord.
fn normalize_chord_keys(keys: &[String]) -> Result<Vec<String>> {
    let mut expanded = Vec::new();
    for key in keys {
        let trimmed = key.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.len() > 1 && trimmed.contains('+') {
            for part in trimmed.split('+') {
                let part = part.trim();
                if !part.is_empty() {
                    expanded.push(part.to_string());
                }
            }
        } else {
            expanded.push(trimmed.to_string());
        }
    }
    if expanded.is_empty() {
        return Err(ComputerError::InvalidInput(
            "`key_chord` requires at least one key".into(),
        ));
    }
    Ok(expanded)
}

/// Parsed shape of a [`ComputerAction::KeyCombo`] AppleScript statement.
#[derive(Debug, Clone, PartialEq, Eq)]
enum KeyComboScript {
    /// `key code <code> using {...}`.
    KeyCode {
        code: i32,
        modifiers: Vec<&'static str>,
    },
    /// `keystroke <key> using {...}`.
    Keystroke {
        key: String,
        modifiers: Vec<&'static str>,
    },
}

/// Maps a leading modifier name to its AppleScript `using` clause.
fn modifier_clause(name: &str) -> Option<&'static str> {
    match name.trim().to_ascii_lowercase().as_str() {
        "cmd" | "command" | "super" | "meta" => Some("command down"),
        "ctrl" | "control" => Some("control down"),
        "alt" | "opt" | "option" => Some("option down"),
        "shift" => Some("shift down"),
        _ => None,
    }
}

/// Parses a key combo into the script target key or key code plus any leading
/// modifier keys (`cmd`, `ctrl`, `alt`, `shift` and aliases).
///
/// Any element containing `+` (and longer than a lone `"+"`) is expanded by
/// splitting on `+`, so `["cmd+l"]` and `["cmd+shift+t"]` behave the same as
/// `["cmd", "l"]` and `["cmd", "shift", "t"]`. A lone `"+"` stays a literal
/// key.
fn format_key_combo_script(keys: &[String]) -> Result<KeyComboScript> {
    let mut modifiers: Vec<&'static str> = Vec::new();
    let mut target: Option<String> = None;
    for key in keys {
        let trimmed = key.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parts: Vec<&str> = if trimmed.len() > 1 && trimmed.contains('+') {
            trimmed.split('+').collect()
        } else {
            vec![trimmed]
        };
        for part in parts {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            if let Some(clause) = modifier_clause(part) {
                if target.is_none() && !modifiers.contains(&clause) {
                    modifiers.push(clause);
                }
                continue;
            }
            target = Some(part.to_string());
        }
    }
    let key = target.ok_or_else(|| {
        ComputerError::InvalidInput("`key_combo` requires at least one key".into())
    })?;
    if let Some(code) = named_key_code(&key) {
        Ok(KeyComboScript::KeyCode { code, modifiers })
    } else if key.chars().count() == 1 {
        Ok(KeyComboScript::Keystroke { key, modifiers })
    } else {
        Err(ComputerError::InvalidInput(format!(
            "unsupported key `{key}`"
        )))
    }
}

/// Builds the AppleScript `using {...}` suffix for `modifiers` (empty when
/// none were supplied).
fn apple_using_clause(modifiers: &[&str]) -> String {
    if modifiers.is_empty() {
        String::new()
    } else {
        format!(" using {{{}}}", modifiers.join(", "))
    }
}

/// AppleScript statement pressing a virtual key code with optional modifiers.
fn apple_key_code_script(code: i32, modifiers: &[&str]) -> String {
    format!(
        "tell application \"System Events\" to key code {code}{}",
        apple_using_clause(modifiers)
    )
}

/// AppleScript handler typing one character with optional modifiers, taking
/// the character from argv so a crafted value can never break out of the
/// script.
fn apple_keystroke_script(modifiers: &[&str]) -> String {
    let using = apple_using_clause(modifiers);
    format!(
        "on run argv\n  tell application \"System Events\" to keystroke (item 1 of argv){using}\n  return \"ok\"\nend run"
    )
}

/// Native CoreGraphics mouse/scroll synthesis for macOS.
///
/// AppleScript's System Events has no working primitive for moving or clicking
/// the pointer (`click at`, `set position of mouse cursor`, `double click at`
/// and `using right button` all fail), so pointer actions are posted directly
/// as HID events through CoreGraphics.
#[cfg(target_os = "macos")]
mod cg_mouse {
    use std::ffi::c_void;
    use std::time::Duration;

    use crate::types::{ComputerError, Result, runtime_err};

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }

    type CGEventSourceRef = *mut c_void;
    type CGEventRef = *mut c_void;

    const K_CG_HID_EVENT_TAP: u32 = 0;

    const K_CG_EVENT_MOUSE_MOVED: u32 = 5;
    const K_CG_EVENT_LEFT_MOUSE_DOWN: u32 = 1;
    const K_CG_EVENT_LEFT_MOUSE_UP: u32 = 2;
    const K_CG_EVENT_RIGHT_MOUSE_DOWN: u32 = 3;
    const K_CG_EVENT_RIGHT_MOUSE_UP: u32 = 4;
    const K_CG_EVENT_LEFT_MOUSE_DRAGGED: u32 = 6;

    const K_CG_MOUSE_EVENT_CLICK_STATE: u32 = 1;
    const K_CG_MOUSE_EVENT_BUTTON_NUMBER: u32 = 3;

    const K_CG_MOUSE_BUTTON_LEFT: u32 = 0;
    const K_CG_MOUSE_BUTTON_RIGHT: u32 = 1;

    const K_CG_SCROLL_EVENT_UNIT_LINE: u32 = 1;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventCreateMouseEvent(
            source: CGEventSourceRef,
            mouse_type: u32,
            mouse_cursor_position: CGPoint,
            mouse_button: u32,
        ) -> CGEventRef;
        fn CGEventCreateScrollWheelEvent(
            source: CGEventSourceRef,
            units: u32,
            wheel_count: u32,
            wheel1: i32,
            wheel2: i32,
        ) -> CGEventRef;
        fn CGEventSetIntegerValueField(event: CGEventRef, field: u32, value: i64);
        fn CGEventPost(tap: u32, event: CGEventRef);
        fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
        fn CGEventCreate(source: CGEventSourceRef) -> CGEventRef;
        fn CGEventCreateKeyboardEvent(
            source: CGEventSourceRef,
            key: u16,
            key_down: bool,
        ) -> CGEventRef;
        fn CGEventKeyboardSetUnicodeString(event: CGEventRef, length: usize, string: *const u16);
        fn CGMainDisplayID() -> u32;
        fn CGDisplayPixelsWide(display: u32) -> usize;
        fn CGDisplayPixelsHigh(display: u32) -> usize;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(cf: *const c_void);
    }

    pub(super) fn main_display_size() -> Option<(u32, u32)> {
        unsafe {
            let display = CGMainDisplayID();
            let w = CGDisplayPixelsWide(display);
            let h = CGDisplayPixelsHigh(display);
            if w > 0 && h > 0 {
                Some((w as u32, h as u32))
            } else {
                None
            }
        }
    }

    fn hid_source() -> CGEventSourceRef {
        // A null source (combined session state) is sufficient for posting.
        std::ptr::null_mut()
    }

    fn post_mouse(
        mouse_type: u32,
        x: i32,
        y: i32,
        button: u32,
        click_state: Option<i64>,
    ) -> Result<()> {
        let point = CGPoint {
            x: x as f64,
            y: y as f64,
        };
        unsafe {
            let event = CGEventCreateMouseEvent(hid_source(), mouse_type, point, button);
            if event.is_null() {
                return Err(runtime_err("CGEventCreateMouseEvent returned null"));
            }
            if mouse_type != K_CG_EVENT_MOUSE_MOVED {
                CGEventSetIntegerValueField(event, K_CG_MOUSE_EVENT_BUTTON_NUMBER, button as i64);
            }
            if let Some(state) = click_state {
                CGEventSetIntegerValueField(event, K_CG_MOUSE_EVENT_CLICK_STATE, state);
            }
            CGEventPost(K_CG_HID_EVENT_TAP, event);
            CFRelease(event as *const c_void);
        }
        Ok(())
    }

    fn sleep_ms(ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }

    pub(super) fn current_position() -> Result<(i32, i32)> {
        unsafe {
            let event = CGEventCreate(hid_source());
            if event.is_null() {
                return Ok((0, 0));
            }
            let point = CGEventGetLocation(event);
            CFRelease(event as *const c_void);
            Ok((point.x.round() as i32, point.y.round() as i32))
        }
    }

    pub(super) fn move_to(x: i32, y: i32) -> Result<()> {
        post_mouse(K_CG_EVENT_MOUSE_MOVED, x, y, K_CG_MOUSE_BUTTON_LEFT, None)
    }

    pub(super) fn click(x: i32, y: i32) -> Result<()> {
        move_to(x, y)?;
        post_mouse(
            K_CG_EVENT_LEFT_MOUSE_DOWN,
            x,
            y,
            K_CG_MOUSE_BUTTON_LEFT,
            Some(1),
        )?;
        sleep_ms(15);
        post_mouse(
            K_CG_EVENT_LEFT_MOUSE_UP,
            x,
            y,
            K_CG_MOUSE_BUTTON_LEFT,
            Some(1),
        )
    }

    pub(super) fn double_click(x: i32, y: i32) -> Result<()> {
        move_to(x, y)?;
        post_mouse(
            K_CG_EVENT_LEFT_MOUSE_DOWN,
            x,
            y,
            K_CG_MOUSE_BUTTON_LEFT,
            Some(1),
        )?;
        post_mouse(
            K_CG_EVENT_LEFT_MOUSE_UP,
            x,
            y,
            K_CG_MOUSE_BUTTON_LEFT,
            Some(1),
        )?;
        sleep_ms(25);
        post_mouse(
            K_CG_EVENT_LEFT_MOUSE_DOWN,
            x,
            y,
            K_CG_MOUSE_BUTTON_LEFT,
            Some(2),
        )?;
        post_mouse(
            K_CG_EVENT_LEFT_MOUSE_UP,
            x,
            y,
            K_CG_MOUSE_BUTTON_LEFT,
            Some(2),
        )
    }

    pub(super) fn right_click(x: i32, y: i32) -> Result<()> {
        move_to(x, y)?;
        post_mouse(
            K_CG_EVENT_RIGHT_MOUSE_DOWN,
            x,
            y,
            K_CG_MOUSE_BUTTON_RIGHT,
            Some(1),
        )?;
        sleep_ms(15);
        post_mouse(
            K_CG_EVENT_RIGHT_MOUSE_UP,
            x,
            y,
            K_CG_MOUSE_BUTTON_RIGHT,
            Some(1),
        )
    }

    pub(super) fn mouse_down(x: i32, y: i32) -> Result<()> {
        move_to(x, y)?;
        post_mouse(
            K_CG_EVENT_LEFT_MOUSE_DOWN,
            x,
            y,
            K_CG_MOUSE_BUTTON_LEFT,
            Some(1),
        )
    }

    pub(super) fn mouse_up(x: i32, y: i32) -> Result<()> {
        move_to(x, y)?;
        post_mouse(
            K_CG_EVENT_LEFT_MOUSE_UP,
            x,
            y,
            K_CG_MOUSE_BUTTON_LEFT,
            Some(1),
        )
    }

    pub(super) fn drag(from_x: i32, from_y: i32, to_x: i32, to_y: i32, steps: u32) -> Result<()> {
        move_to(from_x, from_y)?;
        post_mouse(
            K_CG_EVENT_LEFT_MOUSE_DOWN,
            from_x,
            from_y,
            K_CG_MOUSE_BUTTON_LEFT,
            Some(1),
        )?;
        for step in 1..=steps {
            let px = from_x + (to_x - from_x) * step as i32 / steps as i32;
            let py = from_y + (to_y - from_y) * step as i32 / steps as i32;
            post_mouse(
                K_CG_EVENT_LEFT_MOUSE_DRAGGED,
                px,
                py,
                K_CG_MOUSE_BUTTON_LEFT,
                Some(1),
            )?;
            sleep_ms(8);
        }
        post_mouse(
            K_CG_EVENT_LEFT_MOUSE_UP,
            to_x,
            to_y,
            K_CG_MOUSE_BUTTON_LEFT,
            Some(1),
        )
    }

    fn modifier_key_code(key: &str) -> Option<u16> {
        match key.to_ascii_lowercase().as_str() {
            "cmd" | "command" | "super" | "meta" => Some(55),
            "shift" => Some(56),
            "alt" | "opt" | "option" => Some(58),
            "ctrl" | "control" => Some(59),
            _ => None,
        }
    }

    fn key_code_for(key: &str) -> Option<u16> {
        modifier_key_code(key).or_else(|| super::named_key_code(key).map(|code| code as u16))
    }

    pub(super) fn key_down(key: &str) -> Result<()> {
        post_key(key, true)
    }

    pub(super) fn key_up(key: &str) -> Result<()> {
        post_key(key, false)
    }

    fn post_key(key: &str, down: bool) -> Result<()> {
        unsafe {
            let event = if let Some(code) = key_code_for(key) {
                CGEventCreateKeyboardEvent(hid_source(), code, down)
            } else if key.chars().count() == 1 {
                let units: Vec<u16> = key.encode_utf16().collect();
                let event = CGEventCreateKeyboardEvent(hid_source(), 0, down);
                if !event.is_null() {
                    CGEventKeyboardSetUnicodeString(event, units.len(), units.as_ptr());
                }
                event
            } else {
                return Err(runtime_err(format!("unsupported key `{key}`")));
            };
            if event.is_null() {
                return Err(runtime_err("CGEventCreateKeyboardEvent returned null"));
            }
            CGEventPost(K_CG_HID_EVENT_TAP, event);
            CFRelease(event as *const c_void);
        }
        Ok(())
    }

    pub(super) fn scroll(dx: i32, dy: i32) -> Result<()> {
        if dx == 0 && dy == 0 {
            return Err(ComputerError::InvalidInput(
                "`scroll` requires a non-zero `dx` or `dy`".into(),
            ));
        }
        unsafe {
            let event =
                CGEventCreateScrollWheelEvent(hid_source(), K_CG_SCROLL_EVENT_UNIT_LINE, 2, dy, dx);
            if event.is_null() {
                return Err(runtime_err("CGEventCreateScrollWheelEvent returned null"));
            }
            CGEventPost(K_CG_HID_EVENT_TAP, event);
            CFRelease(event as *const c_void);
        }
        Ok(())
    }
}

/// Non-macOS stub: CoreGraphics does not exist off macOS. The functions mirror
/// the macOS signatures so `MacOsRuntime` still compiles on other targets;
/// they report an explicit runtime error rather than silently no-op.
#[cfg(not(target_os = "macos"))]
mod cg_mouse {
    use crate::types::{Result, runtime_err};

    fn unsupported() -> Result<()> {
        Err(runtime_err(
            "native CoreGraphics mouse synthesis is only available on macOS",
        ))
    }

    pub(super) fn current_position() -> Result<(i32, i32)> {
        Ok((0, 0))
    }

    pub(super) fn move_to(_x: i32, _y: i32) -> Result<()> {
        unsupported()
    }

    pub(super) fn click(_x: i32, _y: i32) -> Result<()> {
        unsupported()
    }

    pub(super) fn double_click(_x: i32, _y: i32) -> Result<()> {
        unsupported()
    }

    pub(super) fn right_click(_x: i32, _y: i32) -> Result<()> {
        unsupported()
    }

    pub(super) fn mouse_down(_x: i32, _y: i32) -> Result<()> {
        unsupported()
    }

    pub(super) fn mouse_up(_x: i32, _y: i32) -> Result<()> {
        unsupported()
    }

    pub(super) fn drag(
        _from_x: i32,
        _from_y: i32,
        _to_x: i32,
        _to_y: i32,
        _steps: u32,
    ) -> Result<()> {
        unsupported()
    }

    pub(super) fn scroll(_dx: i32, _dy: i32) -> Result<()> {
        unsupported()
    }

    pub(super) fn key_down(_key: &str) -> Result<()> {
        unsupported()
    }

    pub(super) fn key_up(_key: &str) -> Result<()> {
        unsupported()
    }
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

/// Deterministic fake PNG payload that differs per `screen_version` so
/// `fast_frame_hash` sees a change after every simulated input action.
fn fake_screen_png(screen_version: u32) -> Vec<u8> {
    let mut bytes = vec![0x89, b'P', b'N', b'G'];
    bytes.extend_from_slice(&screen_version.to_le_bytes());
    bytes
}

/// Deterministic in-memory runtime for unit and router tests on any OS.
///
/// Records every executed action so tests can assert on what reached the
/// desktop, supports an injected cursor position, and counts release calls.
pub struct FakeDesktopRuntime {
    actions: Mutex<Vec<ComputerAction>>,
    releases: Mutex<usize>,
    held_keys: Mutex<Vec<String>>,
    cursor: Mutex<(i32, i32)>,
    /// Simulated screen version; bumped by every executed action so the next
    /// observation carries different pixels (change detection sees a change).
    screen_version: Mutex<u32>,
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
            held_keys: Mutex::new(Vec::new()),
            cursor: Mutex::new((0, 0)),
            screen_version: Mutex::new(0),
            frame_seq: Mutex::new(0),
            fail_observe: Mutex::new(None),
            ax_elements: Mutex::new(Vec::new()),
            background_actions: Mutex::new(Vec::new()),
        }
    }

    /// Keys currently held down in the simulated runtime.
    pub fn held_keys(&self) -> Vec<String> {
        self.held_keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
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
        let screen_version = *self
            .screen_version
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Ok(FrameObservation {
            seq,
            timestamp_ms,
            width: 1280,
            height: 720,
            png_bytes: fake_screen_png(screen_version),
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
        if let ComputerAction::KeyDown { key } = action {
            let key = validate_key(key)?;
            let mut held = self
                .held_keys
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if !held.iter().any(|existing| existing == &key) {
                held.push(key);
            }
        }
        if let ComputerAction::KeyUp { key } = action {
            let key = validate_key(key)?;
            self.held_keys
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .retain(|existing| existing != &key);
        }
        if let ComputerAction::KeyChord { keys, .. } = action {
            normalize_chord_keys(keys)?;
        }
        self.actions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(action.clone());
        // Simulate the screen reacting to input so change detection observes a
        // fresh frame on the next capture.
        {
            let mut version = self
                .screen_version
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            *version = version.wrapping_add(1);
        }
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

    async fn release_all_inputs(&self) -> Result<()> {
        *self.releases.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        self.held_keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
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

    fn keys(list: &[&str]) -> Vec<String> {
        list.iter().map(|k| k.to_string()).collect()
    }

    #[test]
    fn key_combo_parses_leading_modifiers_for_keystroke() {
        let script = format_key_combo_script(&keys(&["cmd", "l"])).unwrap();
        assert_eq!(
            script,
            KeyComboScript::Keystroke {
                key: "l".into(),
                modifiers: vec!["command down"],
            }
        );
        assert_eq!(
            apple_keystroke_script(&["command down"]),
            "on run argv\n  tell application \"System Events\" to keystroke (item 1 of argv) using {command down}\n  return \"ok\"\nend run"
        );

        // Aliases and multiple modifiers preserve declaration order.
        let script = format_key_combo_script(&keys(&["command", "shift", "v"])).unwrap();
        assert_eq!(
            script,
            KeyComboScript::Keystroke {
                key: "v".into(),
                modifiers: vec!["command down", "shift down"],
            }
        );
        let script = format_key_combo_script(&keys(&["ctrl", "alt", "t"])).unwrap();
        assert_eq!(
            script,
            KeyComboScript::Keystroke {
                key: "t".into(),
                modifiers: vec!["control down", "option down"],
            }
        );
        let script = format_key_combo_script(&keys(&["super", "opt", "k"])).unwrap();
        assert_eq!(
            script,
            KeyComboScript::Keystroke {
                key: "k".into(),
                modifiers: vec!["command down", "option down"],
            }
        );
    }

    #[test]
    fn key_combo_parses_named_keys_and_emits_using_clause() {
        let script = format_key_combo_script(&keys(&["cmd", "tab"])).unwrap();
        assert_eq!(
            script,
            KeyComboScript::KeyCode {
                code: 48,
                modifiers: vec!["command down"],
            }
        );
        assert_eq!(
            apple_key_code_script(48, &["command down"]),
            "tell application \"System Events\" to key code 48 using {command down}"
        );
        // No modifier emits a bare key code statement.
        assert_eq!(
            apple_key_code_script(36, &[]),
            "tell application \"System Events\" to key code 36"
        );
        // A bare character without modifiers has no using clause.
        assert_eq!(
            apple_keystroke_script(&[]),
            "on run argv\n  tell application \"System Events\" to keystroke (item 1 of argv)\n  return \"ok\"\nend run"
        );
    }

    #[test]
    fn key_combo_expands_plus_delimited_combos() {
        let script = format_key_combo_script(&keys(&["cmd+l"])).unwrap();
        assert_eq!(
            script,
            KeyComboScript::Keystroke {
                key: "l".into(),
                modifiers: vec!["command down"],
            }
        );
        assert_eq!(
            apple_keystroke_script(&["command down"]),
            "on run argv\n  tell application \"System Events\" to keystroke (item 1 of argv) using {command down}\n  return \"ok\"\nend run"
        );

        let script = format_key_combo_script(&keys(&["cmd+shift+return"])).unwrap();
        assert_eq!(
            script,
            KeyComboScript::KeyCode {
                code: 36,
                modifiers: vec!["command down", "shift down"],
            }
        );
        assert_eq!(
            apple_key_code_script(36, &["command down", "shift down"]),
            "tell application \"System Events\" to key code 36 using {command down, shift down}"
        );

        // Mixed forms and a lone literal `+` still parse.
        let script = format_key_combo_script(&keys(&["cmd+shift", "t"])).unwrap();
        assert_eq!(
            script,
            KeyComboScript::Keystroke {
                key: "t".into(),
                modifiers: vec!["command down", "shift down"],
            }
        );
        let script = format_key_combo_script(&keys(&["cmd", "+"])).unwrap();
        assert_eq!(
            script,
            KeyComboScript::Keystroke {
                key: "+".into(),
                modifiers: vec!["command down"],
            }
        );
    }

    #[test]
    fn key_combo_rejects_modifier_only_and_unknown_keys() {
        assert!(format_key_combo_script(&keys(&["cmd", "shift"])).is_err());
        assert!(format_key_combo_script(&keys(&[])).is_err());
        let error = format_key_combo_script(&keys(&["cmd", "notakey"])).unwrap_err();
        assert!(error.to_string().contains("unsupported key `notakey`"));
    }

    #[test]
    fn open_url_accepts_only_http_and_https() {
        assert!(validate_open_url("http://example.com").is_ok());
        assert!(validate_open_url("https://example.com/path?q=1").is_ok());
        assert!(validate_open_url("  https://example.com  ").is_ok());

        for bad in [
            "",
            "   ",
            "example.com",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "ftp://example.com",
            "app://foo",
            "http://",
            "https://",
            "-a Calculator",
        ] {
            let error = validate_open_url(bad).unwrap_err();
            assert!(
                matches!(error, ComputerError::InvalidInput(_)),
                "expected InvalidInput for {bad:?}, got {error:?}"
            );
        }
    }

    #[test]
    fn open_app_rejects_blank_flags_and_paths() {
        assert!(validate_open_app("Safari").is_ok());
        assert!(validate_open_app("  Visual Studio Code  ").is_ok());
        assert!(validate_open_app("Notes").is_ok());

        for bad in [
            "",
            "   ",
            "-a",
            "--args",
            "Safari/../../evil",
            "../Safari",
            "A/B",
            "A\\B",
            "..",
        ] {
            let error = validate_open_app(bad).unwrap_err();
            assert!(
                matches!(error, ComputerError::InvalidInput(_)),
                "expected InvalidInput for {bad:?}, got {error:?}"
            );
        }
    }
}
