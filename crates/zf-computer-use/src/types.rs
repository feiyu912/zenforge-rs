//! Shared vocabulary for the Computer Use 2.0 kernel: session ids, run modes,
//! discrete actions, observations, action chunks, capability reports and the
//! unified error type.
//!
//! Everything here is plain data: `serde`-friendly for the HTTP config/status
//! surface and cheap to clone so the router and controller can hand snapshots
//! around without locking.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Opaque identifier for one computer-use control session.
///
/// The router allocates one per task; every observation, action receipt and
/// action chunk carries it so a stale chunk from a finished or superseded
/// session can never drive the pointer.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SessionId(pub String);

impl SessionId {
    /// Allocates a fresh, globally unique session id.
    pub fn new() -> Self {
        Self(uuid::Uuid::now_v7().simple().to_string())
    }

    /// Borrows the underlying id string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for SessionId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for SessionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Which execution backend the router should use.
///
/// Defaults to [`ComputerMode::Auto`]: use a VLA when one is configured,
/// consented (for remote), healthy and fast enough; otherwise fall back to the
/// discrete [`ComputerMode::Traditional`] path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputerMode {
    /// Screenshot + discrete LLM-chosen actions through the desktop runtime.
    Traditional,
    /// Closed-loop VLA inference over a loopback inference server.
    LocalVla,
    /// Closed-loop VLA inference over an authorized remote/LAN server.
    #[serde(rename = "remote_vla")]
    RemoteVla,
    /// Pick per capability/consent/health, falling back to `Traditional`.
    #[default]
    Auto,
}

impl ComputerMode {
    /// Wire name used by the config API.
    pub fn as_str(&self) -> &'static str {
        match self {
            ComputerMode::Traditional => "traditional",
            ComputerMode::LocalVla => "local_vla",
            ComputerMode::RemoteVla => "remote_vla",
            ComputerMode::Auto => "auto",
        }
    }

    /// Parses a wire/config string case-insensitively.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "traditional" => Some(ComputerMode::Traditional),
            "local_vla" | "local" => Some(ComputerMode::LocalVla),
            "remote_vla" | "remote" => Some(ComputerMode::RemoteVla),
            "auto" | "hybrid" => Some(ComputerMode::Auto),
            _ => None,
        }
    }
}

/// One discrete desktop input action for the traditional path.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ComputerAction {
    /// Move the pointer to `(x, y)` in screen pixels.
    Move { x: i32, y: i32 },
    /// Left click at `(x, y)`.
    Click { x: i32, y: i32 },
    /// Left double-click at `(x, y)`.
    DoubleClick { x: i32, y: i32 },
    /// Right click at `(x, y)`.
    RightClick { x: i32, y: i32 },
    /// Press and hold a mouse button (usually the left) at `(x, y)`.
    MouseDown { x: i32, y: i32 },
    /// Release the held mouse button (at `(x, y)` when given).
    MouseUp { x: i32, y: i32 },
    /// Drag from `from` to `to` with an optional number of interpolated steps.
    Drag {
        from: (i32, i32),
        to: (i32, i32),
        steps: u32,
    },
    /// Scroll by `(dx, dy)` wheel deltas at the current pointer position.
    Scroll { dx: i32, dy: i32 },
    /// Type a literal string of text through the keyboard.
    TypeText { text: String },
    /// Press a key combination / accelerator, e.g. `["cmd", "c"]`.
    KeyCombo { keys: Vec<String> },
    /// Hold a single key down until a matching [`ComputerAction::KeyUp`].
    KeyDown { key: String },
    /// Release a single key previously pressed with [`ComputerAction::KeyDown`].
    KeyUp { key: String },
    /// Press and hold a key chord for `hold_ms`, then release it.
    KeyChord { keys: Vec<String>, hold_ms: u64 },
    /// Open an `http://` or `https://` URL in the default browser.
    OpenUrl { url: String },
    /// Launch an application or bring it to the front.
    OpenApp { app: String },
    /// Sleep for `ms` milliseconds (useful as an explicit pacing beat).
    Wait { ms: u64 },
}

/// One action inside an [`ActionBatch`] with an optional pre-action delay.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimedAction {
    pub action: ComputerAction,
    /// Delay applied before executing `action`, in milliseconds.
    #[serde(default)]
    pub delay_ms: u64,
}

/// A deadline-bearing batch of timed multi-input actions.
///
/// The session controller rejects a batch whose `deadline_ms` has already
/// passed (`stale_dropped`) so stale policy output never drives input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionBatch {
    pub steps: Vec<TimedAction>,
    /// Wall-clock deadline (milliseconds since the Unix epoch) after which the
    /// batch is stale and must be dropped.
    #[serde(default)]
    pub deadline_ms: u64,
}

