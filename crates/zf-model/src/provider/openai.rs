//! OpenAI chat-completions provider.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use zf_core::{Message, Result, Role, ToolCall, ZfError};

use crate::provider::http_error;
use crate::{CompletionRequest, CompletionResponse, ModelClient};

/// Environment variable holding the API key. Required by [`OpenAiClient::from_env`].
pub const API_KEY_ENV: &str = "OPENAI_API_KEY";
/// Environment variable overriding the API base URL.
pub const BASE_URL_ENV: &str = "OPENAI_BASE_URL";
/// Environment variable overriding the model name.
pub const MODEL_ENV: &str = "OPENAI_MODEL";

const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";
const DEFAULT_MODEL: &str = "gpt-4o-mini";

/// Client for the OpenAI `POST /chat/completions` API.
pub struct OpenAiClient {
    http: reqwest::Client,
    api_key: String,
    base_url: String,
    model: String,
}

impl OpenAiClient {
    /// Builds a client from `OPENAI_API_KEY`, `OPENAI_BASE_URL` (default
    /// `https://api.openai.com/v1`) and `OPENAI_MODEL`. A missing or blank
    /// API key is a [`ZfError::Model`].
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
    /// back to the public OpenAI endpoint; trailing slashes are stripped.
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

    fn chat_completions_url(&self) -> String {
        format!("{}/chat/completions", self.base_url)
    }

    fn build_body<'a>(&'a self, messages: &'a [Message]) -> ChatRequest<'a> {
        ChatRequest {
            model: &self.model,
            messages: messages
                .iter()
                .map(|message| ChatMessage {
                    role: &message.role,
                    content: &message.content,
                })
                .collect(),
        }
    }

    fn build_request(&self, body: &ChatRequest<'_>) -> reqwest::RequestBuilder {
        self.http
            .post(self.chat_completions_url())
            .bearer_auth(&self.api_key)
            .json(body)
    }

    fn parse_body(body: &str) -> Result<CompletionResponse> {
        let response: ChatResponse = serde_json::from_str(body)
            .map_err(|err| ZfError::Model(format!("openai returned invalid JSON: {err}")))?;
        let choice = response
            .choices
            .into_iter()
            .next()
            .ok_or_else(|| ZfError::Model("openai response contained no choices".into()))?;
        let message = choice.message;

        let mut tool_calls = Vec::with_capacity(message.tool_calls.len());
        for call in message.tool_calls {
            let args = if call.function.arguments.trim().is_empty() {
                serde_json::Value::Null
            } else {
                serde_json::from_str(&call.function.arguments).map_err(|err| {
                    ZfError::Model(format!(
                        "openai tool call `{}` carried invalid arguments: {err}",
                        call.id
                    ))
                })?
            };
            tool_calls.push(ToolCall {
                call_id: call.id,
                name: call.function.name,
                args,
            });
        }

        Ok(CompletionResponse {
            content: message.content.unwrap_or_default(),
            tool_calls,
        })
    }
}

#[async_trait]
impl ModelClient for OpenAiClient {
    async fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse> {
        let body = self.build_body(&request.messages);
        let response = self
            .build_request(&body)
            .send()
            .await
            .map_err(|err| ZfError::Model(format!("openai request failed: {err}")))?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|err| ZfError::Model(format!("openai response read failed: {err}")))?;
        if !status.is_success() {
            return Err(http_error("openai", status, &text));
        }
        Self::parse_body(&text)
    }
}

#[derive(Debug, Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: Vec<ChatMessage<'a>>,
}

#[derive(Debug, Serialize)]
struct ChatMessage<'a> {
    role: &'a Role,
    content: &'a str,
}

#[derive(Debug, Deserialize)]
struct ChatResponse {
    #[serde(default)]
    choices: Vec<ChatChoice>,
}

#[derive(Debug, Deserialize)]
struct ChatChoice {
    message: ChatResponseMessage,
}

#[derive(Debug, Deserialize)]
struct ChatResponseMessage {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    tool_calls: Vec<ChatToolCall>,
}

#[derive(Debug, Deserialize)]
struct ChatToolCall {
    #[serde(default)]
    id: String,
    function: ChatFunctionCall,
}

#[derive(Debug, Deserialize)]
struct ChatFunctionCall {
    name: String,
    #[serde(default)]
    arguments: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client() -> OpenAiClient {
        OpenAiClient::new("sk-test", "https://example.test/v1/", "gpt-test")
    }

    #[test]
    fn missing_api_key_is_a_model_error() {
        let error = OpenAiClient::from_lookup(|_| None)
            .err()
            .expect("a missing key must fail");
        let ZfError::Model(message) = error else {
            panic!("expected a model error");
        };
        assert!(message.contains(API_KEY_ENV));
    }

