//! Concrete trace sinks and composable wrappers.

use std::io::{self, Write};
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use serde_json::{Map, Value};
use zf_redact::Redactor;

use crate::{TraceError, TraceEvent, TraceSink};

/// A sink that silently drops every event.
#[derive(Debug, Clone, Copy, Default)]
pub struct DiscardSink;

impl TraceSink for DiscardSink {
    fn emit(&self, _event: &TraceEvent) -> std::result::Result<(), TraceError> {
        Ok(())
    }
}

/// An in-memory sink, primarily for tests and short-lived sessions.
#[derive(Debug, Default)]
pub struct MemorySink {
    events: Mutex<Vec<TraceEvent>>,
}

impl MemorySink {
    /// Builds an empty sink.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns a copy of every recorded event, in emission order.
    pub fn events(&self) -> Vec<TraceEvent> {
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Number of recorded events.
    pub fn len(&self) -> usize {
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// Reports whether no event has been recorded.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl TraceSink for MemorySink {
    fn emit(&self, event: &TraceEvent) -> std::result::Result<(), TraceError> {
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(event.clone());
        Ok(())
    }
}

/// A sink that writes one JSON object per line (JSONL).
pub struct JsonlSink {
    writer: Mutex<Box<dyn Write + Send>>,
}

impl JsonlSink {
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

    /// Writes to the process's standard output.
    pub fn stdout() -> Self {
        Self::new(io::stdout())
    }
}

impl TraceSink for JsonlSink {
    fn emit(&self, event: &TraceEvent) -> std::result::Result<(), TraceError> {
        let line = serde_json::to_string(event)?;
        let mut writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        writer.write_all(line.as_bytes())?;
        writer.write_all(b"\n")?;
        writer.flush()?;
        Ok(())
    }
}

/// A sink wrapper that redacts credentials before forwarding.
pub struct RedactingSink<S> {
    inner: S,
    redactor: Redactor,
}

impl<S> RedactingSink<S> {
    /// Wraps `inner` with the default redactor.
    pub fn new(inner: S) -> Self {
        Self {
            inner,
            redactor: Redactor::new(),
        }
    }

    /// Wraps `inner` with a custom redactor.
    pub fn with_redactor(inner: S, redactor: Redactor) -> Self {
        Self { inner, redactor }
    }
}

impl<S: TraceSink> TraceSink for RedactingSink<S> {
    fn emit(&self, event: &TraceEvent) -> std::result::Result<(), TraceError> {
        let mut redacted = event.clone();
        let value = self
            .redactor
            .redact_json(&Value::Object(std::mem::take(&mut redacted.data)));
        if let Value::Object(map) = value {
            redacted.data = map;
        }
        self.inner.emit(&redacted)
    }
}

/// A sink wrapper that adds static fields to every event.
pub struct WithFieldsSink<S> {
    inner: S,
    fields: Map<String, Value>,
}

impl<S> WithFieldsSink<S> {
    /// Wraps `inner`, merging `fields` into each event's payload.
    pub fn new(inner: S, fields: Map<String, Value>) -> Self {
        Self { inner, fields }
    }
}

impl<S: TraceSink> TraceSink for WithFieldsSink<S> {
    fn emit(&self, event: &TraceEvent) -> std::result::Result<(), TraceError> {
        let mut enriched = event.clone();
        for (key, value) in &self.fields {
            enriched.data.insert(key.clone(), value.clone());
        }
        self.inner.emit(&enriched)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event() -> TraceEvent {
        TraceEvent::new("tool_call", "run-1")
            .with_seq(2)
            .with_timestamp(1_000)
            .with_data("name", "read_file")
    }

    #[test]
    fn memory_sink_keeps_emission_order() {
        let sink = MemorySink::new();
        assert!(sink.is_empty());
        sink.emit(&event()).unwrap();
        sink.emit(&TraceEvent::new("tool_result", "run-1").with_seq(3))
            .unwrap();

        let events = sink.events();
        assert_eq!(sink.len(), 2);
        assert_eq!(events[0], event());
        assert_eq!(events[1].seq, 3);
    }

    #[test]
    fn jsonl_sink_writes_one_object_per_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trace.jsonl");
        let sink = JsonlSink::create(&path).unwrap();
        sink.emit(&event()).unwrap();
        sink.emit(&TraceEvent::new("run_done", "run-1").with_seq(3))
            .unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 2);
        let first: TraceEvent = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        assert_eq!(first, event());
        assert!(text.contains("\"type\":\"tool_call\""));
        assert!(text.contains("\"runId\":\"run-1\""));
    }

    #[test]
    fn redacting_sink_removes_credentials_recursively() {
        let sink = MemorySink::new();
        let redacting = RedactingSink::new(&sink);
        let mut data = Map::new();
        data.insert(
            "message".into(),
            Value::String("used sk-proj-abcdefghijklmnopqrstuvwxyz0123456789".into()),
        );
        data.insert(
            "nested".into(),
            serde_json::json!({"password": "hunter2", "items": ["ghp_abcdefghijklmnopqrstuvwxyz0123456789"]}),
        );
        redacting
            .emit(&TraceEvent::new("model_response", "run-1").with_fields(data))
            .unwrap();

        let recorded = &sink.events()[0];
        let text = serde_json::to_string(&recorded.data).unwrap();
        assert!(!text.contains("sk-proj-"), "{text}");
        assert!(!text.contains("hunter2"), "{text}");
        assert!(!text.contains("ghp_"), "{text}");
        assert!(text.contains("[REDACTED]"), "{text}");
    }

    #[test]
    fn with_fields_sink_enriches_without_mutating_the_caller_event() {
        let sink = MemorySink::new();
        let fields = Map::from_iter([("service".to_string(), Value::String("zf".into()))]);
        let enriched = WithFieldsSink::new(&sink, fields);

        let original = event();
        enriched.emit(&original).unwrap();

        assert!(original.data.get("service").is_none());
        assert_eq!(sink.events()[0].data["service"], "zf");
        assert_eq!(sink.events()[0].data["name"], "read_file");
    }

    #[test]
    fn discard_sink_accepts_everything() {
        DiscardSink.emit(&event()).unwrap();
    }
}