/// Outcome of executing one [`ActionBatch`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ActionFeedback {
    /// Number of steps executed before completion/abort.
    pub executed: usize,
    /// Wall-clock duration of batch execution, in milliseconds.
    pub elapsed_ms: u64,
    /// Whether the batch was dropped as stale without executing anything.
    pub stale_dropped: bool,
    /// Error detail when execution stopped early.
    pub error: Option<String>,
}

/// One interactive element of a macOS app's Accessibility (AX) UI tree.
///
/// Enumerated through `osascript -l JavaScript` against System Events'
/// Accessibility hierarchy, so it works with Accessibility permission alone
/// (no Screen Recording) and its `path` can be addressed for background
/// execution without moving the user's pointer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AxElement {
    /// AX role, e.g. `AXButton`, `AXTextField`, `AXLink`, `AXMenuItem`.
    pub role: String,
    /// Accessible title (AXTitle / AXDescription).
    #[serde(default)]
    pub title: String,
    /// Current value (text fields, sliders, …), empty when none.
    #[serde(default)]
    pub value: String,
    /// Target application name.
    #[serde(default)]
    pub app: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    /// Addressable path from the application element, e.g. `window[0]/button[2]`.
    #[serde(default)]
    pub path: String,
}

/// A macOS Accessibility action executed directly against a target app's UI
/// element — in the background, without moving or repurposing the user's real
/// mouse cursor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BackgroundAction {
    /// Dump the interactive AX elements of `app` (frontmost app when empty).
    AxInspect { app: String },
    /// Activate the element `title` (optionally narrowed to `role`) in `app`
    /// via AXPress.
    AxPress {
        app: String,
        title: String,
        #[serde(default)]
        role: Option<String>,
    },
    /// Set the value of the element `title` in `app` via AXValue.
    AxSetValue {
        app: String,
        title: String,
        value: String,
    },
}

impl BackgroundAction {
    /// Dirty-fragment for the action's human-readable signature, or `None`
    /// when it cannot trip the sensitive-action detector.
    fn signature(&self) -> String {
        match self {
            BackgroundAction::AxInspect { app } => format!("ax_inspect {app}"),
            BackgroundAction::AxPress { app, title, role } => format!(
                "ax_press {app} {title} {}",
                role.as_deref().unwrap_or_default()
            ),
            BackgroundAction::AxSetValue { app, title, value } => {
                format!("ax_set_value {app} {title} {value}")
            }
        }
    }
}

/// Outcome of one executed [`ComputerAction`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionReceipt {
    /// Session that issued the action.
    pub session_id: SessionId,
    /// Whether the action executed without error.
    pub ok: bool,
    /// Short human-readable description / error detail.
    pub detail: String,
    /// Delay that was requested/applied before the action, in milliseconds.
    pub delay_ms: u64,
    /// Wall-clock duration of the action itself, in milliseconds.
    pub elapsed_ms: u64,
}

impl ActionReceipt {
    /// Builds a successful receipt.
    pub fn ok(session_id: SessionId, detail: impl Into<String>) -> Self {
        Self {
            session_id,
            ok: true,
            detail: detail.into(),
            delay_ms: 0,
            elapsed_ms: 0,
        }
    }

    /// Builds a failure receipt carrying the error detail.
    pub fn err(session_id: SessionId, detail: impl Into<String>) -> Self {
        Self {
            session_id,
            ok: false,
            detail: detail.into(),
            delay_ms: 0,
            elapsed_ms: 0,
        }
    }
}

/// One sample of the cursor state history fed to a VLA policy.
///
/// A Dexter-1-style model consumes the most recent ~2 seconds (60 states at
/// 30 Hz) to infer velocity, drag state and gesture context.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CursorSample {
    pub x: i32,
    pub y: i32,
    pub button_down: bool,
    pub timestamp_ms: u64,
}

/// One captured frame plus the temporal context bundled with it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrameObservation {
    /// Monotonic frame sequence number within the capture stream.
    pub seq: u64,
    /// Millisecond timestamp when the frame was captured.
    pub timestamp_ms: u64,
    pub width: u32,
    pub height: u32,
    /// PNG-encoded full-frame bytes.
    pub png_bytes: Vec<u8>,
    /// Cursor state at capture time.
    pub cursor: CursorSample,
    /// Optional PNG-encoded fovea crop around the pointer.
    pub fovea_png_bytes: Option<Vec<u8>>,
}

/// Predicted task status for a VLA action chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VlaStatus {
    /// The sub-task is still in progress; keep the control loop running.
    Running,
    /// The model believes the sub-task is done.
    Done,
    /// The model cannot accomplish the sub-task on the current screen.
    Impossible,
}

