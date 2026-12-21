//! Perception backend trait and implementations.
//!
//! A perception backend turns one captured [`FrameObservation`] into a
//! [`PerceptionSnapshot`] the policy layer can reason over: a short text
//! summary, structured UI elements, and optional free-form structured data.
//! [`PassthroughPerceptionBackend`] is a zero-VLM fallback for tests and
//! latency-sensitive runs; [`HttpVlmPerceptionBackend`] targets any
//! OpenAI-compatible vision chat-completions server.

use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::http_vlm::{VlmHttpConfig, build_client_for_endpoint, extract_json_object, post_chat};
use crate::types::{ComputerError, FrameObservation, Result};

/// One UI element surfaced by a perception backend.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PerceivedElement {
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub x: i32,
    #[serde(default)]
    pub y: i32,
    #[serde(default)]
    pub width: i32,
    #[serde(default)]
    pub height: i32,
}

/// Structured perception result for one frame.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PerceptionSnapshot {
    /// Monotonic frame sequence number.
    pub seq: u64,
    /// Capture timestamp in milliseconds since the Unix epoch.
    pub timestamp_ms: u64,
    pub width: u32,
    pub height: u32,
    /// Concise human/model-readable description of the screen.
    pub summary: String,
    /// Structured UI elements detected on screen.
    #[serde(default)]
    pub elements: Vec<PerceivedElement>,
    /// Optional backend-specific structured payload.
    #[serde(default)]
    pub structured: Option<Value>,
    /// Whether the captured frame differed from the previous frame.
    #[serde(default)]
    pub frame_changed: bool,
    /// Perception latency in milliseconds.
    pub latency_ms: u64,
}

/// Pluggable perception backend (medium-speed loop, perception stage).
#[async_trait]
pub trait PerceptionBackend: Send + Sync {
    /// Human-readable backend name.
    fn name(&self) -> &str;

    /// Perceives one captured frame in the context of `goal`.
    async fn observe(&self, frame: &FrameObservation, goal: &str) -> Result<PerceptionSnapshot>;
}

/// Zero-VLM perception: returns frame metadata and cursor summary directly.
pub struct PassthroughPerceptionBackend {
    name: String,
}

impl PassthroughPerceptionBackend {
    /// Creates a passthrough backend with the given name.
    pub fn new(name: impl Into<String>) -> Self {
        Self { name: name.into() }
    }
}

impl Default for PassthroughPerceptionBackend {
    fn default() -> Self {
        Self::new("passthrough")
    }
}

#[async_trait]
impl PerceptionBackend for PassthroughPerceptionBackend {
    fn name(&self) -> &str {
        &self.name
    }

    async fn observe(&self, frame: &FrameObservation, goal: &str) -> Result<PerceptionSnapshot> {
        let started = Instant::now();
        let summary = format!(
            "frame seq={} {}x{} cursor=({}, {}) button_down={} goal={}",
            frame.seq,
            frame.width,
            frame.height,
            frame.cursor.x,
            frame.cursor.y,
            frame.cursor.button_down,
            goal.trim()
        );
        let structured = json!({
            "cursor": {
                "x": frame.cursor.x,
                "y": frame.cursor.y,
                "button_down": frame.cursor.button_down,
            },
            "png_bytes": frame.png_bytes.len(),
        });
        Ok(PerceptionSnapshot {
            seq: frame.seq,
            timestamp_ms: frame.timestamp_ms,
            width: frame.width,
            height: frame.height,
            summary,
            elements: Vec::new(),
            structured: Some(structured),
            frame_changed: true,
            latency_ms: started.elapsed().as_millis() as u64,
        })
    }
}

/// OpenAI-compatible vision model perception backend.
pub struct HttpVlmPerceptionBackend {
    config: VlmHttpConfig,
    client: reqwest::Client,
}

impl HttpVlmPerceptionBackend {
    /// Creates an HTTP VLM perception backend.
    pub fn new(
        name: impl Into<String>,
        endpoint: impl Into<String>,
        model: impl Into<String>,
        timeout_ms: u64,
    ) -> Self {
        Self::from_config(VlmHttpConfig::new(name, endpoint, model, timeout_ms))
    }

    /// Creates a backend from a shared HTTP VLM configuration.
    pub fn from_config(config: VlmHttpConfig) -> Self {
        let client = build_client_for_endpoint(config.timeout_ms, &config.endpoint);
        Self { config, client }
    }

