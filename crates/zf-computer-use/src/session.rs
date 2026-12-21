//! Exclusive control lease, held-button safety and the cursor history ring.
//!
//! Only one controller (traditional LLM, VLA loop or browser fallback) may
//! drive the desktop at a time. [`SessionCoordinator`] hands out a RAII
//! [`SessionLease`] that rejects concurrent contention with
//! [`ComputerError::Busy`]:
//!
//! * Dropping the lease — or calling [`SessionLease::cancel`] / [`SessionLease::kill`],
//!   or returning early on error — runs the registered release callback, so a
//!   button pressed at the start of a drag is never left hanging.
//! * [`CursorHistory`] is a fixed-capacity 60-sample ring (2 seconds at 30 Hz),
//!   matching the Dexter-1 temporal pointer input.

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, watch};

use crate::capture::ScreenCaptureStream;
use crate::perception::PerceptionBackend;
use crate::policy::{PolicyBackend, PolicyDecision};
use crate::runtime::{DesktopRuntime, now_ms};
use crate::types::{
    ActionBatch, ComputerAction, ComputerError, CursorSample, Result, SessionId, VlaStatus,
};
use crate::vla::{KillSwitch, VlaController, VlaInferenceProvider};

/// Capacity of the cursor history ring: 60 samples ≈ 2 seconds at 30 Hz.
pub const CURSOR_HISTORY_CAPACITY: usize = 60;

/// Shared control-plane state for one desktop session.
struct Shared {
    /// Session id currently holding the control lease, if any.
    holder: Mutex<Option<SessionId>>,
    /// Whether the current holder has a mouse button pressed down.
    button_down: AtomicBool,
    /// Whether the current holder has been cancelled.
    cancelled: AtomicBool,
}

/// Coordinates exclusive desktop control between backends.
///
/// Cloning shares the same state; hand out leases with [`SessionCoordinator::acquire`].
#[derive(Clone)]
pub struct SessionCoordinator {
    shared: Arc<Shared>,
}

impl SessionCoordinator {
    /// Creates a coordinator with no active holder.
    pub fn new() -> Self {
        Self {
            shared: Arc::new(Shared {
                holder: Mutex::new(None),
                button_down: AtomicBool::new(false),
                cancelled: AtomicBool::new(false),
            }),
        }
    }

    /// Attempts to acquire the exclusive control lease for `session_id`.
    ///
    /// Returns [`ComputerError::Busy`] carrying the current holder when another
    /// session is already in control. The returned [`SessionLease`] releases
    /// the hold on drop.
    pub fn acquire(&self, session_id: SessionId) -> Result<SessionLease> {
        let mut holder = self
            .shared
            .holder
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(existing) = holder.as_ref() {
            return Err(ComputerError::Busy {
                holder: existing.to_string(),
            });
        }
        *holder = Some(session_id.clone());
        self.shared.button_down.store(false, Ordering::SeqCst);
        self.shared.cancelled.store(false, Ordering::SeqCst);
        Ok(SessionLease {
            shared: Arc::clone(&self.shared),
            session_id,
            button_down: false,
            release: None,
            finished: false,
        })
    }

    /// The session currently holding the control lease, if any.
    pub fn current_holder(&self) -> Option<SessionId> {
        self.shared
            .holder
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Whether the current holder has a mouse button pressed down.
    pub fn button_down(&self) -> bool {
        self.shared.button_down.load(Ordering::SeqCst)
    }

    /// Marks the current holder as cancelled (used by the kill switch).
    pub fn cancel_current(&self) {
        self.shared.cancelled.store(true, Ordering::SeqCst);
    }
}

impl Default for SessionCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

/// RAII guard for one exclusive session; releases on drop.
///
/// The guard tracks whether a mouse button is held and carries an optional
/// release callback that is invoked exactly once on drop, cancel, kill or
/// error path, so a drag can never leave a button stuck down.
pub struct SessionLease {
    shared: Arc<Shared>,
    session_id: SessionId,
    button_down: bool,
    release: Option<Box<dyn Fn() + Send + Sync>>,
    finished: bool,
}

impl std::fmt::Debug for SessionLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionLease")
            .field("session_id", &self.session_id)
            .field("button_down", &self.button_down)
            .field("has_release_callback", &self.release.is_some())
            .field("finished", &self.finished)
            .finish()
    }
}

impl SessionLease {
    /// The session id this lease belongs to.
    pub fn session_id(&self) -> &SessionId {
        &self.session_id
    }

    /// Returns the release callback the lease will invoke on cleanup.
    pub fn release_callback(&self) -> Option<&(dyn Fn() + Send + Sync)> {
        self.release.as_deref()
    }

    /// Installs (or replaces) the callback invoked when the lease ends with a
    /// button still held (or is cancelled/killed).
    pub fn set_release_callback(&mut self, callback: impl Fn() + Send + Sync + 'static) {
        self.release = Some(Box::new(callback));
    }

    /// Records whether the current holder has a mouse button pressed down.
    pub fn set_button_down(&mut self, down: bool) {
        self.button_down = down;
        self.shared.button_down.store(down, Ordering::SeqCst);
    }

    /// Whether a mouse button is currently considered held by this lease.
    pub fn button_down(&self) -> bool {
        self.button_down
    }

    /// Whether this lease has been cancelled (via `cancel`, `kill` or the
    /// coordinator's [`SessionCoordinator::cancel_current`]).
    pub fn is_cancelled(&self) -> bool {
        self.shared.cancelled.load(Ordering::SeqCst)
    }

    /// Cancels the session: marks it cancelled and releases any held button
    /// immediately. Further polled work should stop.
    pub fn cancel(&mut self) {
        self.shared.cancelled.store(true, Ordering::SeqCst);
        self.release_held_button();
    }

    /// Alias for [`SessionLease::cancel`] used by the kill-switch path.
    pub fn kill(&mut self) {
        self.cancel();
    }

    /// Releases a held button and invokes the release callback once.
    fn release_held_button(&mut self) {
        let was_down = self.button_down || self.shared.button_down.load(Ordering::SeqCst);
        self.button_down = false;
        self.shared.button_down.store(false, Ordering::SeqCst);
        if was_down && let Some(callback) = self.release.take() {
            callback();
        }
    }

    /// Explicitly ends the lease, releasing the control hold.
    pub fn release(mut self) {
        self.finished = true;
        self.release_held_button();
        self.shared
            .holder
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        // `self` drops here; `finished` prevents a second cleanup pass.
        drop(self);
    }
}

impl Drop for SessionLease {
    fn drop(&mut self) {
        // On implicit drop (e.g. an error `?` path), always release a held
        // button before giving up the control hold.
        self.release_held_button();
        if !self.finished {
            let mut holder = self
                .shared
                .holder
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if holder.as_ref() == Some(&self.session_id) {
                *holder = None;
            }
        }
    }
}

/// Fixed-capacity ring of the most recent cursor states.
///
/// Pushing past [`CURSOR_HISTORY_CAPACITY`] evicts the oldest sample; the
/// newest sample is always last in iteration order. At 30 Hz this is the
/// 2-second temporal window a Dexter-1-style policy expects.
#[derive(Debug, Clone, Default)]
pub struct CursorHistory {
    samples: VecDeque<CursorSample>,
    capacity: usize,
}

impl CursorHistory {
    /// Creates a ring with the default 60-sample capacity.
    pub fn new() -> Self {
        Self::with_capacity(CURSOR_HISTORY_CAPACITY)
    }

    /// Creates a ring with a custom capacity (clamped to at least 1).
    pub fn with_capacity(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            samples: VecDeque::with_capacity(capacity),
            capacity,
        }
    }

    /// Appends a sample, evicting the oldest when at capacity.
    pub fn push(&mut self, sample: CursorSample) {
        if self.samples.len() == self.capacity {
            self.samples.pop_front();
        }
        self.samples.push_back(sample);
    }

    /// Number of retained samples (≤ capacity).
    pub fn len(&self) -> usize {
        self.samples.len()
    }

    /// Whether the ring holds no samples.
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// The ring's fixed capacity.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Most recent sample, if any.
    pub fn latest(&self) -> Option<CursorSample> {
        self.samples.back().copied()
    }

    /// All retained samples oldest-first.
    pub fn samples(&self) -> &VecDeque<CursorSample> {
        &self.samples
    }
}

// ---------------------------------------------------------------------------
// ComputerUseSession: perception → policy → action loop
// ---------------------------------------------------------------------------

/// Default number of policy/perception cycles before the session gives up.
pub const DEFAULT_MAX_SESSION_STEPS: usize = 10_000;
/// Default wall-clock budget for one session, in milliseconds (`0` = no timeout).
pub const DEFAULT_MAX_SESSION_DURATION_MS: u64 = 0;
/// Default pause between capture cycles, in milliseconds.
pub const DEFAULT_FRAME_INTERVAL_MS: u64 = 120;
/// Default budget for consecutive stale (unchanged) frames that are skipped
/// before the session stops waiting for the screen to change.
pub const DEFAULT_MAX_STALE_MS: u64 = 4_000;

