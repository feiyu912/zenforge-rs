pub mod cache_router;
pub mod fake;
pub mod provider;
pub mod retry;
pub mod routing;
pub mod sse;
pub mod swappable;

pub use cache_router::{
    CacheAwareModelClient, CacheAwareRouter, CacheEndpointConfig, CacheRouterStats, DispatchGuard,
};
pub use fake::FakeModel;
pub use provider::{AnthropicClient, OpenAiClient};
pub use retry::retry_async;
pub use routing::{
    RouteContext, RoutedModelClient, RoutingModelClient, RoutingPolicy, TaskRoutingPolicy,
};
pub use sse::SseParser;
pub use swappable::SwappableModelClient;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use zf_core::{Message, Result, TokenUsage, ToolCall, ToolSpec};

/// How much hidden reasoning a provider should spend on a request.
///
/// `Off` disables reasoning entirely and omits it from the wire body, just
/// like `Auto` leaves the provider's default in place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    Off,
    #[default]
    Auto,
    Low,
    Medium,
    High,
    XHigh,
    Max,
}

impl ReasoningEffort {
    /// Every canonical effort level, ordered from least to most reasoning.
    pub const ALL: [Self; 7] = [
        Self::Off,
        Self::Auto,
        Self::Low,
        Self::Medium,
        Self::High,
        Self::XHigh,
        Self::Max,
    ];

    /// Parses a case-insensitive effort spelling; `None` for unknown values.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "disabled" => Some(Self::Off),
            "auto" => Some(Self::Auto),
            "low" => Some(Self::Low),
            "medium" | "med" => Some(Self::Medium),
            "high" => Some(Self::High),
            "xhigh" | "x_high" | "extra_high" | "extrahigh" | "extra-high" => Some(Self::XHigh),
            "max" | "maximum" => Some(Self::Max),
            _ => None,
        }
    }

    /// Canonical wire/storage spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Auto => "auto",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::XHigh => "xhigh",
            Self::Max => "max",
        }
    }

    /// OpenAI `reasoning_effort` string, or `None` when the field must be
    /// omitted (`Off` and [`Self::Auto`]).
    pub fn openai_value(self) -> Option<&'static str> {
        match self {
            Self::Off | Self::Auto => None,
            Self::Low => Some("low"),
            Self::Medium => Some("medium"),
            Self::High => Some("high"),
            Self::XHigh => Some("xhigh"),
            Self::Max => Some("max"),
        }
    }

    /// Anthropic `thinking.budget_tokens`, or `None` when thinking is omitted
    /// (`Off` and [`Self::Auto`]).
    pub fn anthropic_budget(self) -> Option<u32> {
        match self {
            Self::Off | Self::Auto => None,
            Self::Low => Some(1024),
            Self::Medium => Some(4096),
            Self::High => Some(16384),
            Self::XHigh => Some(32768),
            Self::Max => Some(65536),
        }
    }
}

impl std::str::FromStr for ReasoningEffort {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        Self::parse(s).ok_or_else(|| format!("unknown reasoning effort: {s}"))
    }
}

/// One model call: the conversation so far plus the optional protocol
/// extensions a provider may honour.
///
/// `tools` stays empty and `max_tokens` unset unless the caller opts in, so
/// existing plain-text runs send exactly the body they used to.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CompletionRequest {
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
    pub max_tokens: Option<u32>,
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Byte length of the cacheable static prompt prefix, when the caller
    /// knows it. Providers that support prompt caching use it to place a
    /// cache breakpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_prefix_bytes: Option<usize>,
    /// Opaque cache-key hint for providers that key cached prefixes by id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_cache_key: Option<String>,
}

impl CompletionRequest {
    pub fn new(messages: Vec<Message>) -> Self {
        Self {
            messages,
            tools: Vec::new(),
            max_tokens: None,
            reasoning_effort: None,
            cache_prefix_bytes: None,
            prompt_cache_key: None,
        }
    }

    pub fn with_tools(mut self, tools: Vec<ToolSpec>) -> Self {
        self.tools = tools;
        self
    }