    #[test]
    fn blank_api_key_is_a_model_error() {
        let error = OpenAiClient::from_lookup(|name| {
            if name == API_KEY_ENV {
                Some("   ".to_string())
            } else {
                None
            }
        })
        .err()
        .expect("a blank key must fail");
        assert!(matches!(error, ZfError::Model(_)));
    }

    #[test]
    fn from_env_uses_defaults_and_trims_the_key() {
        let client = OpenAiClient::from_lookup(|name| {
            if name == API_KEY_ENV {
                Some("  sk-test  ".to_string())
            } else {
                None
            }
        })
        .expect("a key is present");

        assert_eq!(client.api_key, "sk-test");
        assert_eq!(client.base_url, DEFAULT_BASE_URL);
        assert_eq!(client.model, DEFAULT_MODEL);
    }

    #[test]
    fn from_env_honours_overrides() {
        let client = OpenAiClient::from_lookup(|name| match name {
            API_KEY_ENV => Some("sk-test".to_string()),
            BASE_URL_ENV => Some("https://proxy.test/v1/".to_string()),
            MODEL_ENV => Some("gpt-custom".to_string()),
            _ => None,
        })
        .expect("a key is present");

        assert_eq!(client.base_url, "https://proxy.test/v1");
        assert_eq!(client.model, "gpt-custom");
        assert_eq!(
            client.chat_completions_url(),
            "https://proxy.test/v1/chat/completions"
        );
    }

    #[test]
    fn request_body_has_model_and_role_content_messages() {
        let client = client();
        let request = CompletionRequest {
            messages: vec![
                Message::system("be nice"),
                Message::user("hi"),
                Message::assistant("hello"),
                Message::tool("result"),
            ],
        };

        let value = serde_json::to_value(client.build_body(&request.messages)).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "model": "gpt-test",
                "messages": [
                    {"role": "system", "content": "be nice"},
                    {"role": "user", "content": "hi"},
                    {"role": "assistant", "content": "hello"},
                    {"role": "tool", "content": "result"}
                ]
            })
        );
    }

    #[test]
    fn request_carries_bearer_auth_and_endpoint() {
        let client = client();
        let body = client.build_body(&[]);
        let request = client.build_request(&body).build().unwrap();

        assert_eq!(request.method(), reqwest::Method::POST);
        assert_eq!(
            request.url().as_str(),
            "https://example.test/v1/chat/completions"
        );
        assert_eq!(request.headers()["authorization"], "Bearer sk-test");
        assert_eq!(request.headers()["content-type"], "application/json");
    }

    #[test]
    fn parses_content_and_tool_calls() {
        let fixture = r#"{
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "calling tools",
                    "tool_calls": [
                        {
                            "id": "call_1",
                            "type": "function",
                            "function": {"name": "read_file", "arguments": "{\"path\":\"a.txt\"}"}
                        },
                        {
                            "id": "call_2",
                            "type": "function",
                            "function": {"name": "echo", "arguments": "{}"}
                        }
                    ]
                }
            }]
        }"#;

        let response = OpenAiClient::parse_body(fixture).unwrap();
        assert_eq!(response.content, "calling tools");
        assert_eq!(response.tool_calls.len(), 2);
        assert_eq!(response.tool_calls[0].call_id, "call_1");
        assert_eq!(response.tool_calls[0].name, "read_file");
        assert_eq!(
            response.tool_calls[0].args,
            serde_json::json!({"path": "a.txt"})
        );
        assert_eq!(response.tool_calls[1].name, "echo");
        assert_eq!(response.tool_calls[1].args, serde_json::json!({}));
    }

    #[test]
    fn parses_null_content_without_tool_calls() {
        let fixture = r#"{"choices": [{"message": {"role": "assistant", "content": null}}]}"#;
        let response = OpenAiClient::parse_body(fixture).unwrap();

        assert_eq!(response.content, "");
        assert!(response.tool_calls.is_empty());
    }

    #[test]
    fn empty_choices_is_an_error() {
        let error = match OpenAiClient::parse_body(r#"{"choices": []}"#) {
            Ok(_) => panic!("empty choices must fail"),
            Err(error) => error,
        };
        assert!(matches!(error, ZfError::Model(_)));
    }

    #[test]
    fn invalid_tool_arguments_is_an_error() {
        let fixture = r#"{
            "choices": [{"message": {"tool_calls": [
                {"id": "call_1", "function": {"name": "read_file", "arguments": "{not json"}}
            ]}}]
        }"#;
        let error = match OpenAiClient::parse_body(fixture) {
            Ok(_) => panic!("invalid arguments must fail"),
            Err(error) => error,
        };
        let ZfError::Model(message) = error else {
            panic!("expected a model error");
        };
        assert!(message.contains("call_1"));
    }

    #[test]
    fn malformed_json_is_an_error() {
        assert!(OpenAiClient::parse_body("<html>").is_err());
    }
}
