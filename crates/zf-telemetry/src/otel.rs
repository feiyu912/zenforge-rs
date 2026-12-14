//! OTel-compatible span projection and sinks.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{TraceError, TraceEvent, TraceSink};

/// Span status, mirroring the OTLP status choices.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SpanStatus {
    /// No explicit status.
    #[default]
    Unset,
    /// The operation succeeded.
    Ok,
    /// The operation failed.
    Error,
}

/// One OTLP-shaped span, using the standard camelCase field names.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OtelSpan {
    /// 32 lowercase hex characters (16 bytes).
    #[serde(rename = "traceId")]
    pub trace_id: String,
    /// 16 lowercase hex characters (8 bytes).
    #[serde(rename = "spanId")]
    pub span_id: String,
    /// Span name.
    pub name: String,
    /// Start time in Unix nanoseconds.
    #[serde(rename = "startTimeUnixNano")]
    pub start_unix_nano: i64,
    /// End time in Unix nanoseconds.
    #[serde(rename = "endTimeUnixNano")]
    pub end_unix_nano: i64,
    /// Span attributes.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attributes: BTreeMap<String, Value>,
    /// Span status.
    pub status: SpanStatus,
}

/// Projects a trace event into an instantaneous span.
///
/// IDs are derived from the run, sequence and event type with FNV-1a, so the
/// same event always yields the same span. Timestamps are treated as
/// instantaneous: start and end are both the event timestamp in nanoseconds.
pub fn span_from_event(event: &TraceEvent) -> OtelSpan {
    let timestamp_nanos = event.timestamp.saturating_mul(1_000_000);
    let name = if event.event_type.is_empty() {
        "zenforge.event".to_string()
    } else {
        format!("zenforge.{}", event.event_type)
    };

    let mut attributes = BTreeMap::new();
    attributes.insert(
        "zenforge.event.type".to_string(),
        Value::String(event.event_type.clone()),
    );
    if !event.run_id.is_empty() {
        attributes.insert(
            "zenforge.run_id".to_string(),
            Value::String(event.run_id.clone()),
        );
    }
    if event.seq > 0 {
        attributes.insert("zenforge.seq".to_string(), Value::from(event.seq));
    }
    if event.timestamp > 0 {
        attributes.insert(
            "zenforge.timestamp_unix_ms".to_string(),
            Value::from(event.timestamp),
        );
    }
    for (key, value) in &event.data {
        attributes.insert(format!("zenforge.data.{key}"), value.clone());
    }

    OtelSpan {
        trace_id: trace_id(&event.run_id),
        span_id: span_id(&event.run_id, event.seq, &event.event_type),
        name,
        start_unix_nano: timestamp_nanos,
        end_unix_nano: timestamp_nanos,
        attributes,
        status: SpanStatus::Unset,
    }
}

/// Wraps a batch of spans in the standard OTLP JSON envelope.
pub fn to_otlp_json(spans: &[OtelSpan]) -> Value {
    let encoded: Vec<Value> = spans.iter().map(span_to_otlp).collect();
    json!({
        "resourceSpans": [{
            "resource": {
                "attributes": [{
                    "key": "service.name",
                    "value": {"stringValue": "zenforge"}
                }]
            },
            "scopeSpans": [{
                "scope": {"name": "zf-telemetry"},
                "spans": encoded
            }]
        }]
    })
}

/// A sink that keeps spans in memory.
#[derive(Debug, Default)]
pub struct OtelSpanSink {
    spans: Mutex<Vec<OtelSpan>>,
}

impl OtelSpanSink {
    /// Builds an empty collector.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns a copy of every span, in emission order.
    pub fn spans(&self) -> Vec<OtelSpan> {
        self.spans
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl TraceSink for OtelSpanSink {
    fn emit(&self, event: &TraceEvent) -> std::result::Result<(), TraceError> {
        self.spans
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(span_from_event(event));
        Ok(())
    }
}

/// A sink that writes one OTLP-shaped span per JSONL line.
pub struct OtelJsonlSink {
    writer: Mutex<Box<dyn Write + Send>>,
}

impl OtelJsonlSink {
    /// Wraps any writer.
    pub fn new(writer: impl Write + Send + 'static) -> Self {
        Self {
            writer: Mutex::new(Box::new(writer)),
        }
    }

    /// Creates (or truncates) `path` and writes there.
    ///
    /// # Errors
    ///
    /// Returns the filesystem error when the file cannot be created.
    pub fn create(path: impl AsRef<Path>) -> io::Result<Self> {
        Ok(Self::new(std::fs::File::create(path)?))
    }

    /// Opens `path` in append mode.
    ///
    /// # Errors
    ///
    /// Returns the filesystem error when the file cannot be opened.
    pub fn append(path: impl AsRef<Path>) -> io::Result<Self> {
        Ok(Self::new(
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)?,
        ))
    }
}

impl TraceSink for OtelJsonlSink {
    fn emit(&self, event: &TraceEvent) -> std::result::Result<(), TraceError> {
        let line = serde_json::to_string(&span_from_event(event))?;
        let mut writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        writer.write_all(line.as_bytes())?;
        writer.write_all(b"\n")?;
        writer.flush()?;
        Ok(())
    }
}

fn span_to_otlp(span: &OtelSpan) -> Value {
    json!({
        "traceId": span.trace_id,
        "spanId": span.span_id,
        "name": span.name,
        "kind": "SPAN_KIND_INTERNAL",
        "startTimeUnixNano": span.start_unix_nano.to_string(),
        "endTimeUnixNano": span.end_unix_nano.to_string(),
        "attributes": span
            .attributes
            .iter()
            .map(|(key, value)| json!({"key": key, "value": any_value(value)}))
            .collect::<Vec<_>>(),
        "status": {"code": status_code(span.status)}
    })
}

fn status_code(status: SpanStatus) -> &'static str {
    match status {
        SpanStatus::Unset => "STATUS_CODE_UNSET",
        SpanStatus::Ok => "STATUS_CODE_OK",
        SpanStatus::Error => "STATUS_CODE_ERROR",
    }
}