    pub fn with_max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = Some(max_tokens);
        self
    }

    pub fn with_reasoning_effort(mut self, reasoning_effort: Option<ReasoningEffort>) -> Self {
        self.reasoning_effort = reasoning_effort;
        self
    }

    pub fn with_cache_prefix_bytes(mut self, cache_prefix_bytes: usize) -> Self {
        self.cache_prefix_bytes = Some(cache_prefix_bytes);
        self
    }

    pub fn with_prompt_cache_key(mut self, prompt_cache_key: impl Into<String>) -> Self {
        self.prompt_cache_key = Some(prompt_cache_key.into());
        self
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompletionResponse {
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    /// Provider-reported usage, when the provider returned it.
    pub usage: Option<TokenUsage>,
}

impl CompletionResponse {
    pub fn text(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            tool_calls: Vec::new(),
            usage: None,
        }
    }

    pub fn with_tool_calls(content: impl Into<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            content: content.into(),
            tool_calls,
            usage: None,
        }
    }

    pub fn with_usage(mut self, usage: TokenUsage) -> Self {
        self.usage = Some(usage);
        self
    }
}

/// One live slice of a streamed completion, tagged so hidden reasoning stays
/// separate from the visible assistant text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamDelta {
    /// Visible assistant content (`delta.content` / `text_delta`).
    Text(String),
    /// Hidden reasoning (`delta.reasoning_content`, `delta.reasoning` or
    /// Anthropic `thinking_delta`); never concatenated into the answer.
    Reasoning(String),
}

#[async_trait]
pub trait ModelClient: Send + Sync {
    async fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse>;

