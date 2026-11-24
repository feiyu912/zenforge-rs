pub mod fake;
pub mod provider;
pub mod retry;
pub mod sse;

pub use fake::FakeModel;
pub use provider::{AnthropicClient, OpenAiClient};
pub use retry::retry_async;
pub use sse::SseParser;

use async_trait::async_trait;
use zf_core::{Message, Result, ToolCall, ToolSpec};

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
}

impl CompletionResponse {
    pub fn text(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            tool_calls: Vec::new(),
        }
    }

    pub fn with_tool_calls(content: impl Into<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            content: content.into(),
            tool_calls,
        }
    }
}

#[async_trait]
pub trait ModelClient: Send + Sync {
    async fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse>;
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
}
