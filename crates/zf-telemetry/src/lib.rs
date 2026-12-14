//! Trace sinks and the deterministic session recorder (Wave 2C port of
//! `zenforge/trace` and `zenforge/recorder`).
//!
//! Two layers compose:
//!
//! - [`TraceSink`] is where a [`TraceEvent`] goes: an in-memory buffer, a
//!   JSONL file, stdout, an OTel span collector, or a wrapper that redacts
//!   credentials ([`RedactingSink`]) or adds static fields
//!   ([`WithFieldsSink`]).
//! - [`SessionRecorder`] assigns every event a deterministic sequence number
//!   and timestamp from an injectable [`Clock`], then forwards it to the
//!   sink. The same run and clock always produce the same trace.
//!
//! [`OtelSpan`] mirrors the OTLP span field names and [`to_otlp_json`] wraps
//! a batch in the standard `resourceSpans` envelope, so a collector can
//! consume the output without an SDK dependency.

mod otel;
mod recorder;
mod sink;

pub use otel::{OtelJsonlSink, OtelSpan, OtelSpanSink, span_from_event, to_otlp_json};
pub use recorder::{Clock, FixedClock, SessionRecorder, SystemClock};
pub use sink::{DiscardSink, JsonlSink, MemorySink, RedactingSink, WithFieldsSink};

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use thiserror::Error;

/// One trace event. Field names match the Go recorder's JSON wire shape.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TraceEvent {
    /// Event kind, for example `tool_call`.
    #[serde(rename = "type")]
    pub event_type: String,
    /// Run that produced the event.
    #[serde(rename = "runId")]
    pub run_id: String,
    /// Monotonic sequence number within the run.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub seq: u64,
    /// Unix timestamp in milliseconds.
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub timestamp: i64,
    /// Structured payload.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub data: Map<String, Value>,
}

impl TraceEvent {
    /// Builds an event without a sequence number or timestamp.
    pub fn new(event_type: impl Into<String>, run_id: impl Into<String>) -> Self {
        Self {
            event_type: event_type.into(),
            run_id: run_id.into(),
            seq: 0,
            timestamp: 0,
            data: Map::new(),
        }
    }

    /// Sets the sequence number.
    pub fn with_seq(mut self, seq: u64) -> Self {
        self.seq = seq;
        self
    }

    /// Sets the Unix-millisecond timestamp.
    pub fn with_timestamp(mut self, timestamp: i64) -> Self {
        self.timestamp = timestamp;
        self
    }

    /// Inserts one payload field.
    pub fn with_data(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.data.insert(key.into(), value.into());
        self
    }

    /// Replaces the payload.
    pub fn with_fields(mut self, data: Map<String, Value>) -> Self {
        self.data = data;
        self
    }
}

/// A destination for trace events.
///
/// Implementations must be safe to share across tasks; emitters are called
/// sequentially by a recorder and must preserve that order.
pub trait TraceSink: Send + Sync {
    /// Delivers one event.
    ///
    /// # Errors
    ///
    /// Returns [`TraceError`] when the event cannot be written. A recorder
    /// propagates the error to its caller.
    fn emit(&self, event: &TraceEvent) -> std::result::Result<(), TraceError>;
}

impl<T: TraceSink + ?Sized> TraceSink for Arc<T> {
    fn emit(&self, event: &TraceEvent) -> std::result::Result<(), TraceError> {
        (**self).emit(event)
    }
}

impl<T: TraceSink + ?Sized> TraceSink for &T {
    fn emit(&self, event: &TraceEvent) -> std::result::Result<(), TraceError> {
        (**self).emit(event)
    }
}

/// Failures raised while writing a trace event.
#[derive(Debug, Error)]
pub enum TraceError {
    /// The underlying writer failed.
    #[error("trace io error: {0}")]
    Io(#[from] std::io::Error),
    /// The event could not be encoded as JSON.
    #[error("trace serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

fn is_zero_i64(value: &i64) -> bool {
    *value == 0
}