/// Lifecycle state of a [`ComputerUseSession`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    /// Not started yet; no control lease is held.
    #[default]
    Idle,
    /// Actively holding the lease and running the observe → decide → act loop.
    Running,
    /// The policy reported `Done` before any step budget expired.
    Completed,
    /// Stopped by `stop()`, the kill switch, the caller's lease cancellation
    /// or a step/step budget without a `Done` decision.
    Stopped,
    /// Aborted by a backend/runtime error or an `Impossible` decision.
    Failed,
}

impl SessionState {
    /// Whether the session has reached a terminal state.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            SessionState::Completed | SessionState::Stopped | SessionState::Failed
        )
    }
}

/// Rolling metrics for one [`ComputerUseSession`] run.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SessionMetrics {
    /// Frames returned by the capture stream (all sequences).
    pub frames_captured: u64,
    /// Frames whose pixels differed from the previous frame.
    pub frames_changed: u64,
    /// Unchanged frames that were gated out before perception.
    pub stale_frames_dropped: u64,
    /// Number of `PerceptionBackend::observe` calls made.
    pub perception_calls: u64,
    /// Number of `PolicyBackend::decide` calls made.
    pub policy_calls: u64,
    /// Individual input actions executed (including skipped-after-abort).
    pub actions_executed: u64,
    /// Times the policy delegated to the Dexter-1 VLA fast loop.
    pub vla_delegations: u64,
    /// Mean perception latency, in milliseconds.
    pub avg_perception_ms: f64,
    /// Mean policy latency, in milliseconds.
    pub avg_policy_ms: f64,
    /// Wall-clock run time so far, in milliseconds.
    pub elapsed_ms: u64,
}

/// Configuration for one [`ComputerUseSession`] run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionConfig {
    /// Natural-language goal the policy is asked to accomplish.
    pub goal: String,
    /// Maximum observe → decide → act cycles before the session gives up.
    pub max_steps: usize,
    /// Maximum wall-clock run time, in milliseconds.
    pub max_duration_ms: u64,
    /// Pause between capture cycles, in milliseconds.
    pub frame_interval_ms: u64,
    /// Budget for consecutive unchanged frames, in milliseconds.
    pub max_stale_ms: u64,
    /// Whether to pause (stop) the session when the user takes over the mouse.
    pub pause_on_user_mouse: bool,
    /// Budget for consecutive transient policy errors that are retried before
    /// the session gives up. `0` aborts on the first error.
    pub max_consecutive_policy_errors: u8,
}

impl SessionConfig {
    /// Builds a session config with the default budgets for `goal`.
    pub fn new(goal: impl Into<String>) -> Self {
        Self {
            goal: goal.into(),
            max_steps: DEFAULT_MAX_SESSION_STEPS,
            max_duration_ms: DEFAULT_MAX_SESSION_DURATION_MS,
            frame_interval_ms: DEFAULT_FRAME_INTERVAL_MS,
            max_stale_ms: DEFAULT_MAX_STALE_MS,
            pause_on_user_mouse: false,
            max_consecutive_policy_errors: 0,
        }
    }

    /// Overrides the cycle budget.
    pub fn with_max_steps(mut self, max_steps: usize) -> Self {
        self.max_steps = max_steps;
        self
    }

    /// Overrides the wall-clock budget.
    pub fn with_max_duration_ms(mut self, max_duration_ms: u64) -> Self {
        self.max_duration_ms = max_duration_ms;
        self
    }

    /// Overrides the inter-cycle pause.
    pub fn with_frame_interval_ms(mut self, frame_interval_ms: u64) -> Self {
        self.frame_interval_ms = frame_interval_ms;
        self
    }

    /// Overrides the stale-frame budget.
    pub fn with_max_stale_ms(mut self, max_stale_ms: u64) -> Self {
        self.max_stale_ms = max_stale_ms;
        self
    }

    /// Enables or disables pausing when the user takes over the mouse.
    pub fn with_pause_on_user_mouse(mut self, enabled: bool) -> Self {
        self.pause_on_user_mouse = enabled;
        self
    }

    /// Overrides the budget for consecutive transient policy errors that are
    /// retried before the session aborts.
    pub fn with_max_consecutive_policy_errors(mut self, retries: u8) -> Self {
        self.max_consecutive_policy_errors = retries;
        self
    }
}

/// Point-in-time snapshot of a session; returned by [`SessionHandle::snapshot`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionSnapshot {
    pub session_id: SessionId,
    pub state: SessionState,
    /// The goal this session was started with.
    pub goal: String,
    /// The most recent operator steer message, if any.
    pub last_steer: Option<String>,
    /// Most recent reason detail: completion summary, error text, or stop reason.
    pub detail: Option<String>,
    pub metrics: SessionMetrics,
}

struct ControlState {
    state: SessionState,
    last_steer: Option<String>,
    detail: Option<String>,
    metrics: SessionMetrics,
    started_at: Option<Instant>,
    perception_ms_total: u64,
    policy_ms_total: u64,
    perception_latency_samples: u64,
    policy_latency_samples: u64,
}

impl ControlState {
    fn new() -> Self {
        Self {
            state: SessionState::Idle,
            last_steer: None,
            detail: None,
            metrics: SessionMetrics::default(),
            started_at: None,
            perception_ms_total: 0,
            policy_ms_total: 0,
            perception_latency_samples: 0,
            policy_latency_samples: 0,
        }
    }

    fn snapshot(&self, session_id: &SessionId, goal: &str) -> SessionSnapshot {
        let mut metrics = self.metrics.clone();
        metrics.elapsed_ms = self
            .started_at
            .map(|started| started.elapsed().as_millis() as u64)
            .unwrap_or(0);
        metrics.avg_perception_ms = if self.perception_latency_samples == 0 {
            0.0
        } else {
            self.perception_ms_total as f64 / self.perception_latency_samples as f64
        };
        metrics.avg_policy_ms = if self.policy_latency_samples == 0 {
            0.0
        } else {
            self.policy_ms_total as f64 / self.policy_latency_samples as f64
        };
        SessionSnapshot {
            session_id: session_id.clone(),
            state: self.state,
            goal: goal.to_string(),
            last_steer: self.last_steer.clone(),
            detail: self.detail.clone(),
            metrics,
        }
    }
}

struct Control {
    state: Mutex<ControlState>,
    /// Stored as an `AtomicBool` so `stop()` can flip it synchronously without
    /// taking the state mutex or driving a watch channel.
    stop_requested: AtomicBool,
    stop_tx: watch::Sender<bool>,
    steer_notify: Notify,
}

impl Control {
    fn new() -> Self {
        let (stop_tx, _rx) = watch::channel(false);
        Self {
            state: Mutex::new(ControlState::new()),
            stop_requested: AtomicBool::new(false),
            stop_tx,
            steer_notify: Notify::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ControlState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn stop_signal(&self) -> watch::Receiver<bool> {
        self.stop_tx.subscribe()
    }
}

/// Shared handle for steering or stopping a running session and inspecting it.
///
/// Cloning shares the same control state. The server keeps one handle for the
/// active session so HTTP routes can forward `POST /runs/{id}/steer` messages.
#[derive(Clone)]
pub struct SessionHandle {
    session_id: SessionId,
    goal: Arc<str>,
    control: Arc<Control>,
}

impl std::fmt::Debug for SessionHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.control.lock().state;
        f.debug_struct("SessionHandle")
            .field("session_id", &self.session_id)
            .field("goal", &self.goal.as_ref())
            .field("state", &state)
            .finish()
    }
}

impl SessionHandle {
    /// The session this handle controls.
    pub fn session_id(&self) -> &SessionId {
        &self.session_id
    }

    /// Queues a mid-session steering message for the policy. Blank messages are
    /// ignored; returns whether the message was accepted.
    pub fn steer(&self, msg: &str) -> bool {
        let trimmed = msg.trim();
        if trimmed.is_empty() {
            return false;
        }
        let mut state = self.control.lock();
        if state.state.is_terminal() {
            return false;
        }
        state.last_steer = Some(trimmed.to_string());
        self.control.steer_notify.notify_waiters();
        true
    }

    /// Requests the session stop at the next safe point (before the next
    /// capture or action). Cancels the current action batch and futures in
    /// progress. Returns false when the session was already terminal.
    pub fn stop(&self) -> bool {
        let mut state = self.control.lock();
        if state.state.is_terminal() {
            return false;
        }
        state.detail = Some("stopped by operator".to_string());
        state.state = SessionState::Stopped;
        drop(state);
        self.control.stop_requested.store(true, Ordering::SeqCst);
        self.control.stop_tx.send_replace(true);
        self.control.steer_notify.notify_waiters();
        true
    }

    /// A consistent point-in-time view of the session's state and metrics.
    pub fn snapshot(&self) -> SessionSnapshot {
        let state = self.control.lock();
        state.snapshot(&self.session_id, &self.goal)
    }

    /// Latest steering message set on this handle, if any.
    pub fn last_steer(&self) -> Option<String> {
        self.control.lock().last_steer.clone()
    }
}