    /// Like [`ModelClient::complete`], but reports the assistant text and
    /// reasoning while they arrive.
    ///
    /// `delta` receives successive [`StreamDelta`] slices; it is `None` when
    /// the caller only wants the assembled response. Providers that can
    /// stream override this; the default keeps the non-streaming contract
    /// authoritative and forwards the whole content as exactly one
    /// [`StreamDelta::Text`] delta, so every model supports the same streamed
    /// call.
    ///
    /// The returned response is always the assembled one, so a caller that
    /// ignores the channel sees exactly what [`ModelClient::complete`] would
    /// have returned.
    async fn complete_streamed(
        &self,
        request: CompletionRequest,
        delta: Option<tokio::sync::mpsc::UnboundedSender<StreamDelta>>,
    ) -> Result<CompletionResponse> {
        let response = self.complete(request).await?;
        if let Some(delta) = delta {
            // A closed receiver means the caller stopped listening, which is
            // not a failure of the call itself, so the send error is dropped.
            let _ = delta.send(StreamDelta::Text(response.content.clone()));
        }
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zf_core::ToolSpec;

    fn spec() -> ToolSpec {
        ToolSpec {
            name: "read_file".into(),
            description: "Read a file".into(),
            parameters: serde_json::json!({"type": "object"}),
        }
    }

    #[test]
    fn new_leaves_protocol_extensions_off() {
        let request = CompletionRequest::new(vec![Message::user("hi")]);
        assert!(request.tools.is_empty());
        assert_eq!(request.max_tokens, None);
    }

    #[test]
    fn builders_attach_tools_and_max_tokens() {
        let request = CompletionRequest::new(vec![Message::user("hi")])
            .with_tools(vec![spec()])
            .with_max_tokens(256);

        assert_eq!(request.tools, vec![spec()]);
        assert_eq!(request.max_tokens, Some(256));
        assert_eq!(request.messages.len(), 1);
    }

    #[test]
    fn reasoning_effort_serde_is_snake_case() {
        let auto = serde_json::to_string(&ReasoningEffort::Auto).unwrap();
        assert_eq!(auto, "\"auto\"");
        assert_eq!(
            serde_json::to_string(&ReasoningEffort::Medium).unwrap(),
            "\"medium\""
        );
        let parsed: ReasoningEffort = serde_json::from_str("\"high\"").unwrap();
        assert_eq!(parsed, ReasoningEffort::High);
    }

    #[test]
    fn reasoning_effort_parse_is_case_insensitive() {
        assert_eq!(
            "Low".parse::<ReasoningEffort>().unwrap(),
            ReasoningEffort::Low
        );
        assert_eq!(
            ReasoningEffort::parse(" MEDIUM "),
            Some(ReasoningEffort::Medium)
        );
        assert_eq!(ReasoningEffort::parse("bogus"), None);
        assert!("bogus".parse::<ReasoningEffort>().is_err());
    }

    #[test]
    fn reasoning_effort_supports_off_xhigh_and_max_aliases() {
        assert_eq!(ReasoningEffort::parse("OFF"), Some(ReasoningEffort::Off));
        for alias in ["xhigh", "x_high", "extra_high", "extrahigh", "extra-high"] {
            assert_eq!(
                ReasoningEffort::parse(alias),
                Some(ReasoningEffort::XHigh),
                "alias {alias}"
            );
        }
        assert_eq!(
            ReasoningEffort::parse("maximum"),
            Some(ReasoningEffort::Max)
        );
        assert_eq!(ReasoningEffort::Max.as_str(), "max");
        assert_eq!(ReasoningEffort::XHigh.as_str(), "xhigh");
        assert_eq!(ReasoningEffort::Off.as_str(), "off");
        assert_eq!(ReasoningEffort::Off.openai_value(), None);
        assert_eq!(ReasoningEffort::XHigh.openai_value(), Some("xhigh"));
        assert_eq!(ReasoningEffort::Max.openai_value(), Some("max"));
        assert_eq!(ReasoningEffort::Off.anthropic_budget(), None);
        assert!(
            ReasoningEffort::XHigh.anthropic_budget().unwrap()
                > ReasoningEffort::High.anthropic_budget().unwrap()
        );
        assert!(
            ReasoningEffort::Max.anthropic_budget().unwrap()
                > ReasoningEffort::XHigh.anthropic_budget().unwrap()
        );
        assert_eq!(ReasoningEffort::ALL.len(), 7);
    }

    #[test]
    fn builders_attach_reasoning_effort() {
        let request = CompletionRequest::new(vec![Message::user("hi")])
            .with_reasoning_effort(Some(ReasoningEffort::High));
        assert_eq!(request.reasoning_effort, Some(ReasoningEffort::High));
        assert_eq!(CompletionRequest::new(vec![]).reasoning_effort, None);
    }

    #[test]
    fn builders_attach_cache_fields() {
        let request = CompletionRequest::new(vec![Message::user("hi")])
            .with_cache_prefix_bytes(2048)
            .with_prompt_cache_key("zf:prefix:abc");
        assert_eq!(request.cache_prefix_bytes, Some(2048));
        assert_eq!(request.prompt_cache_key.as_deref(), Some("zf:prefix:abc"));

        let plain = CompletionRequest::new(vec![Message::user("hi")]);
        assert_eq!(plain.cache_prefix_bytes, None);
        assert_eq!(plain.prompt_cache_key, None);
    }

    #[test]
    fn cache_fields_serde_roundtrip_and_skip_when_absent() {
        let plain = CompletionRequest::new(vec![Message::user("hi")]);
        let encoded = serde_json::to_value(&plain).unwrap();
        assert_eq!(encoded["cache_prefix_bytes"], serde_json::Value::Null);
        assert_eq!(encoded["prompt_cache_key"], serde_json::Value::Null);

        let tagged = CompletionRequest::new(vec![Message::user("hi")])
            .with_cache_prefix_bytes(64)
            .with_prompt_cache_key("key");
        let encoded = serde_json::to_value(&tagged).unwrap();
        assert_eq!(encoded["cache_prefix_bytes"], serde_json::json!(64));
        assert_eq!(encoded["prompt_cache_key"], serde_json::json!("key"));
        let decoded: CompletionRequest = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, tagged);
    }

    #[tokio::test]
    async fn default_streamed_forwards_the_whole_content_as_one_delta() {
        let model = FakeModel::new(vec![CompletionResponse::text("hi there")]);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();

        let response = model
            .complete_streamed(CompletionRequest::new(vec![Message::user("hi")]), Some(tx))
            .await
            .unwrap();

        assert_eq!(response, CompletionResponse::text("hi there"));
        assert_eq!(rx.try_recv(), Ok(StreamDelta::Text("hi there".to_string())));
        assert!(rx.try_recv().is_err(), "exactly one delta is sent");
    }

    #[tokio::test]
    async fn default_streamed_works_without_a_delta_channel() {
        let model = FakeModel::new(vec![CompletionResponse::text("quiet")]);

        let response = model
            .complete_streamed(CompletionRequest::new(vec![Message::user("hi")]), None)
            .await
            .unwrap();

        assert_eq!(response.content, "quiet");
    }
}
