//! Shared screen capture stream with monotonic sequencing, fast frame
//! hashing, change detection and stale-frame accounting.
//!
//! The stream wraps any [`DesktopRuntime`] so perception backends and the
//! policy loop see the same ordered frames and can cheaply skip unchanged
//! screens without re-sending identical pixels to a VLM.

use std::sync::{Arc, Mutex, PoisonError};

use crate::runtime::DesktopRuntime;
use crate::types::{FrameObservation, Result};

/// A captured frame plus the stream's change-detection metadata.
#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub observation: FrameObservation,
    /// FNV-1a hash over sampled frame bytes.
    pub frame_hash: u64,
    /// Whether the frame differs from the previous captured frame.
    pub changed: bool,
    /// Consecutive unchanged frames seen so far (0 after a change).
    pub unchanged_streak: u32,
    /// Total unchanged frames counted as stale/dropped by this stream.
    pub stale_dropped_total: u64,
}

struct StreamState {
    next_seq: u64,
    last_hash: Option<u64>,
    unchanged_streak: u32,
    stale_frames_dropped: u64,
}

/// Ordered screen-capture stream over one [`DesktopRuntime`].
///
/// `next_frame` assigns monotonic sequence numbers, hashes the PNG bytes with
/// FNV-1a over a bounded sample, and reports whether the screen changed.
/// Identical frames increment `unchanged_streak` and the dropped-frame counter
/// so the session can apply its `max_stale_ms` budget.
pub struct ScreenCaptureStream {
    runtime: Arc<dyn DesktopRuntime>,
    state: Mutex<StreamState>,
}

impl ScreenCaptureStream {
    /// Creates a stream that has not captured a frame yet.
    pub fn new(runtime: Arc<dyn DesktopRuntime>) -> Self {
        Self {
            runtime,
            state: Mutex::new(StreamState {
                next_seq: 0,
                last_hash: None,
                unchanged_streak: 0,
                stale_frames_dropped: 0,
            }),
        }
    }

    /// Captures the next frame with a fresh monotonic sequence number.
    pub async fn next_frame(&self) -> Result<CapturedFrame> {
        let seq = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let seq = state.next_seq;
            state.next_seq += 1;
            seq
        };
        let observation = self.runtime.observe(seq).await?;
        let frame_hash = fast_frame_hash(&observation.png_bytes);
        let (changed, unchanged_streak, stale_frames_dropped) = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if state.last_hash == Some(frame_hash) {
                state.unchanged_streak = state.unchanged_streak.saturating_add(1);
                state.stale_frames_dropped = state.stale_frames_dropped.saturating_add(1);
                (false, state.unchanged_streak, state.stale_frames_dropped)
            } else {
                state.last_hash = Some(frame_hash);
                state.unchanged_streak = 0;
                (true, 0, state.stale_frames_dropped)
            }
        };
        Ok(CapturedFrame {
            observation,
            frame_hash,
            changed,
            unchanged_streak,
            stale_dropped_total: stale_frames_dropped,
        })
    }

    /// Sequence number the next capture will receive.
    pub fn next_seq(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .next_seq
    }

    /// Total unchanged frames counted as stale/dropped.
    pub fn stale_frames_dropped(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .stale_frames_dropped
    }

    /// Current consecutive unchanged-frame streak.
    pub fn unchanged_streak(&self) -> u32 {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .unchanged_streak
    }
}

/// Fast 64-bit FNV-1a hash over at most ~4096 evenly sampled bytes.
///
/// Sampling bounds cost for large Retina PNGs while staying sensitive to local
/// UI changes; the hash is only used for change detection, never integrity.
pub fn fast_frame_hash(bytes: &[u8]) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
    const MAX_SAMPLES: usize = 4096;
    let mut hash = FNV_OFFSET;
    if bytes.is_empty() {
        return hash;
    }
    let step = (bytes.len() / MAX_SAMPLES).max(1);
    let mut index = 0;
    while index < bytes.len() {
        hash ^= bytes[index] as u64;
        hash = hash.wrapping_mul(FNV_PRIME);
        index += step;
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::FakeDesktopRuntime;

    #[test]
    fn fast_hash_is_deterministic_and_sensitive() {
        let a = fast_frame_hash(b"hello world");
        assert_eq!(a, fast_frame_hash(b"hello world"));
        assert_ne!(a, fast_frame_hash(b"hello worle"));
        assert_eq!(fast_frame_hash(&[]), 0xcbf2_9ce4_8422_2325);
        // Large inputs still hash quickly and deterministically.
        let big = vec![7u8; 1_000_000];
        assert_eq!(fast_frame_hash(&big), fast_frame_hash(&big));
    }

    #[tokio::test]
    async fn stream_assigns_monotonic_seq_and_tracks_unchanged_frames() {
        let runtime = Arc::new(FakeDesktopRuntime::new());
        let stream = ScreenCaptureStream::new(runtime);
        let first = stream.next_frame().await.unwrap();
        assert_eq!(first.observation.seq, 0);
        assert!(first.changed);
        assert_eq!(first.unchanged_streak, 0);
        assert_eq!(first.stale_dropped_total, 0);

        // Fake runtime returns identical bytes, so subsequent frames are unchanged.
        let second = stream.next_frame().await.unwrap();
        assert_eq!(second.observation.seq, 1);
        assert!(!second.changed);
        assert_eq!(second.unchanged_streak, 1);
        assert_eq!(second.stale_dropped_total, 1);

        let third = stream.next_frame().await.unwrap();
        assert_eq!(third.observation.seq, 2);
        assert!(!third.changed);
        assert_eq!(third.unchanged_streak, 2);
        assert_eq!(stream.stale_frames_dropped(), 2);
        assert_eq!(stream.unchanged_streak(), 2);
        assert_eq!(stream.next_seq(), 3);
    }

    #[tokio::test]
    async fn stream_propagates_observation_errors() {
        let runtime = Arc::new(FakeDesktopRuntime::new());
        runtime.fail_observations("capture permission denied");
        let stream = ScreenCaptureStream::new(runtime);
        let error = stream.next_frame().await.unwrap_err();
        assert!(error.to_string().contains("capture permission denied"));
    }
}