/// A running computer-use session: observe → perceive → decide → act.
///
/// Construct with [`ComputerUseSession::new`] (or a builder), obtain a
/// [`SessionHandle`] with [`ComputerUseSession::handle`] before calling
/// [`ComputerUseSession::run`], and drive it to a terminal [`SessionState`].
/// All shared inputs and outputs live in the session's [`SessionCoordinator`];
/// [`ComputerUseSession::new`] accepts that coordinator so the session often
/// reuses the router's coordinator and therefore shares its exclusive lease,
/// kill switch and cursor history.
pub struct ComputerUseSession {
    session_id: SessionId,
    goal: String,
    runtime: Arc<dyn DesktopRuntime>,
    perception: Arc<dyn PerceptionBackend>,
    policy: Arc<dyn PolicyBackend>,
    vla: Option<Arc<dyn VlaInferenceProvider>>,
    coordinator: SessionCoordinator,
    kill_switch: KillSwitch,
    config: SessionConfig,
    control: Arc<Control>,
}

impl ComputerUseSession {
    /// Creates a session with the default budgets.
    pub fn new(
        runtime: Arc<dyn DesktopRuntime>,
        perception: Arc<dyn PerceptionBackend>,
        policy: Arc<dyn PolicyBackend>,
        coordinator: SessionCoordinator,
        kill_switch: KillSwitch,
    ) -> Self {
        Self::with_goal(
            SessionId::new(),
            "computer-use session",
            runtime,
            perception,
            policy,
            coordinator,
            kill_switch,
        )
    }

    /// Creates a session with an explicit id and goal (default budgets).
    #[allow(clippy::too_many_arguments)]
    pub fn with_goal(
        session_id: SessionId,
        goal: impl Into<String>,
        runtime: Arc<dyn DesktopRuntime>,
        perception: Arc<dyn PerceptionBackend>,
        policy: Arc<dyn PolicyBackend>,
        coordinator: SessionCoordinator,
        kill_switch: KillSwitch,
    ) -> Self {
        let goal = goal.into();
        Self {
            session_id,
            control: Arc::new(Control::new()),
            goal,
            runtime,
            perception,
            policy,
            vla: None,
            coordinator,
            kill_switch,
            config: SessionConfig::new(String::new()),
        }
    }

    /// Replaces the session configuration (including the goal used for
    /// perception and policy decisions).
    pub fn with_config(mut self, config: SessionConfig) -> Self {
        if !config.goal.trim().is_empty() {
            self.goal = config.goal.trim().to_string();
        }
        self.config = config;
        self
    }

    /// Attaches a Dexter-1 VLA provider used when the policy delegates.
    pub fn with_vla_provider(mut self, provider: Arc<dyn VlaInferenceProvider>) -> Self {
        self.vla = Some(provider);
        self
    }

    /// The session id.
    pub fn session_id(&self) -> &SessionId {
        &self.session_id
    }

    /// The configured goal.
    pub fn goal(&self) -> &str {
        &self.goal
    }

    /// The shared control handle for steering/stopping/snapshotting.
    pub fn handle(&self) -> SessionHandle {
        SessionHandle {
            session_id: self.session_id.clone(),
            goal: Arc::from(self.goal.as_str()),
            control: Arc::clone(&self.control),
        }
    }

    /// Runs the session to a terminal state.
    ///
    /// 1. Acquires the exclusive control lease (RAII; released on return).
    /// 2. Each cycle captures a frame through [`ScreenCaptureStream`], gates
    ///    out unchanged frames while their stale streak is within
    ///    `max_stale_ms`, perceives changed frames, merges pending steering, and
    ///    asks the policy for a decision.
    /// 3. `ExecuteBatch` checks the batch deadline before executing each step;
    ///    expired batches are dropped without executing. Key-down state is
    ///    tracked and all held inputs are released on any error/abort path.
    /// 4. `DelegateVla` runs the attached provider through [`VlaController`]
    ///    for the requested `max_cycles`.
    /// 5. Terminates on `Done` (→ `Completed`), `Impossible` (→ `Failed`),
    ///    step/duration/stale budgets, kill switch or `stop()` (→ `Stopped`),
    ///    or a backend/runtime error (→ `Failed`).
    ///
    /// Errors are reported in the snapshot `detail`; this method returns the
    /// terminal snapshot either way so callers can always inspect metrics.
    pub async fn run(mut self) -> SessionSnapshot {
        let started = Instant::now();
        {
            let mut state = self.control.lock();
            state.state = SessionState::Running;
            state.started_at = Some(started);
        }

        let outcome = self.run_inner(started).await;
        self.finish(outcome, started)
    }

