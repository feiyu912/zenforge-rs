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

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use crate::types::{ComputerError, CursorSample, Result, SessionId};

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
}