/// One predicted pointer/gesture step inside an [`ActionChunk`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VlaActionStep {
    pub x: i32,
    pub y: i32,
    /// Gesture name, e.g. `move`, `click`, `hold`, `release`, `scroll`.
    pub gesture: String,
    /// How long to hold the gesture before the next step, in milliseconds.
    pub hold_ms: u64,
}

/// A deadline-bearing chunk of predicted actions for one frame of one session.
///
/// The controller rejects a chunk whose `deadline_ms` is already in the past
/// (measured against the same clock the router uses) or whose `frame_seq`
/// predates the current observation, so stale predictions never drive input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionChunk {
    pub session_id: SessionId,
    /// Frame sequence the prediction was conditioned on.
    pub frame_seq: u64,
    /// Wall-clock deadline (milliseconds since the Unix epoch) after which the
    /// chunk is stale and must not be executed.
    pub deadline_ms: u64,
    pub status: VlaStatus,
    pub steps: Vec<VlaActionStep>,
}

impl ActionChunk {
    /// Whether this chunk is stale relative to `now_ms` and `current_seq`.
    pub fn is_stale(&self, now_ms: u64, current_seq: u64) -> bool {
        now_ms > self.deadline_ms || self.frame_seq < current_seq
    }

    /// Whether this chunk still belongs to `session_id`.
    pub fn matches_session(&self, session_id: &SessionId) -> bool {
        &self.session_id == session_id
    }
}

/// What a backend or inference provider advertises it can do.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BackendCapabilities {
    /// Human-readable backend/provider name.
    pub name: String,
    /// Whether the VLA model can predict pointer coordinates (not text).
    pub supports_pointer: bool,
    /// Whether the conventional keyboard/text path is available.
    pub supports_keyboard: bool,
    /// Whether the VLA model can predict scroll gestures.
    pub supports_scroll: bool,
    /// Whether the VLA model consumes cursor state history.
    pub uses_cursor_history: bool,
    /// Whether the VLA model consumes a fovea crop around the pointer.
    pub uses_fovea: bool,
}

/// Platform permission state reported by the desktop runtime.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PermissionStatus {
    /// Screen-capture (Screen Recording) permission.
    pub screen_recording: bool,
    /// Accessibility / input-synthesis permission.
    pub accessibility: bool,
    /// Whether the two booleans above were actually probed (vs. assumed).
    pub probed: bool,
}

/// Full capability snapshot served by `GET /computer/capabilities`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CapabilityReport {
    /// OS platform string (`macos`, `linux`, `windows`, …).
    pub platform: String,
    /// Permission status for capture and input synthesis.
    pub permissions: PermissionStatus,
    /// Configured router mode.
    pub mode: ComputerMode,
    /// The backend that would run the next task (resolved auto selection).
    pub effective_mode: ComputerMode,
    /// Session id currently holding the control lease, if any.
    pub lease_holder: Option<SessionId>,
    /// Whether the operator kill switch is engaged.
    pub killed: bool,
    /// Whether desktop computer-use is enabled at the server level.
    pub enabled: bool,
    /// Whether remote VLA frame upload has been explicitly consented to.
    pub remote_screenshot_consent: bool,
    /// Configured VLA endpoint, when one is set.
    pub vla_endpoint: Option<String>,
    /// Latest VLA endpoint health, when probed.
    pub vla_health: Option<VlaHealthReport>,
    /// Configured latency budget for VLA inference, in milliseconds.
    pub max_vla_rtt_ms: u64,
    /// Whether actions are previewed instead of executed.
    pub dry_run: bool,
}

impl CapabilityReport {
    /// Builds a minimal report for tests and fallbacks.
    pub fn new(platform: impl Into<String>, mode: ComputerMode) -> Self {
        Self {
            platform: platform.into(),
            permissions: PermissionStatus::default(),
            mode,
            effective_mode: mode,
            lease_holder: None,
            killed: false,
            enabled: true,
            remote_screenshot_consent: false,
            vla_endpoint: None,
            vla_health: None,
            max_vla_rtt_ms: 1500,
            dry_run: false,
        }
    }
}

/// Health result of one VLA inference endpoint probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VlaHealthReport {
    /// Whether the probe succeeded within the latency budget.
    pub ok: bool,
    /// Measured round-trip latency in milliseconds.
    pub rtt_ms: u64,
    /// Reported model version string (empty when unknown).
    pub model_version: String,
}

impl From<crate::vla::VlaHealth> for VlaHealthReport {
    fn from(health: crate::vla::VlaHealth) -> Self {
        Self {
            ok: health.ok,
            rtt_ms: health.rtt_ms,
            model_version: health.model_version,
        }
    }
}

