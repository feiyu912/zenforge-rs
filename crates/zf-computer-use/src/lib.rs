//! `zf-computer-use`: the Computer Use 2.0 kernel.
//!
//! Pluggable dual-backend desktop control inspired by the Dexter-1 VLA
//! architecture (see `docs/adr/0003-pluggable-computer-use-vla.md`):
//!
//! * [`types`] — shared vocabulary: session ids, modes, actions, observations,
//!   action chunks, capability reports and the unified error type.
//! * [`session`] — exclusive RAII [`session::SessionLease`] control, automatic
//!   held-button release on drop/cancel/kill and the 60-sample cursor history.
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

pub mod router;
pub mod runtime;
pub mod session;
pub mod types;
pub mod vla;

pub use router::{
    ComputerConfig, ComputerConfigUpdate, ComputerUseController, DEFAULT_MAX_VLA_CYCLES,
    DEFAULT_MAX_VLA_RTT_MS, DEFAULT_VLA_TIMEOUT_MS, TaskOutcome,
};
pub use runtime::{
    DesktopRuntime, FakeDesktopRuntime, MacOsRuntime, default_runtime, now_ms, validate_open_app,
    validate_open_url,
};
pub use session::{CURSOR_HISTORY_CAPACITY, CursorHistory, SessionCoordinator, SessionLease};
pub use types::{
    ActionChunk, ActionReceipt, AxElement, BackendCapabilities, BackgroundAction, CapabilityReport,
    ComputerAction, ComputerError, ComputerMode, CursorSample, FrameObservation, PermissionStatus,
    Result, SessionId, VlaActionStep, VlaHealthReport, VlaStatus, is_sensitive_action,
};
pub use vla::{
    DEFAULT_TIMEOUT_MS, HttpVlaProvider, KillSwitch, MAX_STEPS_PER_CHUNK, STEP_INTERVAL_MS,
    VlaController, VlaHealth, VlaInferenceProvider, VlaPredictRequest, VlaRunOutcome,
};