    async fn run_inner(&mut self, started: Instant) -> SessionOutcome {
        let mut lease = match self.coordinator.acquire(self.session_id.clone()) {
            Ok(lease) => lease,
            Err(error) => {
                return SessionOutcome::Failed(format!("could not acquire control lease: {error}"));
            }
        };
        lease.set_release_callback(|| {});

        let mut stop_rx = self.control.stop_signal();
        let stream = ScreenCaptureStream::new(Arc::clone(&self.runtime));
        let mut history: Vec<String> = Vec::new();
        let mut opened_urls: HashSet<String> = HashSet::new();

        let mut ran_steps = 0usize;
        let mut stale_since: Option<Instant> = None;
        let mut acted_since_last_frame = false;
        let mut stale_after_action_retries: u8 = 0;
        let mut consecutive_policy_errors: u8 = 0;
        let mut expected_cursor: Option<(i32, i32)> = None;

        loop {
            if let Some(control_error) = self.check_control(&lease) {
                self.release_inputs(&mut lease).await;
                return control_error.into_outcome();
            }
            if self.config.max_steps > 0 && ran_steps >= self.config.max_steps {
                return SessionOutcome::Stopped(format!(
                    "reached max_steps ({}) without a Done decision",
                    self.config.max_steps
                ));
            }
            if self.config.max_duration_ms > 0
                && started.elapsed() >= Duration::from_millis(self.config.max_duration_ms)
            {
                self.release_inputs(&mut lease).await;
                return SessionOutcome::Stopped(format!(
                    "reached max_duration_ms ({})",
                    self.config.max_duration_ms
                ));
            }

            // Capture: select the next stale frame or abort if capture fails
            // and the session was stopped/killed mid-call.
            let captured = match stream.next_frame().await {
                Ok(frame) => frame,
                Err(error) => {
                    if let Some(control_error) = self.check_control(&lease) {
                        self.release_inputs(&mut lease).await;
                        return control_error.into_outcome();
                    }
                    self.release_inputs(&mut lease).await;
                    return SessionOutcome::Failed(format!("capture failed: {error}"));
                }
            };

            let frame = captured.observation;
            let changed = captured.changed;
            {
                let mut state = self.control.lock();
                state.metrics.frames_captured += 1;
                if changed {
                    state.metrics.frames_changed += 1;
                } else {
                    state.metrics.stale_frames_dropped += 1;
                }
            }

            // User mouse takeover: when enabled, a captured pointer far from
            // the position our last pointer action left it means the user took
            // over, so release inputs and pause immediately. Checked before the
            // stale gate so takeover pauses even when pixels are unchanged.
            if self.config.pause_on_user_mouse
                && let Some((ex, ey)) = expected_cursor
                && (frame.cursor.x - ex).abs() + (frame.cursor.y - ey).abs() > 140
            {
                self.release_inputs(&mut lease).await;
                return SessionOutcome::Stopped("paused: user moved the mouse".to_string());
            }

            if changed {
                stale_since = None;
            } else if acted_since_last_frame {
                // Fast UI / High refresh (e.g. 120 Hz): the screen may not have
                // repainted yet right after our action. Wait one short interval
                // for the next frame; if it is still unchanged, stop waiting
                // and let perception/policy retry with different guidance
                // instead of burning the whole stale budget.
                if stale_after_action_retries == 0 {
                    stale_after_action_retries = 1;
                    self.wait_for_change(&mut stop_rx, self.config.frame_interval_ms)
                        .await;
                    continue;
                }
                stale_since = None;
                history.push(
                    "screen unchanged after last action; try a different action or direction"
                        .to_string(),
                );
            } else {
                // Stale frame within budget: wait for a change or an operator
                // steer, then capture again without re-perceiving.
                let since = *stale_since.get_or_insert_with(Instant::now);
                if self.config.max_stale_ms > 0
                    && since.elapsed() >= Duration::from_millis(self.config.max_stale_ms)
                {
                    self.release_inputs(&mut lease).await;
                    return SessionOutcome::Stopped(format!(
                        "screen unchanged for max_stale_ms ({})",
                        self.config.max_stale_ms
                    ));
                }
                self.wait_for_change(&mut stop_rx, self.config.frame_interval_ms)
                    .await;
                continue;
            }

            // A frame reached perception/policy: the post-action stale streak
            // is over and the next action must be judged against a fresh frame.
            acted_since_last_frame = false;
            stale_after_action_retries = 0;

            // Perception.
            let perception_started = Instant::now();
            let perception = match self.perception.observe(&frame, &self.goal).await {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    if let Some(control_error) = self.check_control(&lease) {
                        self.release_inputs(&mut lease).await;
                        return control_error.into_outcome();
                    }
                    self.release_inputs(&mut lease).await;
                    return SessionOutcome::Failed(format!(
                        "perception backend `{}` failed: {error}",
                        self.perception.name()
                    ));
                }
            };
            self.record_perception(perception_started.elapsed());

            let steer = self.control.lock().last_steer.clone();
            let policy_started = Instant::now();
            let (policy_handle, mut decisions) = {
                let policy = Arc::clone(&self.policy);
                let goal = self.goal.clone();
                let perception = perception.clone();
                let frame = frame.clone();
                let history = history.clone();
                let steer = steer.clone();
                let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
                let handle = tokio::spawn(async move {
                    policy
                        .decide_stream(
                            &goal,
                            &perception,
                            Some(&frame),
                            &history,
                            steer.as_deref(),
                            tx,
                        )
                        .await
                });
                (handle, rx)
            };

            loop {
                let decision = tokio::select! {
                    biased;
                    _ = stop_rx.changed() => {
                        if *stop_rx.borrow_and_update() {
                            self.record_policy(policy_started.elapsed());
                            policy_handle.abort();
                            let _ = policy_handle.await;
                            self.release_inputs(&mut lease).await;
                            let control_error = self
                                .check_control(&lease)
                                .unwrap_or(ControlError::Stopped);
                            return control_error.into_outcome();
                        }
                        continue;
                    }
                    decision = decisions.recv() => match decision {
                        Some(decision) => decision,
                        None => break,
                    },
                };
                ran_steps += 1;

                match decision {
                    PolicyDecision::Done { summary } => {
                        self.record_policy(policy_started.elapsed());
                        policy_handle.abort();
                        let _ = policy_handle.await;
                        return SessionOutcome::Completed(summary);
                    }
                    PolicyDecision::Impossible { reason } => {
                        self.record_policy(policy_started.elapsed());
                        policy_handle.abort();
                        let _ = policy_handle.await;
                        self.release_inputs(&mut lease).await;
                        return SessionOutcome::Failed(format!(
                            "policy reported impossible: {reason}"
                        ));
                    }
                    PolicyDecision::ExecuteBatch(batch) => {
                        let mut batch_expected_cursor = expected_cursor;
                        let feedback = self
                            .execute_batch(
                                batch,
                                &mut lease,
                                &mut stop_rx,
                                &mut history,
                                &mut batch_expected_cursor,
                                &mut opened_urls,
                            )
                            .await;
                        if let Some(control_error) = feedback.control_error {
                            self.record_policy(policy_started.elapsed());
                            policy_handle.abort();
                            let _ = policy_handle.await;
                            return control_error.into_outcome();
                        }
                        if let Some(message) = feedback.error {
                            self.record_policy(policy_started.elapsed());
                            policy_handle.abort();
                            let _ = policy_handle.await;
                            // Step failure aborts the session and releases inputs.
                            self.release_inputs(&mut lease).await;
                            return SessionOutcome::Failed(message);
                        }
                        if feedback.stale_dropped {
                            history.push("batch dropped as stale".to_string());
                        }
                        if feedback.stopped {
                            self.record_policy(policy_started.elapsed());
                            policy_handle.abort();
                            let _ = policy_handle.await;
                            return SessionOutcome::Stopped(
                                "stopped during action batch".to_string(),
                            );
                        }
                        if feedback.executed > 0 {
                            let mut summary = format!("executed {} action(s)", feedback.executed);
                            if let Some(last) = feedback.last_action {
                                summary = format!("{summary}: {last}");
                            }
                            history.push(summary);
                            acted_since_last_frame = true;
                            expected_cursor = batch_expected_cursor;
                        }
                    }
                    PolicyDecision::DelegateVla {
                        instruction,
                        max_cycles,
                    } => {
                        let cycles = max_cycles.max(1);
                        self.control.lock().metrics.vla_delegations += 1;
                        if self.vla.is_none() {
                            self.record_policy(policy_started.elapsed());
                            policy_handle.abort();
                            let _ = policy_handle.await;
                            self.release_inputs(&mut lease).await;
                            return SessionOutcome::Failed(format!(
                                "policy requested VLA delegation but no provider is attached: {instruction}"
                            ));
                        }
                        history.push(format!("delegate to VLA ({cycles} cycles): {instruction}"));
                        // Each delegation drives the Dexter-1 fast loop inside the
                        // cycle budget; a full run is counted as the step.
                        match self.delegate_to_vla(&instruction, cycles, &mut lease).await {
                            Ok((steps, status)) => {
                                let mut state = self.control.lock();
                                state.metrics.actions_executed += steps as u64;
                                drop(state);
                                history.push(format!(
                                    "VLA executed {steps} step(s), status={status:?}"
                                ));
                                acted_since_last_frame = true;
                                expected_cursor = None;
                            }
                            Err(DelegationError::Control(error)) => {
                                self.record_policy(policy_started.elapsed());
                                policy_handle.abort();
                                let _ = policy_handle.await;
                                self.release_inputs(&mut lease).await;
                                return error.into_outcome();
                            }
                            Err(DelegationError::Backend(message)) => {
                                self.record_policy(policy_started.elapsed());
                                policy_handle.abort();
                                let _ = policy_handle.await;
                                self.release_inputs(&mut lease).await;
                                return SessionOutcome::Failed(message);
                            }
                        }
                    }
                }
            }

            self.record_policy(policy_started.elapsed());
            match policy_handle.await {
                Ok(Ok(())) => {
                    consecutive_policy_errors = 0;
                }
                Ok(Err(error)) => {
                    if let Some(control_error) = self.check_control(&lease) {
                        self.release_inputs(&mut lease).await;
                        return control_error.into_outcome();
                    }
                    if consecutive_policy_errors < self.config.max_consecutive_policy_errors {
                        consecutive_policy_errors += 1;
                        history.push(format!(
                            "policy error (retrying {consecutive_policy_errors}/{}): {error}",
                            self.config.max_consecutive_policy_errors
                        ));
                        let retry_delay = Duration::from_millis(250);
                        tokio::select! {
                            biased;
                            _ = stop_rx.changed() => {
                                if *stop_rx.borrow_and_update() {
                                    let control_error = self.check_control(&lease)
                                        .unwrap_or(ControlError::Stopped);
                                    self.release_inputs(&mut lease).await;
                                    return control_error.into_outcome();
                                }
                            }
                            _ = tokio::time::sleep(retry_delay) => {}
                        }
                        continue;
                    }
                    self.release_inputs(&mut lease).await;
                    return SessionOutcome::Failed(format!(
                        "policy backend `{}` failed: {error}",
                        self.policy.name()
                    ));
                }
                Err(error) => {
                    self.release_inputs(&mut lease).await;
                    return SessionOutcome::Failed(format!(
                        "policy backend `{}` failed: {error}",
                        self.policy.name()
                    ));
                }
            }
            let interval = self.config.frame_interval_ms;
            if interval > 0 {
                tokio::select! {
                    biased;
                    _ = stop_rx.changed() => {
                        if *stop_rx.borrow_and_update() {
                            let control_error = self.check_control(&lease)
                                .unwrap_or(ControlError::Stopped);
                            self.release_inputs(&mut lease).await;
                            return control_error.into_outcome();
                        }
                    }
                    _ = tokio::time::sleep(Duration::from_millis(interval)) => {}
                }
            }
        }
    }

    /// Checks the kill switch, our own stop flag and the lease cancellation
    /// state in that order of precedence.
    fn check_control(&self, lease: &SessionLease) -> Option<ControlError> {
        if self.kill_switch.is_killed() {
            return Some(ControlError::Killed);
        }
        if self.control.stop_requested.load(Ordering::SeqCst) {
            return Some(ControlError::Stopped);
        }
        if lease.is_cancelled() {
            return Some(ControlError::Stopped);
        }
        None
    }

    /// Releases every held mouse button and key, and clears the lease flag.
    async fn release_inputs(&self, lease: &mut SessionLease) {
        lease.set_button_down(false);
        let _ = self.runtime.release_all_inputs().await;
    }

    fn record_perception(&self, elapsed: Duration) {
        let mut state = self.control.lock();
        state.metrics.perception_calls += 1;
        state.perception_latency_samples += 1;
        state.perception_ms_total += elapsed.as_millis() as u64;
    }

    fn record_policy(&self, elapsed: Duration) {
        let mut state = self.control.lock();
        state.metrics.policy_calls += 1;
        state.policy_latency_samples += 1;
        state.policy_ms_total += elapsed.as_millis() as u64;
    }

    /// Waits up to `delay` for either the interval to pass or an operator
    /// steer/stop to arrive, whichever comes first.
    async fn wait_for_change(&self, stop_rx: &mut watch::Receiver<bool>, delay: u64) {
        if self.control.stop_requested.load(Ordering::SeqCst) || *stop_rx.borrow() {
            return;
        }
        let notified = self.control.steer_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let delay = Duration::from_millis(delay.max(1));
        tokio::select! {
            biased;
            _ = stop_rx.changed() => {}
            _ = &mut notified => {}
            _ = tokio::time::sleep(delay) => {}
        }
    }

    /// Executes one policy batch, tracking the last executed action and
    /// surfacing control aborts and step errors to the caller.
    async fn execute_batch(
        &mut self,
        batch: ActionBatch,
        lease: &mut SessionLease,
        stop_rx: &mut watch::Receiver<bool>,
        history: &mut Vec<String>,
        expected_cursor: &mut Option<(i32, i32)>,
        opened_urls: &mut HashSet<String>,
    ) -> BatchOutcome {
        let mut outcome = BatchOutcome::default();
        let started = Instant::now();
        if batch.deadline_ms > 0 && now_ms() > batch.deadline_ms {
            outcome.stale_dropped = true;
            return outcome;
        }

        for (index, timed) in batch.steps.iter().enumerate() {
            if let Some(control_error) = self.check_control(lease) {
                outcome.abort(lease, control_error, &self.runtime).await;
                return outcome;
            }
            if let Some(control_error) = self.check_stop_rx(stop_rx) {
                outcome.abort(lease, control_error, &self.runtime).await;
                return outcome;
            }
            if timed.delay_ms > 0 {
                tokio::select! {
                    biased;
                    _ = stop_rx.changed() => {
                        if let Some(control_error) = self.check_stop_rx(stop_rx) {
                            outcome.abort(lease, control_error, &self.runtime).await;
                            return outcome;
                        }
                    }
                    _ = tokio::time::sleep(Duration::from_millis(timed.delay_ms)) => {}
                }
            }
            if let Some(control_error) = self.check_control(lease) {
                outcome.abort(lease, control_error, &self.runtime).await;
                return outcome;
            }
            if let Some(control_error) = self.check_stop_rx(stop_rx) {
                outcome.abort(lease, control_error, &self.runtime).await;
                return outcome;
            }
            if batch.deadline_ms > 0 && now_ms() > batch.deadline_ms {
                outcome.stale_dropped = true;
                if index == 0 {
                    return outcome;
                }
                outcome.stopped = true;
                return outcome;
            }
            if let ComputerAction::OpenUrl { url } = &timed.action {
                let normalized = url.trim().trim_end_matches('/').to_ascii_lowercase();
                if !opened_urls.insert(normalized) {
                    history.push(format!(
                        "already opened {url} earlier in this session; interact with the visible page directly instead of calling open_url again"
                    ));
                    continue;
                }
            }
            match self.apply_action(&timed.action, lease).await {
                Ok(()) => {
                    self.control.lock().metrics.actions_executed += 1;
                    outcome.executed += 1;
                    track_expected_cursor(expected_cursor, &timed.action);
                    outcome.last_action = Some(format!("{:?}", timed.action));
                    history.push(format!("{:?}", timed.action));
                }
                Err(error) => {
                    outcome.error = Some(format!("action {} failed: {error}", index));
                    return outcome;
                }
            }
        }
        outcome.elapsed_ms = started.elapsed().as_millis() as u64;
        outcome
    }

    fn check_stop_rx(&self, stop_rx: &mut watch::Receiver<bool>) -> Option<ControlError> {
        if *stop_rx.borrow_and_update() || self.control.stop_requested.load(Ordering::SeqCst) {
            return Some(ControlError::Stopped);
        }
        None
    }

    /// Executes one action, keeping track of pressed mouse buttons on the lease.
    async fn apply_action(&self, action: &ComputerAction, lease: &mut SessionLease) -> Result<()> {
        match action {
            ComputerAction::MouseDown { .. } => {
                lease.set_button_down(true);
                self.runtime.execute(action).await?;
            }
            ComputerAction::MouseUp { .. } => {
                lease.set_button_down(false);
                self.runtime.execute(action).await?;
            }
            other => {
                self.runtime.execute(other).await?;
            }
        }
        Ok(())
    }

    /// Runs the Dexter-1 fast loop for `max_cycles` against the attached
    /// provider.
    async fn delegate_to_vla(
        &mut self,
        instruction: &str,
        max_cycles: usize,
        lease: &mut SessionLease,
    ) -> std::result::Result<(usize, VlaStatus), DelegationError> {
        let Some(provider) = self.vla.clone() else {
            return Err(DelegationError::Backend(
                "no VLA provider attached for delegation".into(),
            ));
        };
        let mut controller = VlaController::new(
            provider,
            Arc::clone(&self.runtime),
            self.kill_switch.clone(),
        );
        match controller
            .run(self.session_id.clone(), instruction, lease, max_cycles)
            .await
        {
            Ok(outcome) => {
                if outcome.aborted {
                    if let Some(error) = self.check_control(lease) {
                        return Err(DelegationError::Control(error));
                    }
                    return Err(DelegationError::Control(ControlError::Stopped));
                }
                Ok((outcome.steps_executed, outcome.status))
            }
            Err(ComputerError::Killed) => Err(DelegationError::Control(ControlError::Killed)),
            Err(ComputerError::Cancelled) => Err(DelegationError::Control(ControlError::Stopped)),
            Err(other) => Err(DelegationError::Backend(format!(
                "VLA delegation failed: {other}"
            ))),
        }
    }

    fn finish(self, outcome: SessionOutcome, started: Instant) -> SessionSnapshot {
        let mut state = self.control.lock();
        match outcome {
            SessionOutcome::Completed(summary) => {
                state.state = SessionState::Completed;
                state.detail = Some(if summary.trim().is_empty() {
                    "done".to_string()
                } else {
                    summary
                });
            }
            SessionOutcome::Stopped(detail) => {
                state.state = SessionState::Stopped;
                state.detail = Some(detail);
            }
            SessionOutcome::Failed(detail) => {
                state.state = SessionState::Failed;
                state.detail = Some(detail);
            }
        }
        state.metrics.elapsed_ms = started.elapsed().as_millis() as u64;
        state.snapshot(&self.session_id, &self.goal)
    }
}

