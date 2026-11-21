//! Anthropic Messages API provider.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use zf_core::{Message, Result, Role, ToolCall, ZfError};

use crate::provider::http_error;
use crate::{CompletionRequest, CompletionResponse, ModelClient};

/// Environment variable holding the API key. Required by [`AnthropicClient::from_env`].
pub const API_KEY_ENV: &str = "ANTHROPIC_API_KEY";
/// Environment variable overriding the API base URL.
pub const BASE_URL_ENV: &str = "ANTHROPIC_BASE_URL";
/// Environment variable overriding the model name.
pub const MODEL_ENV: &str = "ANTHROPIC_MODEL";

const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";
const DEFAULT_MODEL: &str = "claude-sonnet-4-5";
const API_VERSION: &str = "2023-06-01";
const MAX_TOKENS: u32 = 1024;

/// Client for the Anthropic `POST /v1/messages` API.
pub struct AnthropicClient {
    http: reqwest::Client,
    api_key: String,
    base_url: String,
    model: String,
}

impl AnthropicClient {
    /// Builds a client from `ANTHROPIC_API_KEY`, `ANTHROPIC_BASE_URL`
    /// (default `https://api.anthropic.com`) and `ANTHROPIC_MODEL`. A missing
    /// or blank API key is a [`ZfError::Model`].
    pub fn from_env() -> Result<Self> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    /// Testable core of [`Self::from_env`]; `lookup` abstracts the process
    /// environment so tests never mutate global state.
    fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let api_key = lookup(API_KEY_ENV)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .ok_or_else(|| ZfError::Model(format!("{API_KEY_ENV} is not set")))?;
        let base_url = lookup(BASE_URL_ENV).unwrap_or_else(|| DEFAULT_BASE_URL.to_string());
        let model = lookup(MODEL_ENV).unwrap_or_else(|| DEFAULT_MODEL.to_string());
        Ok(Self::new(api_key, base_url, model))
    }

    /// Builds a client with explicit credentials. An empty `base_url` falls
    /// back to the public Anthropic endpoint; trailing slashes are stripped.
    pub fn new(
        api_key: impl Into<String>,
        base_url: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        let mut base_url = base_url.into().trim_end_matches('/').to_string();
        if base_url.is_empty() {
            base_url = DEFAULT_BASE_URL.to_string();
        }
        Self {
            http: reqwest::Client::new(),
            api_key: api_key.into(),
            base_url,
            model: model.into(),
        }
    }

    fn messages_url(&self) -> String {
        format!("{}/v1/messages", self.base_url)
    }

    fn build_body<'a>(&'a self, messages: &'a [Message]) -> MessagesRequest<'a> {
        let system_parts: Vec<&str> = messages
            .iter()
            .filter(|message| message.role == Role::System && !message.content.is_empty())
            .map(|message| message.content.as_str())
            .collect();
        let system = if system_parts.is_empty() {
            None
        } else {
            Some(system_parts.join("\n\n"))
        };

        let messages = messages
            .iter()
            .filter(|message| message.role != Role::System)
            .map(|message| ApiMessage {
                role: api_role(&message.role),
                content: &message.content,
            })
            .collect();

        MessagesRequest {
            model: &self.model,
            max_tokens: MAX_TOKENS,
            system,
            messages,
        }
    }

    fn build_request(&self, body: &MessagesRequest<'_>) -> reqwest::RequestBuilder {
        self.http
            .post(self.messages_url())
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", API_VERSION)
            .json(body)
    }

    fn parse_body(body: &str) -> Result<CompletionResponse> {
        let response: MessagesResponse = serde_json::from_str(body)
            .map_err(|err| ZfError::Model(format!("anthropic returned invalid JSON: {err}")))?;

        let mut content = String::new();
        let mut tool_calls = Vec::new();
        for block in response.content {
            match block {
                ContentBlock::Text { text } => content.push_str(&text),
                ContentBlock::ToolUse { id, name, input } => tool_calls.push(ToolCall {
                    call_id: id,
                    name,
                    args: input,
                }),
                ContentBlock::Other => {}
            }
        }

        Ok(CompletionResponse {
            content,
            tool_calls,
        })
    }
}

#[async_trait]
impl ModelClient for AnthropicClient {
    async fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse> {
        let body = self.build_body(&request.messages);
        let response = self
            .build_request(&body)
            .send()
            .await
            .map_err(|err| ZfError::Model(format!("anthropic request failed: {err}")))?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|err| ZfError::Model(format!("anthropic response read failed: {err}")))?;
        if !status.is_success() {
            return Err(http_error("anthropic", status, &text));
        }
        Self::parse_body(&text)
    }
}

/// The Messages API only knows `user` and `assistant` turns. Tool output is
/// carried as a user turn and any stray system turn degrades to `user`; real
/// system prompts are lifted to the top-level `system` field in
/// [`AnthropicClient::build_body`].
fn api_role(role: &Role) -> &'static str {
    match role {
        Role::Assistant => "assistant",
        Role::User | Role::Tool | Role::System => "user",
    }
}

#[derive(Debug, Serialize)]
struct MessagesRequest<'a> {
    model: &'a str,
    max_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    system: Option<String>,
    messages: Vec<ApiMessage<'a>>,
}

