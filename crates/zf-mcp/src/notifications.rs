//! Server→client notifications and the progress sink.
//!
//! MCP has two directions that are not request/response:
//!
//! * **notifications** are one-way frames. The list-changed trio says a
//!   surface changed; `resources/updated` says one subscribed resource
//!   changed; `notifications/progress` advances a request the client tagged
//!   with `_meta.progressToken`.
//! * the **progress sink** is the in-process hook a handler writes progress
//!   through. A [`NotificationSink`] is any "write one encoded frame" closure;
//!   [`ProgressReporter`] wraps one plus the request's token so a handler
//!   emits spec-shaped progress without ever touching JSON itself.
//!
//! Refusing to send a notification the server never advertised is deliberate:
//! the initialize capability block is a promise, and a `list_changed` after
//! `listChanged: false` would make the client's cache look wrong. The
//! [`Server`](crate::Server) methods therefore return an error rather than
//! silently dropping a frame, so a caller learns at the call site.

use std::fmt;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::jsonrpc::Notification;

/// `notifications/progress`.
pub const METHOD_PROGRESS: &str = "notifications/progress";
/// `notifications/tools/list_changed`.
pub const METHOD_TOOLS_LIST_CHANGED: &str = "notifications/tools/list_changed";
/// `notifications/resources/list_changed`.
pub const METHOD_RESOURCES_LIST_CHANGED: &str = "notifications/resources/list_changed";
/// `notifications/prompts/list_changed`.
pub const METHOD_PROMPTS_LIST_CHANGED: &str = "notifications/prompts/list_changed";
/// `notifications/resources/updated`.
pub const METHOD_RESOURCE_UPDATED: &str = "notifications/resources/updated";

/// Receives one already-encoded notification frame and writes it to the peer.
///
/// A caller that owns the transport installs one so the server can push frames
/// between responses. An error means the write failed; for a one-way
/// notification there is nobody to tell, so the server drops it and lets the
/// next response report a broken transport.
pub type NotificationSink = Arc<dyn Fn(String) -> crate::Result<()> + Send + Sync>;

/// Emits `notifications/progress` for one in-flight request.
///
/// A handler calls [`ProgressReporter::report`] as it works. When the client
/// sent no `progressToken`, or the transport offered no sink, this is a no-op
/// reporter, so the handler never checks whether progress was requested.
#[derive(Clone)]
pub struct ProgressReporter {
    token: Option<Value>,
    sink: Option<NotificationSink>,
}

impl fmt::Debug for ProgressReporter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProgressReporter")
            .field("token", &self.token)
            .field("enabled", &self.sink.is_some())
            .finish()
    }
}

impl ProgressReporter {
    /// A reporter that emits nothing, for a request without a token or sink.
    pub fn disabled() -> Self {
        Self {
            token: None,
            sink: None,
        }
    }

    /// A reporter bound to `token` (the request's `_meta.progressToken`) and
    /// `sink` (the transport's writer).
    pub fn new(token: Value, sink: NotificationSink) -> Self {
        Self {
            token: Some(token),
            sink: Some(sink),
        }
    }

    /// Whether reports go anywhere.
    pub fn is_enabled(&self) -> bool {
        self.sink.is_some() && self.token.is_some()
    }

    /// Reports `progress` with an optional human-readable `message`.
    ///
    /// A non-finite `progress` (NaN, ±Infinity) is dropped rather than
    /// clamped: JSON cannot carry it, and a clamped value would tell the
    /// client a number the handler never meant. The frame is encoded whole
    /// before the sink sees it, so a bad report never leaves a partial line.
    pub fn report(&self, progress: f64, message: impl Into<String>) {
        let (Some(token), Some(sink)) = (&self.token, &self.sink) else {
            return;
        };
        if !progress.is_finite() {
            return;
        }
        let message = message.into();
        let mut params = serde_json::Map::new();
        params.insert("progressToken".to_owned(), token.clone());
        params.insert("progress".to_owned(), json!(progress));
        if !message.is_empty() {
            params.insert("message".to_owned(), json!(message));
        }
        let notification = Notification::new(METHOD_PROGRESS, Some(Value::Object(params)));
        if let Ok(frame) = serde_json::to_string(&notification) {
            let _ = sink(frame);
        }
    }
}

/// Builds the frame for `notifications/resources/updated` naming `uri`.
pub fn resource_updated(uri: impl Into<String>) -> Notification {
    Notification::new(METHOD_RESOURCE_UPDATED, Some(json!({ "uri": uri.into() })))
}

/// Builds the frame for one of the `list_changed` methods (no params).
pub fn list_changed(method: &str) -> Notification {
    Notification::new(method, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn recording_sink() -> (NotificationSink, Arc<Mutex<Vec<String>>>) {
        let frames = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&frames);
        let sink: NotificationSink = Arc::new(move |frame| {
            captured.lock().unwrap().push(frame);
            Ok(())
        });
        (sink, frames)
    }

    #[test]
    fn progress_reports_echo_the_token_verbatim() {
        let (sink, frames) = recording_sink();
        let reporter = ProgressReporter::new(json!("tok-1"), sink);
        reporter.report(1.0, "reading");
        reporter.report(2.0, String::new());

        let captured = frames.lock().unwrap();
        assert_eq!(captured.len(), 2);

        let first: Value = serde_json::from_str(&captured[0]).unwrap();
        assert_eq!(first["jsonrpc"], "2.0");
        assert_eq!(first["method"], METHOD_PROGRESS);
        assert_eq!(first["params"]["progressToken"], "tok-1");
        assert_eq!(first["params"]["progress"], 1.0);
        assert_eq!(first["params"]["message"], "reading");

        let second: Value = serde_json::from_str(&captured[1]).unwrap();
        assert!(second["params"].get("message").is_none(), "{second}");
    }

    #[test]
    fn numeric_token_keeps_its_type() {
        let (sink, frames) = recording_sink();
        ProgressReporter::new(json!(42), sink).report(0.5, "half");
        let frame: Value = serde_json::from_str(&frames.lock().unwrap()[0]).unwrap();
        assert_eq!(frame["params"]["progressToken"], 42);
        assert!(frame["params"]["progressToken"].is_number());
    }

    #[test]
    fn non_finite_progress_is_dropped() {
        let (sink, frames) = recording_sink();
        let reporter = ProgressReporter::new(json!("t"), sink);
        reporter.report(f64::NAN, "nan");
        reporter.report(f64::INFINITY, "inf");
        assert!(frames.lock().unwrap().is_empty());
    }

    #[test]
    fn disabled_reporter_is_a_noop() {
        let reporter = ProgressReporter::disabled();
        assert!(!reporter.is_enabled());
        // Must not panic even though there is no sink.
        reporter.report(1.0, "ignored");
    }

    #[test]
    fn resource_updated_and_list_changed_build_expected_frames() {
        let updated = resource_updated("zenforge://runs/run_1");
        let value = serde_json::to_value(&updated).unwrap();
        assert_eq!(value["method"], METHOD_RESOURCE_UPDATED);
        assert_eq!(value["params"]["uri"], "zenforge://runs/run_1");

        let changed = list_changed(METHOD_TOOLS_LIST_CHANGED);
        let value = serde_json::to_value(&changed).unwrap();
        assert_eq!(value["method"], METHOD_TOOLS_LIST_CHANGED);
        assert!(value.get("params").is_none());
    }
}