/// Updates the pointer position the session expects after executing `action`
/// so a later observation can detect a user mouse takeover.
fn track_expected_cursor(expected: &mut Option<(i32, i32)>, action: &ComputerAction) {
    match action {
        ComputerAction::Move { x, y }
        | ComputerAction::Click { x, y }
        | ComputerAction::DoubleClick { x, y }
        | ComputerAction::RightClick { x, y }
        | ComputerAction::MouseDown { x, y }
        | ComputerAction::MouseUp { x, y } => *expected = Some((*x, *y)),
        ComputerAction::Drag { to, .. } => *expected = Some(*to),
        _ => {}
    }
}

/// Why a session stopped; converted into a terminal [`SessionState`] plus detail.
enum SessionOutcome {
    Completed(String),
    Stopped(String),
    Failed(String),
}

/// Internal control-stop classification mapped onto `Stopped`/`Failed`.
enum ControlError {
    Killed,
    Stopped,
}

impl ControlError {
    fn into_outcome(self) -> SessionOutcome {
        match self {
            ControlError::Killed => SessionOutcome::Stopped("kill switch engaged".to_string()),
            ControlError::Stopped => SessionOutcome::Stopped("session stopped".to_string()),
        }
    }
}

enum DelegationError {
    Control(ControlError),
    Backend(String),
}

#[derive(Default)]
struct BatchOutcome {
    executed: usize,
    elapsed_ms: u64,
    stale_dropped: bool,
    error: Option<String>,
    last_action: Option<String>,
    stopped: bool,
    control_error: Option<ControlError>,
}

impl BatchOutcome {
    /// Marks the batch as aborted and releases every held input.
    async fn abort(
        &mut self,
        lease: &mut SessionLease,
        control_error: ControlError,
        runtime: &Arc<dyn DesktopRuntime>,
    ) {
        lease.set_button_down(false);
        let _ = runtime.release_all_inputs().await;
        self.control_error = Some(control_error);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusive_lease_rejects_concurrent_holder_and_releases_on_drop() {
        let coordinator = SessionCoordinator::new();
        let first = coordinator.acquire(SessionId("s1".into())).unwrap();
        assert_eq!(
            coordinator.current_holder().as_ref().map(SessionId::as_str),
            Some("s1")
        );

        // A second controller contends for the desktop and is rejected cleanly.
        let err = coordinator.acquire(SessionId("s2".into())).unwrap_err();
        assert_eq!(err.code(), "busy");
        assert!(err.to_string().contains("s1"), "{err}");

        // Dropping the first lease frees control for the next controller.
        drop(first);
        assert!(coordinator.current_holder().is_none());
        let second = coordinator.acquire(SessionId("s2".into())).unwrap();
        assert_eq!(second.session_id().as_str(), "s2");
    }

    #[test]
    fn held_button_auto_releases_on_drop_cancel_and_kill() {
        use std::sync::atomic::AtomicUsize;

        for mode in ["drop", "cancel", "kill"] {
            let coordinator = SessionCoordinator::new();
            let released = Arc::new(AtomicUsize::new(0));
            let counter = Arc::clone(&released);

            let mut lease = coordinator.acquire(SessionId("drag".into())).unwrap();
            lease.set_release_callback(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            });
            lease.set_button_down(true);
            assert!(coordinator.button_down());

            match mode {
                "drop" => drop(lease),
                "cancel" => {
                    lease.cancel();
                    assert_eq!(released.load(Ordering::SeqCst), 1, "cancel releases once");
                    // Dropping after cancel must not double-fire the callback.
                    drop(lease);
                }
                "kill" => {
                    lease.kill();
                    assert_eq!(released.load(Ordering::SeqCst), 1, "kill releases once");
                    drop(lease);
                }
                _ => unreachable!(),
            }

            assert_eq!(
                released.load(Ordering::SeqCst),
                1,
                "mode {mode} released once"
            );
            assert!(
                !coordinator.button_down(),
                "mode {mode} cleared button_down"
            );
            assert!(
                coordinator.current_holder().is_none(),
                "mode {mode} freed lease"
            );
        }
    }

