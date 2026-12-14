pub mod fake;
pub mod provider;
pub mod retry;
pub mod routing;
pub mod sse;
pub mod swappable;

pub use fake::FakeModel;
pub use provider::{AnthropicClient, OpenAiClient};
pub use retry::retry_async;
pub use routing::{
    RouteContext, RoutedModelClient, RoutingModelClient, RoutingPolicy, TaskRoutingPolicy,
};
pub use sse::SseParser;
pub use swappable::SwappableModelClient;

use async_trait::async_trait;
use zf_core::{Message, Result, TokenUsage, ToolCall, ToolSpec};

/// One model call: the conversation so far plus the optional protocol
/// extensions a provider may honour.
///
/// `tools` stays empty and `max_tokens` unset unless the caller opts in, so
/// existing plain-text runs send exactly the body they used to.
#[derive(Debug, Clone, PartialEq)]
pub struct CompletionRequest {
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
    pub max_tokens: Option<u32>,
}

impl CompletionRequest {
    pub fn new(messages: Vec<Message>) -> Self {
        Self {
            messages,
            tools: Vec::new(),
            max_tokens: None,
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

#[async_trait]
pub trait ModelClient: Send + Sync {
    async fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse>;

    /// Like [`ModelClient::complete`], but reports the assistant text while it
    /// arrives.
    ///
    /// `delta` receives successive slices of the assistant content; it is
    /// `None` when the caller only wants the assembled response. Providers
    /// that can stream override this; the default keeps the non-streaming
    /// contract authoritative and forwards the whole content as exactly one
    /// delta, so every model supports the same streamed call.
    ///
    /// The returned response is always the assembled one, so a caller that
    /// ignores the channel sees exactly what [`ModelClient::complete`] would
    /// have returned.
    async fn complete_streamed(
        &self,
        request: CompletionRequest,
        delta: Option<tokio::sync::mpsc::UnboundedSender<String>>,
    ) -> Result<CompletionResponse> {
        let response = self.complete(request).await?;
        if let Some(delta) = delta {
            // A closed receiver means the caller stopped listening, which is
            // not a failure of the call itself, so the send error is dropped.
            let _ = delta.send(response.content.clone());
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

    #[tokio::test]
    async fn default_streamed_forwards_the_whole_content_as_one_delta() {
        let model = FakeModel::new(vec![CompletionResponse::text("hi there")]);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();

        let response = model
            .complete_streamed(CompletionRequest::new(vec![Message::user("hi")]), Some(tx))
            .await
            .unwrap();

        assert_eq!(response, CompletionResponse::text("hi there"));
        assert_eq!(rx.try_recv(), Ok("hi there".to_string()));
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
