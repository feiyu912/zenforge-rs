//! Deterministic sequencing and timestamps for a session trace.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

use serde_json::{Map, Value};

use crate::{TraceError, TraceEvent, TraceSink};

/// The time source a recorder stamps events with.
pub trait Clock: Send + Sync {
    /// Current Unix time in milliseconds.
    fn now_unix_ms(&self) -> i64;
}

/// The wall clock.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_unix_ms(&self) -> i64 {
        chrono::Utc::now().timestamp_millis()
    }
}

/// A clock with a fixed or stepping value, for reproducible traces.
#[derive(Debug)]
pub struct FixedClock {
    millis: AtomicI64,
    step: i64,
}

impl FixedClock {
    /// Always reports `millis`.
    pub fn new(millis: i64) -> Self {
        Self {
            millis: AtomicI64::new(millis),
            step: 0,
        }
    }

    /// Reports `start` on the first call and advances by `step` each call.
    pub fn stepping(start: i64, step: i64) -> Self {
        Self {
            millis: AtomicI64::new(start),
            step,
        }
    }

    /// Replaces the next reported value.
    pub fn set(&self, millis: i64) {
        self.millis.store(millis, Ordering::SeqCst);
    }
}

impl Clock for FixedClock {
    fn now_unix_ms(&self) -> i64 {
        self.millis.fetch_add(self.step, Ordering::SeqCst)
    }
}

/// Assigns deterministic sequence numbers and timestamps to trace events.
///
/// The recorder is the only component that writes a sequence number, so a
/// single run emits `start_seq`, `start_seq + 1`, ... in call order. With a
/// [`FixedClock`] the whole trace is reproducible.
pub struct SessionRecorder {
    run_id: String,
    sink: Arc<dyn TraceSink>,
    clock: Arc<dyn Clock>,
    next_seq: AtomicU64,
}

impl SessionRecorder {
    /// Builds a recorder using the wall clock.
    pub fn new(run_id: impl Into<String>, sink: Arc<dyn TraceSink>) -> Self {
        Self::with_clock(run_id, sink, Arc::new(SystemClock))
    }

    /// Builds a recorder using `clock`.
    pub fn with_clock(
        run_id: impl Into<String>,
        sink: Arc<dyn TraceSink>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            run_id: run_id.into(),
            sink,
            clock,
            next_seq: AtomicU64::new(0),
        }
    }

    /// Starts numbering at `seq` instead of zero.
    pub fn with_start_seq(self, seq: u64) -> Self {
        self.next_seq.store(seq, Ordering::SeqCst);
        self
    }

    /// The run this recorder stamps.
    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    /// The next sequence number to be assigned.
    pub fn next_seq(&self) -> u64 {
        self.next_seq.load(Ordering::SeqCst)
    }

    /// Records one event and forwards it to the sink.
    ///
    /// # Errors
    ///
    /// Returns the sink's error; the sequence number is still consumed, so a
    /// retry never reuses it.
    pub fn record(
        &self,
        event_type: impl Into<String>,
        data: Map<String, Value>,
    ) -> std::result::Result<TraceEvent, TraceError> {
        let event = TraceEvent {
            event_type: event_type.into(),
            run_id: self.run_id.clone(),
            seq: self.next_seq.fetch_add(1, Ordering::SeqCst),
            timestamp: self.clock.now_unix_ms(),
            data,
        };
        self.sink.emit(&event)?;
        Ok(event)
    }

    /// Records an event with no payload.
    ///
    /// # Errors
    ///
    /// Returns the sink's error.
    pub fn record_event(
        &self,
        event_type: impl Into<String>,
    ) -> std::result::Result<TraceEvent, TraceError> {
        self.record(event_type, Map::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MemorySink, RedactingSink, TraceError};

    fn data(key: &str, value: Value) -> Map<String, Value> {
        Map::from_iter([(key.to_string(), value)])
    }

    #[test]
    fn sequence_and_timestamps_are_deterministic() {
        let sink = Arc::new(MemorySink::new());
        let clock = Arc::new(FixedClock::stepping(1_000, 10));
        let recorder = SessionRecorder::with_clock("run-1", sink.clone(), clock).with_start_seq(5);

        let first = recorder
            .record("model_request", data("step", Value::from(1)))
            .unwrap();
        let second = recorder.record_event("tool_call").unwrap();

        assert_eq!(first.seq, 5);
        assert_eq!(first.timestamp, 1_000);
        assert_eq!(second.seq, 6);
        assert_eq!(second.timestamp, 1_010);
        assert_eq!(recorder.next_seq(), 7);
        assert_eq!(recorder.run_id(), "run-1");
        assert_eq!(sink.events(), vec![first, second]);
    }

    #[test]
    fn a_fixed_clock_keeps_one_timestamp() {
        let sink = Arc::new(MemorySink::new());
        let clock = Arc::new(FixedClock::new(42));
        let recorder = SessionRecorder::with_clock("run-1", sink, clock);
        assert_eq!(recorder.record_event("a").unwrap().timestamp, 42);
        assert_eq!(recorder.record_event("b").unwrap().timestamp, 42);
    }

    struct FailingSink;

    impl TraceSink for FailingSink {
        fn emit(&self, _event: &TraceEvent) -> std::result::Result<(), TraceError> {
            Err(TraceError::Io(std::io::Error::other("disk full")))
        }
    }

    #[test]
    fn sink_failures_propagate_and_consume_the_sequence() {
        let recorder = SessionRecorder::with_clock(
            "run-1",
            Arc::new(FailingSink),
            Arc::new(FixedClock::new(1)),
        );
        let error = recorder.record_event("boom").unwrap_err();
        assert!(error.to_string().contains("disk full"), "{error}");
        assert_eq!(recorder.next_seq(), 1);
    }

    #[test]
    fn redaction_composes_with_the_recorder() {
        let inner = Arc::new(MemorySink::new());
        let sink = Arc::new(RedactingSink::new(inner.clone()));
        let recorder = SessionRecorder::with_clock("run-1", sink, Arc::new(FixedClock::new(1)));

        recorder
            .record(
                "model_response",
                data(
                    "apiKey",
                    Value::String("sk-proj-abcdefghijklmnopqrstuvwxyz0123456789".into()),
                ),
            )
            .unwrap();

        let events = inner.events();
        assert_eq!(events[0].data["apiKey"], "[REDACTED]");
    }
}