fn any_value(value: &Value) -> Value {
    match value {
        Value::String(text) => json!({"stringValue": text}),
        Value::Bool(flag) => json!({"boolValue": flag}),
        Value::Number(number) => match number.as_i64() {
            Some(integer) => json!({"intValue": integer.to_string()}),
            None => json!({"doubleValue": number.as_f64().unwrap_or_default()}),
        },
        Value::Null => json!({"stringValue": ""}),
        Value::Array(items) => {
            json!({"arrayValue": {"values": items.iter().map(any_value).collect::<Vec<_>>()}})
        }
        Value::Object(_) => json!({"stringValue": value.to_string()}),
    }
}

fn trace_id(run_id: &str) -> String {
    let hash = nonzero(fnv1a64(run_id.as_bytes()));
    format!("{hash:016x}{hash:016x}")
}

fn span_id(run_id: &str, seq: u64, event_type: &str) -> String {
    let material = format!("{run_id}:{seq}:{event_type}");
    format!("{:016x}", nonzero(fnv1a64(material.as_bytes())))
}

fn nonzero(hash: u64) -> u64 {
    if hash == 0 { 1 } else { hash }
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event() -> TraceEvent {
        TraceEvent::new("tool_call", "run-1")
            .with_seq(3)
            .with_timestamp(1_700_000_000_000)
            .with_data("name", "read_file")
    }

    #[test]
    fn span_projection_is_deterministic_and_otel_shaped() {
        let first = span_from_event(&event());
        let second = span_from_event(&event());

        assert_eq!(first, second);
        assert_eq!(first.trace_id.len(), 32);
        assert_eq!(first.span_id.len(), 16);
        assert!(first.trace_id.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(first.span_id.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(first.name, "zenforge.tool_call");
        assert_eq!(first.start_unix_nano, 1_700_000_000_000 * 1_000_000);
        assert_eq!(first.start_unix_nano, first.end_unix_nano);
        assert_eq!(first.attributes["zenforge.event.type"], "tool_call");
        assert_eq!(first.attributes["zenforge.data.name"], "read_file");
        assert_eq!(first.status, SpanStatus::Unset);
    }

    #[test]
    fn different_events_get_different_span_ids() {
        let first = span_from_event(&event());
        let second = span_from_event(&event().with_seq(4));
        assert_ne!(first.span_id, second.span_id);
        assert_eq!(first.trace_id, second.trace_id);
    }

    #[test]
    fn empty_event_type_gets_the_generic_span_name() {
        let span = span_from_event(&TraceEvent::new("", "run-1"));
        assert_eq!(span.name, "zenforge.event");
    }

    #[test]
    fn otlp_envelope_uses_standard_field_names() {
        let span = span_from_event(&event());
        let envelope = to_otlp_json(&[span]);

        let encoded = &envelope["resourceSpans"][0]["scopeSpans"][0]["spans"][0];
        assert_eq!(encoded["traceId"].as_str().unwrap().len(), 32);
        assert_eq!(encoded["kind"], "SPAN_KIND_INTERNAL");
        assert_eq!(encoded["status"]["code"], "STATUS_CODE_UNSET");
        assert_eq!(
            encoded["startTimeUnixNano"],
            (1_700_000_000_000i64 * 1_000_000).to_string()
        );
        assert_eq!(
            envelope["resourceSpans"][0]["resource"]["attributes"][0]["key"],
            "service.name"
        );
    }

    #[test]
    fn span_sink_collects_one_span_per_event() {
        let sink = OtelSpanSink::new();
        sink.emit(&event()).unwrap();
        sink.emit(&event().with_seq(4)).unwrap();

        let spans = sink.spans();
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].name, "zenforge.tool_call");
        assert_ne!(spans[0].span_id, spans[1].span_id);
    }

    #[test]
    fn otel_jsonl_sink_writes_parseable_spans() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("spans.jsonl");
        let sink = OtelJsonlSink::create(&path).unwrap();
        sink.emit(&event()).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        let span: OtelSpan = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(span, span_from_event(&event()));
    }

    #[test]
    fn values_are_projected_into_otlp_any_values() {
        assert_eq!(any_value(&json!("x")), json!({"stringValue": "x"}));
        assert_eq!(any_value(&json!(7)), json!({"intValue": "7"}));
        assert_eq!(any_value(&json!(true)), json!({"boolValue": true}));
        assert_eq!(
            any_value(&json!(["a"])),
            json!({"arrayValue": {"values": [{"stringValue": "a"}]}})
        );
    }
}