/// Unified error type for the Computer Use kernel.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ComputerError {
    #[error("desktop control is busy: held by {holder}")]
    Busy { holder: String },
    #[error("desktop computer-use is stopped by the kill switch")]
    Killed,
    #[error("session cancelled")]
    Cancelled,
    #[error("desktop runtime error: {0}")]
    Runtime(String),
    #[error("VLA inference error: {0}")]
    Vla(String),
    #[error("perception backend error: {0}")]
    Perception(String),
    #[error("policy backend error: {0}")]
    Policy(String),
    #[error("stale action chunk: {0}")]
    StaleChunk(String),
    #[error("remote VLA requires explicit screenshot consent")]
    ConsentRequired,
    #[error("sensitive action `{marker}` requires explicit confirmation (confirmed: true)")]
    ConfirmationRequired { marker: String },
    #[error("invalid input: {0}")]
    InvalidInput(String),
}

impl ComputerError {
    /// Coarse machine-readable code used in JSON error bodies.
    pub fn code(&self) -> &'static str {
        match self {
            ComputerError::Busy { .. } => "busy",
            ComputerError::Killed => "kill_switch",
            ComputerError::Cancelled => "cancelled",
            ComputerError::Runtime(_) => "runtime_error",
            ComputerError::Vla(_) => "vla_error",
            ComputerError::Perception(_) => "perception_error",
            ComputerError::Policy(_) => "policy_error",
            ComputerError::StaleChunk(_) => "stale_chunk",
            ComputerError::ConsentRequired => "consent_required",
            ComputerError::ConfirmationRequired { .. } => "confirmation_required",
            ComputerError::InvalidInput(_) => "invalid_input",
        }
    }
}

/// Crate-local result alias.
pub type Result<T> = std::result::Result<T, ComputerError>;

/// Convenience constructor for a runtime error.
pub fn runtime_err(message: impl Into<String>) -> ComputerError {
    ComputerError::Runtime(message.into())
}

/// Lowercase markers that flag a destructive or high-risk action. Matched as
/// substrings, so `Delete Message`, `CHECKOUT now`, `rm -rf build` all trip.
const SENSITIVE_MARKERS: &[&str] = &[
    "delete",
    "remove",
    "erase",
    "pay",
    "purchase",
    "checkout",
    "send money",
    "cmd+backspace",
    "command+backspace",
    "rm -rf",
];

/// Whether `haystack` contains a sensitive marker; returns the marker so
/// callers can surface exactly what tripped the guard.
fn first_sensitive_marker(haystack: &str) -> Option<&'static str> {
    let lower = haystack.to_ascii_lowercase();
    SENSITIVE_MARKERS
        .iter()
        .find(|marker| lower.contains(**marker))
        .copied()
}

/// Dirty-fragment of a [`ComputerAction`] for the sensitive-action detector:
/// key names joined by `+` (`[cmd, backspace]` → `cmd+backspace`) and typed
/// text verbatim; pointer coordinates/waits carry no semantic target.
fn computer_action_signature(action: &ComputerAction) -> String {
    match action {
        ComputerAction::TypeText { text } => text.clone(),
        ComputerAction::KeyCombo { keys } | ComputerAction::KeyChord { keys, .. } => keys.join("+"),
        ComputerAction::KeyDown { key } | ComputerAction::KeyUp { key } => key.clone(),
        ComputerAction::OpenUrl { url } => url.clone(),
        ComputerAction::OpenApp { app } => app.clone(),
        ComputerAction::Move { .. }
        | ComputerAction::Click { .. }
        | ComputerAction::DoubleClick { .. }
        | ComputerAction::RightClick { .. }
        | ComputerAction::MouseDown { .. }
        | ComputerAction::MouseUp { .. }
        | ComputerAction::Drag { .. }
        | ComputerAction::Scroll { .. }
        | ComputerAction::Wait { .. } => String::new(),
    }
}

/// Detects destructive or high-risk desktop actions: a free-form `intent`
/// (e.g. a VLA task instruction or AX element title), a discrete action
/// (typed text or key combo) and/or a background AX action. Returns the
/// marker that tripped, so the caller can require explicit operator
/// confirmation.
pub fn is_sensitive_action(
    intent: &str,
    action: Option<&ComputerAction>,
    background: Option<&BackgroundAction>,
) -> Option<String> {
    if let Some(marker) = first_sensitive_marker(intent) {
        return Some(marker.to_string());
    }
    if let Some(action) = action
        && let Some(marker) = first_sensitive_marker(&computer_action_signature(action))
    {
        return Some(marker.to_string());
    }
    if let Some(background) = background
        && let Some(marker) = first_sensitive_marker(&background.signature())
    {
        return Some(marker.to_string());
    }
    None
}
