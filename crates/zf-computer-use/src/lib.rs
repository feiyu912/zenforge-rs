//! `zf-computer-use`: the Computer Use 2.0 kernel.
//!
//! Pluggable dual-backend desktop control inspired by the Dexter-1 VLA
//! architecture (see `docs/adr/0003-pluggable-computer-use-vla.md`):
//!
//! * [`types`] — shared vocabulary: session ids, modes, actions, observations,
//!   action chunks, capability reports and the unified error type.
//! * [`session`] — exclusive RAII [`session::SessionLease`] control, automatic
//!   held-button release on drop/cancel/kill, the 60-sample cursor history and
//!   the [`session::ComputerUseSession`] observe → decide → act loop with
//!   steering, kill-switch abort and per-run metrics.
//! * [`runtime`] — the [`runtime::DesktopRuntime`] trait with a native macOS
//!   implementation and a deterministic [`runtime::FakeDesktopRuntime`].
//! * [`vla`] — the [`vla::VlaInferenceProvider`] trait, the HTTP client for
//!   local/remote Dexter-1 servers ([`vla::HttpVlaProvider`]) and the closed
//!   loop [`vla::VlaController`].
//! * [`router`] — [`router::ComputerUseController`]: mode routing, remote
//!   frame-consent gating, auto-fallback and [`router::CapabilityReport`].
//!
//! The kernel is transport-agnostic; `zf-server` wires its HTTP routes and
//! model tools onto a [`router::ComputerUseController`].

pub mod capture;
pub mod http_vlm;
pub mod perception;
pub mod policy;
pub mod router;
pub mod runtime;
pub mod session;
pub mod types;
pub mod vla;
pub mod win32_input;
pub mod windows;

pub use capture::{CapturedFrame, ScreenCaptureStream, fast_frame_hash};
pub use perception::{
    HttpVlmPerceptionBackend, PassthroughPerceptionBackend, PerceivedElement, PerceptionBackend,
    PerceptionSnapshot, SharedPerceptionBackend,
};
pub use policy::{
    DEFAULT_DECISION_TTL_MS, DEFAULT_VLA_DELEGATE_CYCLES, HttpVlmPolicyBackend, PolicyBackend,
    PolicyDecision, SharedPolicyBackend, parse_policy_content, parse_policy_decision,
};

pub use router::{
    ComputerConfig, ComputerConfigUpdate, ComputerUseController, DEFAULT_MAX_VLA_CYCLES,
    DEFAULT_MAX_VLA_RTT_MS, DEFAULT_VLA_TIMEOUT_MS, TaskOutcome,
};
pub use runtime::{
    DesktopRuntime, FakeDesktopRuntime, MacOsRuntime, default_runtime, now_ms, validate_open_app,
    validate_open_url,
};
pub use session::{
    CURSOR_HISTORY_CAPACITY, ComputerUseSession, CursorHistory, DEFAULT_FRAME_INTERVAL_MS,
    DEFAULT_MAX_SESSION_DURATION_MS, DEFAULT_MAX_SESSION_STEPS, DEFAULT_MAX_STALE_MS,
    SessionConfig, SessionCoordinator, SessionHandle, SessionLease, SessionMetrics,
    SessionSnapshot, SessionState,
};
pub use types::{
    ActionBatch, ActionChunk, ActionFeedback, ActionReceipt, AxElement, BackendCapabilities,
    BackgroundAction, CapabilityReport, ComputerAction, ComputerError, ComputerMode, CursorSample,
    FrameObservation, PermissionStatus, Result, SessionId, TimedAction, VlaActionStep,
    VlaHealthReport, VlaStatus, is_sensitive_action,
};
pub use vla::{
    DEFAULT_TIMEOUT_MS, HttpVlaProvider, KillSwitch, MAX_STEPS_PER_CHUNK, STEP_INTERVAL_MS,
    VlaController, VlaHealth, VlaInferenceProvider, VlaPredictRequest, VlaRunOutcome,
};