#[derive(Debug, Serialize)]
struct ApiMessage<'a> {
    role: &'a str,
    content: &'a str,
}

#[derive(Debug, Deserialize)]
struct MessagesResponse {
    #[serde(default)]
    content: Vec<ContentBlock>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ContentBlock {
    Text {
        #[serde(default)]
        text: String,
    },
    ToolUse {
        id: String,
        name: String,
        #[serde(default)]
        input: serde_json::Value,
    },
    #[serde(other)]
    Other,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client() -> AnthropicClient {
        AnthropicClient::new("sk-ant-test", "https://example.test/", "claude-test")
    }

    #[test]
    fn missing_api_key_is_a_model_error() {
        let error = match AnthropicClient::from_lookup(|_| None) {
            Ok(_) => panic!("a missing key must fail"),
            Err(error) => error,
        };
        let ZfError::Model(message) = error else {
            panic!("expected a model error");
        };
        assert!(message.contains(API_KEY_ENV));
    }

    #[test]
    fn blank_api_key_is_a_model_error() {
        let error = match AnthropicClient::from_lookup(|name| {
            if name == API_KEY_ENV {
                Some("  ".to_string())
            } else {
                None
            }
        }) {
            Ok(_) => panic!("a blank key must fail"),
            Err(error) => error,
        };
        assert!(matches!(error, ZfError::Model(_)));
    }

    #[test]
    fn from_env_uses_defaults_and_trims_the_key() {
        let client = AnthropicClient::from_lookup(|name| {
            if name == API_KEY_ENV {
                Some("  sk-ant-test  ".to_string())
            } else {
                None
            }
        })
        .expect("a key is present");

        assert_eq!(client.api_key, "sk-ant-test");
        assert_eq!(client.base_url, DEFAULT_BASE_URL);
        assert_eq!(client.model, DEFAULT_MODEL);
    }

    #[test]
    fn from_env_honours_overrides() {
        let client = AnthropicClient::from_lookup(|name| match name {
            API_KEY_ENV => Some("sk-ant-test".to_string()),
            BASE_URL_ENV => Some("https://proxy.test/".to_string()),
            MODEL_ENV => Some("claude-custom".to_string()),
            _ => None,
        })
        .expect("a key is present");

        assert_eq!(client.base_url, "https://proxy.test");
        assert_eq!(client.model, "claude-custom");
        assert_eq!(client.messages_url(), "https://proxy.test/v1/messages");
    }

    #[test]
    fn system_messages_are_lifted_and_roles_are_mapped() {
        let client = client();
        let request = CompletionRequest {
            messages: vec![
                Message::system("first rule"),
                Message::user("hi"),
                Message::system("second rule"),
                Message::assistant("hello"),
                Message::tool("result"),
            ],
        };

        let value = serde_json::to_value(client.build_body(&request.messages)).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "model": "claude-test",
                "max_tokens": 1024,
                "system": "first rule\n\nsecond rule",
                "messages": [
                    {"role": "user", "content": "hi"},
                    {"role": "assistant", "content": "hello"},
                    {"role": "user", "content": "result"}
                ]
            })
        );
    }

    #[test]
    fn system_field_is_omitted_without_system_messages() {
        let client = client();
        let request = CompletionRequest {
            messages: vec![Message::user("hi")],
        };

        let value = serde_json::to_value(client.build_body(&request.messages)).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "model": "claude-test",
                "max_tokens": 1024,
                "messages": [{"role": "user", "content": "hi"}]
            })
        );
    }

    #[test]
    fn request_carries_api_key_version_and_endpoint() {
        let client = client();
        let body = client.build_body(&[]);
        let request = client.build_request(&body).build().unwrap();

        assert_eq!(request.method(), reqwest::Method::POST);
        assert_eq!(request.url().as_str(), "https://example.test/v1/messages");
        assert_eq!(request.headers()["x-api-key"], "sk-ant-test");
        assert_eq!(request.headers()["anthropic-version"], "2023-06-01");
        assert_eq!(request.headers()["content-type"], "application/json");
    }

    #[test]
    fn parses_text_blocks_and_tool_use() {
        let fixture = r#"{
            "id": "msg_1",
            "type": "message",
            "role": "assistant",
            "content": [
                {"type": "text", "text": "Hello "},
                {"type": "text", "text": "world"},
                {"type": "tool_use", "id": "toolu_1", "name": "read_file", "input": {"path": "a.txt"}},
                {"type": "thinking", "thinking": "hmm"}
            ]
        }"#;

        let response = AnthropicClient::parse_body(fixture).unwrap();
        assert_eq!(response.content, "Hello world");
        assert_eq!(response.tool_calls.len(), 1);
        assert_eq!(response.tool_calls[0].call_id, "toolu_1");
        assert_eq!(response.tool_calls[0].name, "read_file");
        assert_eq!(
            response.tool_calls[0].args,
            serde_json::json!({"path": "a.txt"})
        );
    }

    #[test]
    fn parses_empty_content() {
        let response = AnthropicClient::parse_body(r#"{"content": []}"#).unwrap();
        assert_eq!(response.content, "");
        assert!(response.tool_calls.is_empty());
    }

    #[test]
    fn malformed_json_is_an_error() {
        assert!(AnthropicClient::parse_body("<html>").is_err());
    }
}