    #[test]
    fn cursor_history_ring_is_bounded_to_sixty_samples() {
        let mut history = CursorHistory::new();
        assert_eq!(history.capacity(), 60);
        assert!(history.is_empty());

        for i in 0..200u64 {
            history.push(CursorSample {
                x: i as i32,
                y: (i * 2) as i32,
                button_down: false,
                timestamp_ms: i,
            });
            assert!(history.len() <= 60);
        }

        assert_eq!(history.len(), 60);
        assert_eq!(history.samples().len(), 60);
        // Oldest retained sample is 140 (200 - 60); newest is 199.
        assert_eq!(history.samples().front().unwrap().x, 140);
        assert_eq!(history.latest().unwrap().x, 199);
        assert_eq!(history.latest().unwrap().timestamp_ms, 199);
    }

    // --- ComputerUseSession tests -------------------------------------------

    use crate::perception::PerceptionSnapshot;
    use crate::runtime::FakeDesktopRuntime;
    use crate::types::{ActionChunk, FrameObservation, VlaActionStep};
    use crate::vla::{VlaHealth, VlaPredictRequest};
    use async_trait::async_trait;

    /// Policy that replays a scripted decision list, then reports `Done`.
    struct ScriptedPolicy {
        decisions: Mutex<VecDeque<PolicyDecision>>,
        steers: Arc<Mutex<Vec<Option<String>>>>,
    }

    impl ScriptedPolicy {
        fn new(decisions: Vec<PolicyDecision>, steers: Arc<Mutex<Vec<Option<String>>>>) -> Self {
            Self {
                decisions: Mutex::new(decisions.into()),
                steers,
            }
        }
    }

    #[async_trait]
    impl PolicyBackend for ScriptedPolicy {
        fn name(&self) -> &str {
            "scripted"
        }

        async fn decide(
            &self,
            _goal: &str,
            _perception: &PerceptionSnapshot,
            _history: &[String],
            steer: Option<&str>,
        ) -> Result<PolicyDecision> {
            self.steers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(steer.map(str::to_string));
            let mut decisions = self
                .decisions
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            Ok(decisions.pop_front().unwrap_or(PolicyDecision::Done {
                summary: "done".into(),
            }))
        }
    }

    /// Policy that blocks until an external `Notify` fires, signalling that it
    /// started so a test can steer/stop mid-session.
    struct BlockingPolicy {
        started: Arc<Notify>,
        release: Arc<Notify>,
        decisions: Mutex<VecDeque<PolicyDecision>>,
        steers: Arc<Mutex<Vec<Option<String>>>>,
        block_on_call: usize,
    }

    #[async_trait]
    impl PolicyBackend for BlockingPolicy {
        fn name(&self) -> &str {
            "blocking"
        }

        async fn decide(
            &self,
            _goal: &str,
            _perception: &PerceptionSnapshot,
            _history: &[String],
            steer: Option<&str>,
        ) -> Result<PolicyDecision> {
            let call = {
                let mut steers = self.steers.lock().unwrap_or_else(PoisonError::into_inner);
                steers.push(steer.map(str::to_string));
                steers.len()
            };
            if call == self.block_on_call {
                self.started.notify_one();
                self.release.notified().await;
            }
            let mut decisions = self
                .decisions
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            Ok(decisions.pop_front().unwrap_or(PolicyDecision::Done {
                summary: "done".into(),
            }))
        }
    }

    /// Minimal VLA provider that executes one chunk and reports `Done`.
    struct OneShotVla;

    #[async_trait]
    impl VlaInferenceProvider for OneShotVla {
        fn name(&self) -> &str {
            "one-shot"
        }

        async fn health_probe(&self) -> Result<VlaHealth> {
            Ok(VlaHealth {
                ok: true,
                rtt_ms: 1,
                model_version: "test".into(),
            })
        }

        async fn predict(&self, req: VlaPredictRequest) -> Result<ActionChunk> {
            Ok(ActionChunk {
                session_id: req.session_id,
                frame_seq: req.observation.seq,
                deadline_ms: now_ms() + 10_000,
                status: VlaStatus::Done,
                steps: vec![VlaActionStep {
                    x: 5,
                    y: 6,
                    gesture: "click".into(),
                    hold_ms: 0,
                }],
            })
        }
    }

    fn click_batch(x: i32, y: i32) -> PolicyDecision {
        PolicyDecision::ExecuteBatch(ActionBatch {
            steps: vec![crate::types::TimedAction {
                action: ComputerAction::Click { x, y },
                delay_ms: 0,
            }],
            deadline_ms: now_ms() + 10_000,
        })
    }

    fn build_session(
        runtime: Arc<FakeDesktopRuntime>,
        policy: Arc<dyn PolicyBackend>,
        goal: &str,
        config: SessionConfig,
    ) -> ComputerUseSession {
        ComputerUseSession::with_goal(
            SessionId("sess-test".into()),
            goal,
            runtime,
            Arc::new(crate::perception::PassthroughPerceptionBackend::default()),
            policy,
            SessionCoordinator::new(),
            KillSwitch::new(),
        )
        .with_config(config)
    }

    #[tokio::test]
    async fn session_runs_multi_step_to_completion() {
        let runtime = Arc::new(FakeDesktopRuntime::new());
        let steers = Arc::new(Mutex::new(Vec::new()));
        let policy = Arc::new(ScriptedPolicy::new(
            vec![
                click_batch(10, 20),
                PolicyDecision::ExecuteBatch(ActionBatch {
                    steps: vec![
                        crate::types::TimedAction {
                            action: ComputerAction::KeyCombo {
                                keys: vec!["cmd".into(), "c".into()],
                            },
                            delay_ms: 0,
                        },
                        crate::types::TimedAction {
                            action: ComputerAction::TypeText {
                                text: "hello".into(),
                            },
                            delay_ms: 0,
                        },
                    ],
                    deadline_ms: now_ms() + 10_000,
                }),
                PolicyDecision::DelegateVla {
                    instruction: "drag the slider".into(),
                    max_cycles: 1,
                },
                PolicyDecision::Done {
                    summary: "all done".into(),
                },
            ],
            Arc::clone(&steers),
        ));
        let config = SessionConfig::new("fill the form")
            .with_max_steps(10)
            .with_frame_interval_ms(1);
        let session = build_session(Arc::clone(&runtime), policy, "fill the form", config)
            .with_vla_provider(Arc::new(OneShotVla));
        let handle = session.handle();
        let snapshot = session.run().await;

        assert_eq!(
            snapshot.state,
            SessionState::Completed,
            "detail: {:?} metrics: {:?}",
            snapshot.detail,
            snapshot.metrics
        );
        assert_eq!(snapshot.detail.as_deref(), Some("all done"));
        assert_eq!(snapshot.goal, "fill the form");
        // 2 batch clicks/combo/type steps + 1 VLA click step.
        assert_eq!(snapshot.metrics.actions_executed, 4);
        assert_eq!(snapshot.metrics.perception_calls, 4);
        assert_eq!(snapshot.metrics.policy_calls, 4);
        assert_eq!(snapshot.metrics.vla_delegations, 1);
        assert_eq!(runtime.actions().len(), 4);
        assert_eq!(runtime.actions()[0], ComputerAction::Click { x: 10, y: 20 });
        assert_eq!(handle.snapshot().state, SessionState::Completed);
        // Policy saw the steer slot as None on every call.
        assert!(steers.lock().unwrap().iter().all(|steer| steer.is_none()));
    }

    #[tokio::test]
    async fn session_steer_mid_run_reaches_next_policy_call() {
        let runtime = Arc::new(FakeDesktopRuntime::new());
        let steers = Arc::new(Mutex::new(Vec::new()));
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let policy = Arc::new(BlockingPolicy {
            started: Arc::clone(&started),
            release: Arc::clone(&release),
            decisions: Mutex::new(
                vec![
                    click_batch(1, 2),
                    PolicyDecision::Done {
                        summary: "steered done".into(),
                    },
                ]
                .into(),
            ),
            steers: Arc::clone(&steers),
            block_on_call: 1,
        });
        let config = SessionConfig::new("goal")
            .with_max_steps(5)
            .with_frame_interval_ms(1);
        let session = build_session(Arc::clone(&runtime), policy, "goal", config);
        let handle = session.handle();

        let driver = tokio::spawn(async move { session.run().await });
        started.notified().await;
        assert!(handle.steer("click the blue button"));
        release.notify_one();
        let snapshot = driver.await.unwrap();

        assert_eq!(snapshot.state, SessionState::Completed);
        assert_eq!(
            snapshot.last_steer.as_deref(),
            Some("click the blue button")
        );
        let observed = steers.lock().unwrap();
        assert_eq!(observed.len(), 2);
        assert!(observed[0].is_none(), "first call had no steer yet");
        assert_eq!(
            observed[1].as_deref(),
            Some("click the blue button"),
            "second policy call saw the steer"
        );
    }