    /// Attaches a bearer API key.
    pub fn with_api_key(mut self, api_key: impl Into<String>) -> Self {
        self.config.api_key = Some(api_key.into());
        self
    }

    /// The configured endpoint URL.
    pub fn endpoint(&self) -> &str {
        &self.config.endpoint
    }

    /// The configured model name.
    pub fn model(&self) -> &str {
        &self.config.model
    }
}

const PERCEPTION_SYSTEM_PROMPT: &str = "You are the perception stage of a computer-use runtime. \
Inspect the screenshot and reply with exactly one JSON object, no prose, matching: \
{\"summary\": \"concise screen description\", \"elements\": [{\"role\": \"\", \"title\": \"\", \
\"value\": \"\", \"x\": 0, \"y\": 0, \"width\": 0, \"height\": 0}], \"structured\": {}}. \
List the actionable UI elements relevant to the goal with approximate pixel coordinates.";

#[async_trait]
impl PerceptionBackend for HttpVlmPerceptionBackend {
    fn name(&self) -> &str {
        &self.config.name
    }

    async fn observe(&self, frame: &FrameObservation, goal: &str) -> Result<PerceptionSnapshot> {
        let started = Instant::now();
        let user_text = format!(
            "Goal: {}\nFrame: {}x{} cursor=({}, {})\nDescribe what is on screen and list key elements as JSON.",
            goal.trim(),
            frame.width,
            frame.height,
            frame.cursor.x,
            frame.cursor.y
        );
        let content = post_chat(
            &self.client,
            &self.config.endpoint,
            self.config.api_key.as_deref(),
            &self.config.model,
            PERCEPTION_SYSTEM_PROMPT,
            &user_text,
            Some(&frame.png_bytes),
            self.config.max_tokens,
            false,
        )
        .await
        .map_err(ComputerError::Perception)?;

        let (summary, elements, structured) = parse_perception_content(&content);
        Ok(PerceptionSnapshot {
            seq: frame.seq,
            timestamp_ms: frame.timestamp_ms,
            width: frame.width,
            height: frame.height,
            summary,
            elements,
            structured,
            frame_changed: true,
            latency_ms: started.elapsed().as_millis() as u64,
        })
    }
}

#[derive(Debug, Deserialize)]
struct PerceptionWire {
    #[serde(default)]
    summary: String,
    #[serde(default)]
    elements: Vec<PerceivedElement>,
    #[serde(default)]
    structured: Option<Value>,
}

fn parse_perception_content(content: &str) -> (String, Vec<PerceivedElement>, Option<Value>) {
    let trimmed = content.trim();
    if let Some(json_text) = extract_json_object(trimmed)
        && let Ok(wire) = serde_json::from_str::<PerceptionWire>(json_text)
    {
        let summary = if wire.summary.trim().is_empty() {
            trimmed.to_string()
        } else {
            wire.summary
        };
        return (summary, wire.elements, wire.structured);
    }
    (trimmed.to_string(), Vec::new(), None)
}

/// Convenience shared handle for a perception backend.
pub type SharedPerceptionBackend = Arc<dyn PerceptionBackend>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::DesktopRuntime;

    #[test]
    fn parses_json_perception_and_falls_back_to_plain_text() {
        let json = r#"```json
{"summary":"A settings dialog","elements":[{"role":"AXButton","title":"Close","x":10,"y":20}],"structured":{"dark":true}}
```"#;
        let (summary, elements, structured) = parse_perception_content(json);
        assert_eq!(summary, "A settings dialog");
        assert_eq!(elements.len(), 1);
        assert_eq!(elements[0].title, "Close");
        assert_eq!(structured.unwrap()["dark"], json!(true));

        let (summary, elements, structured) = parse_perception_content("plain screen text");
        assert_eq!(summary, "plain screen text");
        assert!(elements.is_empty());
        assert!(structured.is_none());
    }

    #[tokio::test]
    async fn passthrough_reports_metadata_and_goal() {
        let runtime = crate::runtime::FakeDesktopRuntime::new().with_cursor(12, 34);
        let frame = runtime.observe(4).await.unwrap();
        let backend = PassthroughPerceptionBackend::default();
        assert_eq!(backend.name(), "passthrough");
        let snapshot = backend.observe(&frame, "open settings").await.unwrap();
        assert_eq!(snapshot.seq, 4);
        assert_eq!(snapshot.width, 1280);
        assert!(snapshot.summary.contains("open settings"));
        assert!(snapshot.structured.is_some());
    }
}
