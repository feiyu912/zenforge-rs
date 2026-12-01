//! `sampling/createMessage`: the server asking the client to run a model call.
//!
//! Sampling is the mirror of elicitation: a **client** capability the server
//! consumes. When the operator opts in, a handler delegates a model call to
//! the connected client, so the client's own model, credentials, and operator
//! controls answer instead of the host's provider.
//!
//! Two protocol properties shape this module and are deliberate rather than
//! oversights:
//!
//! * `sampling/createMessage` is not a stream. The client answers once, so an
//!   answer is whole text, never a token stream.
//! * the request has no field for a tool catalog. Tools are dropped: a sampled
//!   turn reasons in text and cannot call the server's tools.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::protocol::ContentBlock;
use crate::{McpError, Result};

/// The method a server sends to sample a model call.
pub const METHOD_SAMPLING_CREATE_MESSAGE: &str = "sampling/createMessage";

/// A bound applied when the caller supplied no deadline.
pub const DEFAULT_SAMPLING_TIMEOUT: Duration = Duration::from_secs(300);

/// `maxTokens` sent when the caller named none; the field is required.
pub const DEFAULT_SAMPLING_MAX_TOKENS: u32 = 8192;

/// The roles a sampling message may carry. The spec allows only user and
/// assistant here; a system prompt is a separate field and there is no tool
/// message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SamplingRole {
    /// The human side of the conversation.
    User,
    /// The model side of the conversation.
    Assistant,
}

/// One message in a sampling request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SamplingMessage {
    /// Who is speaking.
    pub role: SamplingRole,
    /// Message content.
    pub content: ContentBlock,
}

impl SamplingMessage {
    /// Builds a user text message.
    pub fn user_text(text: impl Into<String>) -> Self {
        Self {
            role: SamplingRole::User,
            content: ContentBlock::text(text),
        }
    }

    /// Builds an assistant text message.
    pub fn assistant_text(text: impl Into<String>) -> Self {
        Self {
            role: SamplingRole::Assistant,
            content: ContentBlock::text(text),
        }
    }
}

/// What the server asks the client to run.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SamplingRequest {
    /// The conversation; at least one message is required.
    pub messages: Vec<SamplingMessage>,
    /// Optional instruction prefix the spec places outside the message list.
    pub system_prompt: Option<String>,
    /// Optional client-model preference; the client may ignore it.
    pub model_hint: Option<String>,
    /// Bound on the answer; [`DEFAULT_SAMPLING_MAX_TOKENS`] when zero.
    pub max_tokens: u32,
}

impl SamplingRequest {
    /// The bound the wire request carries.
    pub fn effective_max_tokens(&self) -> u32 {
        if self.max_tokens > 0 {
            self.max_tokens
        } else {
            DEFAULT_SAMPLING_MAX_TOKENS
        }
    }

    /// Renders the request's `params`, rejecting an empty conversation.
    pub fn into_params(self) -> Result<Value> {
        if self.messages.is_empty() {
            return Err(McpError::Protocol(
                "sampling needs at least one message".to_owned(),
            ));
        }
        let mut params = serde_json::Map::new();
        params.insert("messages".to_owned(), serde_json::to_value(&self.messages)?);
        params.insert("maxTokens".to_owned(), json!(self.effective_max_tokens()));
        if let Some(prompt) = self.system_prompt.as_deref().map(str::trim)
            && !prompt.is_empty()
        {
            params.insert("systemPrompt".to_owned(), json!(prompt));
        }
        if let Some(hint) = self.model_hint.as_deref().map(str::trim)
            && !hint.is_empty()
        {
            params.insert(
                "modelPreferences".to_owned(),
                json!({ "hints": [{ "name": hint }] }),
            );
        }
        Ok(Value::Object(params))
    }
}

/// The client's answer to a sampling request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SamplingResult {
    /// The speaker the client chose (normally assistant).
    pub role: SamplingRole,
    /// The answer's content block.
    pub content: ContentBlock,
    /// The model the client actually used; may differ from the hint.
    #[serde(default)]
    pub model: String,
    /// Optional explanation of why generation stopped.
    #[serde(
        default,
        rename = "stopReason",
        skip_serializing_if = "Option::is_none"
    )]
    pub stop_reason: Option<String>,
}

impl SamplingResult {
    /// The answer's text, or `""` when it is not a text block.
    pub fn text(&self) -> &str {
        self.content.as_text().unwrap_or("")
    }
}

/// Parses a client's raw sampling answer.
pub fn parse_sampling_result(result: Value) -> Result<SamplingResult> {
    serde_json::from_value(result)
        .map_err(|error| McpError::Protocol(format!("invalid sampling result: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn params_default_max_tokens_and_skip_empty_optional_fields() {
        let request = SamplingRequest {
            messages: vec![SamplingMessage::user_text("hi")],
            system_prompt: Some("   ".to_owned()),
            model_hint: Some(String::new()),
            max_tokens: 0,
        };
        let params = request.into_params().unwrap();
        assert_eq!(params["maxTokens"], DEFAULT_SAMPLING_MAX_TOKENS);
        assert_eq!(params["messages"][0]["role"], "user");
        assert_eq!(params["messages"][0]["content"]["text"], "hi");
        assert!(params.get("systemPrompt").is_none());
        assert!(params.get("modelPreferences").is_none());
    }

    #[test]
    fn params_carry_system_prompt_and_model_hint() {
        let request = SamplingRequest {
            messages: vec![SamplingMessage::user_text("hi")],
            system_prompt: Some("be terse".to_owned()),
            model_hint: Some("opus".to_owned()),
            max_tokens: 128,
        };
        let params = request.into_params().unwrap();
        assert_eq!(params["maxTokens"], 128);
        assert_eq!(params["systemPrompt"], "be terse");
        assert_eq!(params["modelPreferences"]["hints"][0]["name"], "opus");
    }

    #[test]
    fn empty_conversation_is_rejected() {
        let error = SamplingRequest::default().into_params().unwrap_err();
        assert!(matches!(error, McpError::Protocol(m) if m.contains("message")));
    }

    #[test]
    fn result_decodes_and_exposes_text() {
        let result = parse_sampling_result(json!({
            "role": "assistant",
            "content": {"type": "text", "text": "answer"},
            "model": "claude",
            "stopReason": "endTurn",
        }))
        .unwrap();
        assert_eq!(result.role, SamplingRole::Assistant);
        assert_eq!(result.text(), "answer");
        assert_eq!(result.model, "claude");
        assert_eq!(result.stop_reason.as_deref(), Some("endTurn"));
    }

    #[test]
    fn result_with_bad_role_is_rejected() {
        let error = parse_sampling_result(json!({
            "role": "system",
            "content": {"type": "text", "text": "x"},
        }))
        .unwrap_err();
        assert!(matches!(error, McpError::Protocol(m) if m.contains("invalid sampling result")));
    }
}