    #[tokio::test]
    async fn kill_switch_aborts_session_and_releases_all_inputs() {
        let runtime = Arc::new(FakeDesktopRuntime::new());
        let steers = Arc::new(Mutex::new(Vec::new()));
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let policy = Arc::new(BlockingPolicy {
            started: Arc::clone(&started),
            release: Arc::clone(&release),
            decisions: Mutex::new(
                vec![PolicyDecision::ExecuteBatch(ActionBatch {
                    steps: vec![
                        crate::types::TimedAction {
                            action: ComputerAction::KeyDown {
                                key: "shift".into(),
                            },
                            delay_ms: 0,
                        },
                        crate::types::TimedAction {
                            action: ComputerAction::Wait { ms: 50 },
                            delay_ms: 0,
                        },
                        crate::types::TimedAction {
                            action: ComputerAction::Click { x: 9, y: 9 },
                            delay_ms: 0,
                        },
                    ],
                    deadline_ms: now_ms() + 10_000,
                })]
                .into(),
            ),
            steers: Arc::clone(&steers),
            block_on_call: 1,
        });
        let kill = KillSwitch::new();
        let config = SessionConfig::new("goal")
            .with_max_steps(5)
            .with_frame_interval_ms(1);
        let session = ComputerUseSession::with_goal(
            SessionId("sess-kill".into()),
            "goal",
            Arc::clone(&runtime) as Arc<dyn DesktopRuntime>,
            Arc::new(crate::perception::PassthroughPerceptionBackend::default()),
            policy,
            SessionCoordinator::new(),
            kill.clone(),
        )
        .with_config(config);

        // Engage the kill switch while the first policy decision is in flight;
        // the session must abort before executing any action from its batch.
        let kill_probe = kill.clone();
        tokio::spawn(async move {
            started.notified().await;
            kill_probe.engage();
            release.notify_one();
        });

        let snapshot = session.run().await;
        assert_eq!(snapshot.state, SessionState::Stopped);
        assert!(
            snapshot
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("kill switch")),
            "detail: {:?}",
            snapshot.detail
        );
        assert!(
            runtime.release_count() >= 1,
            "release_all_inputs was called"
        );
        assert!(runtime.held_keys().is_empty(), "held keys were released");
        // The kill switch stopped before the trailing click executed.
        assert!(
            runtime
                .actions()
                .iter()
                .all(|action| !matches!(action, ComputerAction::Click { x: 9, y: 9 })),
            "post-kill click must not execute: {:?}",
            runtime.actions()
        );
    }

    #[tokio::test]
    async fn unchanged_frames_are_dropped_as_stale_and_retried() {
        // Runtime returning a scripted sequence of frame byte payloads; after
        // the script is exhausted it holds the last payload (unchanged).
        struct ScriptedFrameRuntime {
            payloads: Mutex<VecDeque<Vec<u8>>>,
        }

        impl ScriptedFrameRuntime {
            fn new(payloads: Vec<&[u8]>) -> Self {
                Self {
                    payloads: Mutex::new(payloads.into_iter().map(|p| p.to_vec()).collect()),
                }
            }

            /// Next scripted frame; once only the last entry remains it is
            /// repeated (an unchanged screen).
            fn next_bytes(&self) -> Vec<u8> {
                let mut payloads = self.payloads.lock().unwrap();
                if payloads.len() > 1 {
                    payloads.pop_front().unwrap()
                } else {
                    payloads.front().cloned().unwrap_or_default()
                }
            }
        }

        #[async_trait]
        impl DesktopRuntime for ScriptedFrameRuntime {
            async fn observe(&self, seq: u64) -> Result<FrameObservation> {
                let bytes = self.next_bytes();
                Ok(FrameObservation {
                    seq,
                    timestamp_ms: now_ms(),
                    width: 100,
                    height: 50,
                    png_bytes: bytes,
                    cursor: CursorSample {
                        x: 0,
                        y: 0,
                        button_down: false,
                        timestamp_ms: now_ms(),
                    },
                    fovea_png_bytes: None,
                })
            }

            async fn execute(
                &self,
                action: &ComputerAction,
            ) -> Result<crate::types::ActionReceipt> {
                // This scripted runtime models a screen that only changes on
                // the scripted frames, not on every input action.
                Ok(crate::types::ActionReceipt::ok(
                    SessionId("scripted".into()),
                    format!("{action:?}"),
                ))
            }

            async fn release_all_buttons(&self) -> Result<()> {
                Ok(())
            }

            async fn permissions(&self) -> crate::types::PermissionStatus {
                crate::types::PermissionStatus::default()
            }
        }

        // Captures: A (changed) -> policy clicks; B (changed) -> policy
        // returns an empty batch; the repeated B frame is dropped as stale
        // without calling perception or policy; C (changed) -> policy Done.
        let runtime: Arc<dyn DesktopRuntime> = Arc::new(ScriptedFrameRuntime::new(vec![
            b"frame-A", b"frame-B", b"frame-B", b"frame-C",
        ]));
        let steers = Arc::new(Mutex::new(Vec::new()));
        let policy = Arc::new(ScriptedPolicy::new(
            vec![
                click_batch(3, 4),
                PolicyDecision::ExecuteBatch(ActionBatch {
                    steps: Vec::new(),
                    deadline_ms: now_ms() + 10_000,
                }),
                PolicyDecision::Done {
                    summary: "ok".into(),
                },
            ],
            steers,
        ));
        let config = SessionConfig::new("goal")
            .with_max_steps(5)
            .with_frame_interval_ms(1)
            .with_max_stale_ms(5_000);
        let session = ComputerUseSession::with_goal(
            SessionId("sess-stale".into()),
            "goal",
            runtime,
            Arc::new(crate::perception::PassthroughPerceptionBackend::default()),
            policy,
            SessionCoordinator::new(),
            KillSwitch::new(),
        )
        .with_config(config);
        let snapshot = session.run().await;

        assert_eq!(snapshot.state, SessionState::Completed);
        assert_eq!(snapshot.detail.as_deref(), Some("ok"));
        // A and B were changed; the repeated B frames were dropped as stale
        // without perception/policy calls; C then let the policy report Done.
        assert_eq!(snapshot.metrics.frames_changed, 3);
        assert_eq!(snapshot.metrics.stale_frames_dropped, 1);
        assert_eq!(snapshot.metrics.perception_calls, 3);
        assert_eq!(snapshot.metrics.policy_calls, 3);
        assert_eq!(snapshot.metrics.actions_executed, 1);
        assert_eq!(snapshot.metrics.frames_captured, 4);
    }

    #[tokio::test]
    async fn stale_frame_after_action_recovers_and_notifies_policy() {
        /// Runtime whose captures are a fixed sequence and whose actions never
        /// change the screen (models a UI that ignores or is slow to react).
        struct StaticAfterActionRuntime {
            frames: Mutex<VecDeque<Vec<u8>>>,
            last_frame: Mutex<Vec<u8>>,
        }

        impl StaticAfterActionRuntime {
            fn new(frames: Vec<&[u8]>) -> Self {
                let frames: Vec<Vec<u8>> = frames.into_iter().map(|f| f.to_vec()).collect();
                let last = frames.last().cloned().unwrap_or_default();
                Self {
                    frames: Mutex::new(frames.into()),
                    last_frame: Mutex::new(last),
                }
            }
        }

        #[async_trait]
        impl DesktopRuntime for StaticAfterActionRuntime {
            async fn observe(&self, seq: u64) -> Result<FrameObservation> {
                let mut queue = self.frames.lock().unwrap();
                if let Some(next) = queue.pop_front() {
                    *self.last_frame.lock().unwrap() = next;
                }
                let bytes = self.last_frame.lock().unwrap().clone();
                Ok(FrameObservation {
                    seq,
                    timestamp_ms: now_ms(),
                    width: 100,
                    height: 50,
                    png_bytes: bytes,
                    cursor: CursorSample {
                        x: 0,
                        y: 0,
                        button_down: false,
                        timestamp_ms: now_ms(),
                    },
                    fovea_png_bytes: None,
                })
            }

            async fn execute(
                &self,
                action: &ComputerAction,
            ) -> Result<crate::types::ActionReceipt> {
                // Actions do not change the screen: the next capture repeats.
                Ok(crate::types::ActionReceipt::ok(
                    SessionId("static".into()),
                    format!("{action:?}"),
                ))
            }

            async fn release_all_buttons(&self) -> Result<()> {
                Ok(())
            }

            async fn permissions(&self) -> crate::types::PermissionStatus {
                crate::types::PermissionStatus::default()
            }
        }

        /// Policy that records whether the stale-recovery hint reached it.
        struct RecordingPolicy {
            decisions: Mutex<VecDeque<PolicyDecision>>,
            saw_stale_hint: Mutex<bool>,
        }

        #[async_trait]
        impl PolicyBackend for RecordingPolicy {
            fn name(&self) -> &str {
                "recording"
            }

            async fn decide(
                &self,
                _goal: &str,
                _perception: &PerceptionSnapshot,
                history: &[String],
                _steer: Option<&str>,
            ) -> Result<PolicyDecision> {
                if history
                    .iter()
                    .any(|entry| entry.contains("screen unchanged after last action"))
                {
                    *self.saw_stale_hint.lock().unwrap() = true;
                }
                let mut decisions = self.decisions.lock().unwrap();
                Ok(decisions.pop_front().unwrap_or(PolicyDecision::Done {
                    summary: "done".into(),
                }))
            }
        }

        // Captures: A (changed) -> policy clicks; the next two captures repeat
        // A: the first is survived by one short retry, the second triggers
        // stale-after-action recovery instead of waiting out max_stale_ms.
        // Policy is notified and returns Done.
        let runtime: Arc<dyn DesktopRuntime> =
            Arc::new(StaticAfterActionRuntime::new(vec![b"frame-A"]));
        let policy = Arc::new(RecordingPolicy {
            decisions: Mutex::new(
                vec![
                    click_batch(5, 5),
                    PolicyDecision::Done {
                        summary: "recovered".into(),
                    },
                ]
                .into(),
            ),
            saw_stale_hint: Mutex::new(false),
        });
        let config = SessionConfig::new("stuck goal")
            .with_max_steps(5)
            .with_frame_interval_ms(1)
            .with_max_stale_ms(10_000);
        let session = ComputerUseSession::with_goal(
            SessionId("sess-stale-action".into()),
            "stuck goal",
            runtime,
            Arc::new(crate::perception::PassthroughPerceptionBackend::default()),
            policy.clone(),
            SessionCoordinator::new(),
            KillSwitch::new(),
        )
        .with_config(config);
        let snapshot = session.run().await;

        assert_eq!(snapshot.state, SessionState::Completed);
        assert_eq!(snapshot.detail.as_deref(), Some("recovered"));
        // Perception/policy ran on frame A and again on the unchanged frame
        // after recovery, rather than dropping frames until max_stale_ms.
        assert_eq!(snapshot.metrics.perception_calls, 2);
        assert_eq!(snapshot.metrics.policy_calls, 2);
        assert!(
            *policy.saw_stale_hint.lock().unwrap(),
            "policy history carried the stale-after-action recovery hint"
        );
    }

    #[tokio::test]
    async fn user_mouse_movement_pauses_session_when_enabled() {
        use std::sync::atomic::AtomicUsize;

        /// Runtime whose cursor moves away from the session's last click once
        /// the agent has acted, simulating the user taking over the mouse.
        struct TakeoverCursorRuntime {
            cursor: Mutex<(i32, i32)>,
            execute_calls: AtomicUsize,
        }

        #[async_trait]
        impl DesktopRuntime for TakeoverCursorRuntime {
            async fn observe(&self, seq: u64) -> Result<FrameObservation> {
                let (x, y) = if self.execute_calls.load(Ordering::SeqCst) >= 1 {
                    (600, 600)
                } else {
                    *self.cursor.lock().unwrap()
                };
                let version = seq as u8;
                Ok(FrameObservation {
                    seq,
                    timestamp_ms: now_ms(),
                    width: 100,
                    height: 50,
                    png_bytes: vec![0x89, b'P', b'N', b'G', version],
                    cursor: CursorSample {
                        x,
                        y,
                        button_down: false,
                        timestamp_ms: now_ms(),
                    },
                    fovea_png_bytes: None,
                })
            }

            async fn execute(
                &self,
                action: &ComputerAction,
            ) -> Result<crate::types::ActionReceipt> {
                if let ComputerAction::Click { x, y } = action {
                    // The session's own click lands at the requested point.
                    *self.cursor.lock().unwrap() = (*x, *y);
                }
                self.execute_calls.fetch_add(1, Ordering::SeqCst);
                Ok(crate::types::ActionReceipt::ok(
                    SessionId("takeover".into()),
                    format!("{action:?}"),
                ))
            }

            async fn release_all_buttons(&self) -> Result<()> {
                Ok(())
            }

            async fn permissions(&self) -> crate::types::PermissionStatus {
                crate::types::PermissionStatus::default()
            }
        }

        /// Policy that always returns the same click so the session keeps
        /// looping until the user mouse takeover pauses it.
        struct TakeoverPolicy {
            clicks: Mutex<usize>,
        }

        #[async_trait]
        impl PolicyBackend for TakeoverPolicy {
            fn name(&self) -> &str {
                "takeover"
            }

            async fn decide(
                &self,
                _goal: &str,
                _perception: &PerceptionSnapshot,
                _history: &[String],
                _steer: Option<&str>,
            ) -> Result<PolicyDecision> {
                *self.clicks.lock().unwrap() += 1;
                Ok(click_batch(200, 200))
            }
        }

        let runtime = Arc::new(TakeoverCursorRuntime {
            cursor: Mutex::new((200, 200)),
            execute_calls: AtomicUsize::new(0),
        });
        let policy = Arc::new(TakeoverPolicy {
            clicks: Mutex::new(0),
        });
        let config = SessionConfig::new("go")
            .with_max_steps(10)
            .with_frame_interval_ms(1)
            .with_pause_on_user_mouse(true);
        let session = ComputerUseSession::with_goal(
            SessionId("sess-takeover".into()),
            "go",
            runtime.clone() as Arc<dyn DesktopRuntime>,
            Arc::new(crate::perception::PassthroughPerceptionBackend::default()),
            policy,
            SessionCoordinator::new(),
            KillSwitch::new(),
        )
        .with_config(config);

        // The runtime reports the cursor at (600, 600) on the first observe
        // after the agent's initial click, simulating the user grabbing the
        // mouse right after the first action.
        let snapshot = session.run().await;

        assert_eq!(snapshot.state, SessionState::Stopped);
        assert_eq!(
            snapshot.detail.as_deref(),
            Some("paused: user moved the mouse")
        );
    }

    #[tokio::test]
    async fn retries_transient_policy_errors_up_to_budget() {
        use std::sync::atomic::AtomicUsize;

        /// Runtime returning a distinct payload per capture so every loop
        /// iteration observes a changed frame and reaches the policy.
        struct CounterFrameRuntime {
            captures: AtomicUsize,
        }

        #[async_trait]
        impl DesktopRuntime for CounterFrameRuntime {
            async fn observe(&self, seq: u64) -> Result<FrameObservation> {
                let capture = self.captures.fetch_add(1, Ordering::SeqCst);
                Ok(FrameObservation {
                    seq,
                    timestamp_ms: now_ms(),
                    width: 100,
                    height: 50,
                    png_bytes: format!("frame-{capture}").into_bytes(),
                    cursor: CursorSample {
                        x: 0,
                        y: 0,
                        button_down: false,
                        timestamp_ms: now_ms(),
                    },
                    fovea_png_bytes: None,
                })
            }

            async fn execute(
                &self,
                action: &ComputerAction,
            ) -> Result<crate::types::ActionReceipt> {
                Ok(crate::types::ActionReceipt::ok(
                    SessionId("retry".into()),
                    format!("{action:?}"),
                ))
            }

            async fn release_all_buttons(&self) -> Result<()> {
                Ok(())
            }

            async fn permissions(&self) -> crate::types::PermissionStatus {
                crate::types::PermissionStatus::default()
            }
        }

        /// Policy that fails its first two calls, then completes.
        struct FlakyPolicy {
            calls: AtomicUsize,
            saw_retry_hint: Mutex<bool>,
        }

        #[async_trait]
        impl PolicyBackend for FlakyPolicy {
            fn name(&self) -> &str {
                "flaky"
            }

            async fn decide(
                &self,
                _goal: &str,
                _perception: &PerceptionSnapshot,
                history: &[String],
                _steer: Option<&str>,
            ) -> Result<PolicyDecision> {
                if history
                    .iter()
                    .any(|entry| entry.contains("policy error (retrying"))
                {
                    *self.saw_retry_hint.lock().unwrap() = true;
                }
                let call = self.calls.fetch_add(1, Ordering::SeqCst);
                if call < 2 {
                    return Err(crate::types::ComputerError::Policy(format!(
                        "transient error {call}"
                    )));
                }
                Ok(PolicyDecision::Done {
                    summary: "recovered".into(),
                })
            }
        }

        let runtime: Arc<dyn DesktopRuntime> = Arc::new(CounterFrameRuntime {
            captures: AtomicUsize::new(0),
        });
        let policy = Arc::new(FlakyPolicy {
            calls: AtomicUsize::new(0),
            saw_retry_hint: Mutex::new(false),
        });
        let config = SessionConfig::new("retry goal")
            .with_max_steps(10)
            .with_frame_interval_ms(1)
            .with_max_consecutive_policy_errors(3);
        let session = ComputerUseSession::with_goal(
            SessionId("sess-retry".into()),
            "retry goal",
            runtime,
            Arc::new(crate::perception::PassthroughPerceptionBackend::default()),
            policy.clone(),
            SessionCoordinator::new(),
            KillSwitch::new(),
        )
        .with_config(config);
        let snapshot = session.run().await;

        assert_eq!(snapshot.state, SessionState::Completed);
        assert_eq!(snapshot.detail.as_deref(), Some("recovered"));
        assert_eq!(policy.calls.load(Ordering::SeqCst), 3);
        assert_eq!(snapshot.metrics.policy_calls, 3);
        assert!(
            *policy.saw_retry_hint.lock().unwrap(),
            "retry hint reached the policy history"
        );
    }
}
