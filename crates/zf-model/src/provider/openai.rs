//! OpenAI chat-completions provider.

use std::collections::BTreeMap;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use zf_core::{Message, Result, Role, TokenUsage, ToolCall, ToolSpec, ZfError};

use crate::provider::send_with_retry;
use crate::sse::SseParser;
use crate::{CompletionRequest, CompletionResponse, ModelClient, ReasoningEffort, StreamDelta};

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
    extra_headers: Vec<(String, String)>,
    reasoning_effort: Option<ReasoningEffort>,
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
        let mut extra_headers = Vec::new();
        if base_url.to_ascii_lowercase().contains("opencode.ai") {
            extra_headers.push((
                "x-opencode-session".to_string(),
                format!("ses_{}", zf_core::RunId::new().0),
            ));
        }
        Self {
            http: reqwest::Client::new(),
            api_key: api_key.into(),
            base_url,
            model: model.into(),
            extra_headers,
            reasoning_effort: None,
        }
    }

    /// Sets the client-wide default reasoning effort. A request's own
    /// `reasoning_effort` takes precedence when set.
    pub fn with_reasoning_effort(mut self, effort: Option<ReasoningEffort>) -> Self {
        self.reasoning_effort = effort;
        self
    }

    /// Attaches an extra HTTP header to every request sent by this client.
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        let name = name.into();
        self.extra_headers
            .retain(|(existing, _)| !existing.eq_ignore_ascii_case(&name));
        self.extra_headers.push((name, value.into()));
        self
    }

    fn chat_completions_url(&self) -> String {
        format!("{}/chat/completions", self.base_url)
    }

    /// Renders one completion request as a `POST /chat/completions` body.
    ///
    /// Tool protocol: an assistant turn that requested calls carries them in
    /// `tool_calls[].function` with the arguments re-encoded as a JSON string,
    /// and each tool result answers one call by id. Empty `tools` and an
    /// unset `max_tokens` are omitted, so plain runs produce the historical
    /// body byte for byte.
    pub(crate) fn build_body(&self, request: &CompletionRequest) -> Value {
        let mut body = json!({
            "model": self.model,
            "messages": request
                .messages
                .iter()
                .map(message_body)
                .collect::<Vec<Value>>(),
        });

        if !request.tools.is_empty() {
            body["tools"] = json!(request.tools.iter().map(tool_body).collect::<Vec<Value>>());
        }
        if let Some(max_tokens) = request.max_tokens {
            body["max_tokens"] = json!(max_tokens);
        }
        let effort = request.reasoning_effort.or(self.reasoning_effort);
        if let Some(value) = effort.and_then(ReasoningEffort::openai_value) {
            body["reasoning_effort"] = json!(value);
        }
        body
    }

    /// [`Self::build_body`] plus the `stream` flag, which is what makes the
    /// endpoint answer with `text/event-stream` instead of one JSON document.
    pub(crate) fn build_stream_body(&self, request: &CompletionRequest) -> Value {
        let mut body = self.build_body(request);
        body["stream"] = json!(true);
        // Ask for the usage frame and the final chunk would otherwise omit
        // token counts entirely.
        body["stream_options"] = json!({"include_usage": true});
        body
    }

    fn build_request(&self, body: &Value) -> reqwest::RequestBuilder {
        let mut req = self
            .http
            .post(self.chat_completions_url())
            .bearer_auth(&self.api_key);
        for (name, value) in &self.extra_headers {
            req = req.header(name, value);
        }
        req.json(body)
    }

    fn parse_body(body: &str) -> Result<CompletionResponse> {
        let response: ChatResponse = serde_json::from_str(body)
            .map_err(|err| ZfError::Model(format!("openai returned invalid JSON: {err}")))?;
        let usage = response.usage.and_then(ChatUsage::into_token_usage);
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
            usage,
        })
    }
}

#[async_trait]
impl ModelClient for OpenAiClient {
    async fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse> {
        let body = self.build_body(&request);
        // 429/5xx/connect errors retry inside; 400/401/403 fail at once.
        let response = send_with_retry("openai", || self.build_request(&body)).await?;
        let text = response
            .text()
            .await
            .map_err(|err| ZfError::Model(format!("openai response read failed: {err}")))?;
        Self::parse_body(&text)
    }

    async fn complete_streamed(
        &self,
        request: CompletionRequest,
        delta: Option<tokio::sync::mpsc::UnboundedSender<StreamDelta>>,
    ) -> Result<CompletionResponse> {
        let body = self.build_stream_body(&request);
        // The handshake retries exactly like `complete`: a 429, 5xx or connect
        // failure means no body byte has been consumed, so no delta has reached
        // the caller and replaying the request is unobservable. Everything
        // after this point is deliberately not retried -- a failure mid-stream
        // is returned as-is, because a second attempt would re-send slices the
        // caller has already seen.
        let response = send_with_retry("openai", || self.build_request(&body)).await?;

        let mut parser = SseParser::new();
        let mut content = String::new();
        let mut calls: BTreeMap<u32, PendingToolCall> = BTreeMap::new();
        let mut usage: Option<TokenUsage> = None;
        let mut response = response;
        let mut finished = false;

        // `chunk()` yields whatever the transport has buffered, so one frame
        // may arrive split across chunks and several may share one.
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|err| ZfError::Model(format!("openai stream read failed: {err}")))?
        {
            for payload in parser.feed(&chunk) {
                finished = apply_stream_frame(
                    &payload,
                    &mut content,
                    &mut calls,
                    &mut usage,
                    delta.as_ref(),
                )?;
                if finished {
                    break;
                }
            }
            if finished {
                break;
            }
        }
        // A provider that closes without a trailing blank line still has one
        // pending event in the parser.
        if !finished {
            for payload in parser.finish() {
                if apply_stream_frame(
                    &payload,
                    &mut content,
                    &mut calls,
                    &mut usage,
                    delta.as_ref(),
                )? {
                    break;
                }
            }
        }

        let mut tool_calls = Vec::with_capacity(calls.len());
        for (_, call) in calls {
            tool_calls.push(call.finish()?);
        }
        Ok(CompletionResponse {
            content,
            tool_calls,
            usage,
        })
    }
}

/// One tool call being reassembled from the chunks that stream it.
#[derive(Debug, Default)]
struct PendingToolCall {
    call_id: String,
    name: String,
    arguments: String,
}

impl PendingToolCall {
    /// Turns the accumulated fragments into a [`ToolCall`], parsing the
    /// arguments with the same rules as the non-streaming path.
    fn finish(self) -> Result<ToolCall> {
        let args = if self.arguments.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&self.arguments).map_err(|err| {
                ZfError::Model(format!(
                    "openai tool call `{}` carried invalid arguments: {err}",
                    self.call_id
                ))
            })?
        };
        Ok(ToolCall {
            call_id: self.call_id,
            name: self.name,
            args,
        })
    }
}

/// Applies one `data:` payload, returning `true` once `[DONE]` was seen.
///
/// Content fragments are appended *and* forwarded, so the caller's channel
/// sees the exact ordered slices the provider sent. Tool-call fragments carry
/// no `index`-stable identity beyond `index` itself, so fragments are
/// accumulated per index and only ordered at the end.
fn apply_stream_frame(
    payload: &str,
    content: &mut String,
    calls: &mut BTreeMap<u32, PendingToolCall>,
    usage: &mut Option<TokenUsage>,
    delta: Option<&tokio::sync::mpsc::UnboundedSender<StreamDelta>>,
) -> Result<bool> {
    if payload.trim() == "[DONE]" {
        return Ok(true);
    }

    let chunk: ChatChunk = serde_json::from_str(payload)
        .map_err(|err| ZfError::Model(format!("openai stream frame was not JSON: {err}")))?;
    // The usage frame is sent with an empty `choices` array, so it must be
    // read before the choice is inspected.
    if let Some(raw) = chunk.usage
        && let Some(parsed) = raw.into_token_usage()
    {
        *usage = Some(parsed);
    }
    let Some(choice) = chunk.choices.into_iter().next() else {
        // Keep-alive and usage-only frames carry no choices.
        return Ok(false);
    };

    // Reasoning chunks (`reasoning_content` from DeepSeek/OpenCode,
    // `reasoning` from other OpenAI-compatible endpoints) are forwarded as
    // reasoning deltas and never appended to the visible assistant content.
    let reasoning = choice
        .delta
        .reasoning_content
        .filter(|text| !text.is_empty())
        .or_else(|| choice.delta.reasoning.filter(|text| !text.is_empty()));
    if let Some(reasoning) = reasoning
        && let Some(delta) = delta
    {
        // A closed receiver only means the caller stopped listening.
        let _ = delta.send(StreamDelta::Reasoning(reasoning));
    }

    if let Some(text) = choice.delta.content
        && !text.is_empty()
    {
        content.push_str(&text);
        if let Some(delta) = delta {
            // A closed receiver only means the caller stopped listening.
            let _ = delta.send(StreamDelta::Text(text));
        }
    }

    for fragment in choice.delta.tool_calls {
        let call = calls.entry(fragment.index).or_default();
        if let Some(id) = fragment.id {
            call.call_id.push_str(&id);
        }
        if let Some(function) = fragment.function {
            if let Some(name) = function.name {
                call.name.push_str(&name);
            }
            if let Some(arguments) = function.arguments {
                call.arguments.push_str(&arguments);
            }
        }
    }

    Ok(false)
}

/// Maps one conversation turn onto the OpenAI message schema.
fn message_body(message: &Message) -> Value {
    match message.role {
        Role::Assistant if !message.tool_calls.is_empty() => json!({
            "role": "assistant",
            "content": message.content,
            "tool_calls": message
                .tool_calls
                .iter()
                .map(|call| json!({
                    "id": call.call_id,
                    "type": "function",
                    "function": {
                        "name": call.name,
                        // The API wants the arguments as a JSON-encoded string,
                        // not as a nested object.
                        "arguments": serde_json::to_string(&call.args)
                            .unwrap_or_else(|_| "null".to_string()),
                    },
                }))
                .collect::<Vec<Value>>(),
        }),
        Role::Tool => {
            let content = if message.is_error {
                format!("[error] {}", message.content)
            } else {
                message.content.clone()
            };
            let mut body = json!({"role": "tool", "content": content});
            if let Some(call_id) = &message.tool_call_id {
                body["tool_call_id"] = json!(call_id);
            }
            body
        }
        _ if !message.images.is_empty() => {
            let mut parts: Vec<Value> = Vec::with_capacity(message.images.len() + 1);
            if !message.content.is_empty() {
                parts.push(json!({"type": "text", "text": message.content}));
            }
            parts.extend(
                message
                    .images
                    .iter()
                    .filter(|image| !image.data_base64.is_empty())
                    .map(|image| {
                        json!({
                            "type": "image_url",
                            "image_url": {
                                "url": format!("data:{};base64,{}", image.media_type, image.data_base64),
                            },
                        })
                    }),
            );
            json!({"role": message.role, "content": parts})
        }
        _ => json!({"role": message.role, "content": message.content}),
    }
}

fn tool_body(spec: &ToolSpec) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": spec.name,
            "description": spec.description,
            "parameters": spec.parameters,
        },
    })
}

/// Deserializes `null` as `T::default()` so OpenAI-compatible gateways that
/// emit explicit `null` for empty lists or strings (for example
/// `"tool_calls": null`) decode cleanly alongside omitted fields.
fn null_as_default<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Deserialize)]
struct ChatResponse {
    #[serde(default, deserialize_with = "null_as_default")]
    choices: Vec<ChatChoice>,
    #[serde(default)]
    usage: Option<ChatUsage>,
}

/// The `usage` object OpenAI returns on non-streaming responses and on the
/// final `stream_options.include_usage` chunk.
#[derive(Debug, Deserialize)]
struct ChatUsage {
    #[serde(default, deserialize_with = "null_as_default")]
    prompt_tokens: u64,
    #[serde(default, deserialize_with = "null_as_default")]
    completion_tokens: u64,
    #[serde(default)]
    prompt_tokens_details: Option<PromptTokensDetails>,
    /// DeepSeek reports cached prompt tokens as a top-level field instead of
    /// inside `prompt_tokens_details`.
    #[serde(default, deserialize_with = "null_as_default")]
    prompt_cache_hit_tokens: u64,
}

#[derive(Debug, Deserialize)]
struct PromptTokensDetails {
    #[serde(default, deserialize_with = "null_as_default")]
    cached_tokens: u64,
}

impl ChatUsage {
    fn into_token_usage(self) -> Option<TokenUsage> {
        if self.prompt_tokens == 0 && self.completion_tokens == 0 {
            return None;
        }
        let openai_cached = self
            .prompt_tokens_details
            .map(|details| details.cached_tokens)
            .unwrap_or_default();
        let cached = openai_cached.max(self.prompt_cache_hit_tokens);
        Some(TokenUsage::new(
            self.prompt_tokens,
            self.completion_tokens,
            cached,
        ))
    }
}

#[derive(Debug, Deserialize)]
struct ChatChoice {
    message: ChatResponseMessage,
}

#[derive(Debug, Deserialize)]
struct ChatResponseMessage {
    #[serde(default)]
    content: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    tool_calls: Vec<ChatToolCall>,
}

#[derive(Debug, Deserialize)]
struct ChatToolCall {
    #[serde(default, deserialize_with = "null_as_default")]
    id: String,
    function: ChatFunctionCall,
}

#[derive(Debug, Deserialize)]
struct ChatFunctionCall {
    name: String,
    #[serde(default, deserialize_with = "null_as_default")]
    arguments: String,
}

/// One `data:` frame of a streamed completion.
#[derive(Debug, Deserialize)]
struct ChatChunk {
    #[serde(default, deserialize_with = "null_as_default")]
    choices: Vec<ChatChunkChoice>,
    #[serde(default)]
    usage: Option<ChatUsage>,
}

#[derive(Debug, Deserialize)]
struct ChatChunkChoice {
    #[serde(default, deserialize_with = "null_as_default")]
    delta: ChatDelta,
}

#[derive(Debug, Default, Deserialize)]
struct ChatDelta {
    #[serde(default)]
    content: Option<String>,
    /// DeepSeek / OpenCode reasoning trail.
    #[serde(default)]
    reasoning_content: Option<String>,
    /// OpenAI-compatible servers that name the reasoning trail `reasoning`.
    #[serde(default)]
    reasoning: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    tool_calls: Vec<ChatDeltaToolCall>,
}

#[derive(Debug, Deserialize)]
struct ChatDeltaToolCall {
    /// Position of the call in the assistant turn; fragments of one call share
    /// it, which is what lets them be reassembled out of order.
    #[serde(default)]
    index: u32,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<ChatDeltaFunction>,
}

#[derive(Debug, Deserialize)]
struct ChatDeltaFunction {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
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
        let request = CompletionRequest::new(vec![
            Message::system("be nice"),
            Message::user("hi"),
            Message::assistant("hello"),
            Message::tool("result"),
        ]);

        let value = serde_json::to_value(client.build_body(&request)).unwrap();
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
    fn user_images_render_as_image_url_content_parts() {
        let client = client();
        let image = zf_core::ImageAttachment {
            media_type: "image/png".into(),
            data_base64: "aGVsbG8=".into(),
            artifact_id: None,
            filename: Some("shot.png".into()),
        };
        let request = CompletionRequest::new(vec![
            Message::system("be nice"),
            Message::user_with_images("what is this?", vec![image.clone()]),
            // A text-only turn alongside a multimodal one keeps the plain
            // string shape.
            Message::assistant("hello"),
        ]);

        let value = serde_json::to_value(client.build_body(&request)).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "model": "gpt-test",
                "messages": [
                    {"role": "system", "content": "be nice"},
                    {
                        "role": "user",
                        "content": [
                            {"type": "text", "text": "what is this?"},
                            {
                                "type": "image_url",
                                "image_url": {"url": "data:image/png;base64,aGVsbG8="},
                            },
                        ],
                    },
                    {"role": "assistant", "content": "hello"}
                ]
            })
        );
    }

    #[test]
    fn image_only_message_omits_the_text_part_and_empty_data() {
        let client = client();
        let empty = zf_core::ImageAttachment {
            media_type: "image/png".into(),
            data_base64: String::new(),
            artifact_id: None,
            filename: None,
        };
        let image = zf_core::ImageAttachment {
            media_type: "image/jpeg".into(),
            data_base64: "AAAA".into(),
            artifact_id: None,
            filename: None,
        };
        let request =
            CompletionRequest::new(vec![Message::user_with_images("", vec![empty, image])]);
        let value = serde_json::to_value(client.build_body(&request)).unwrap();
        assert_eq!(
            value["messages"][0],
            serde_json::json!({
                "role": "user",
                "content": [{
                    "type": "image_url",
                    "image_url": {"url": "data:image/jpeg;base64,AAAA"},
                }],
            })
        );
    }

    #[test]
    fn two_round_tool_conversation_keeps_call_and_result_shape() {
        let client = client();
        let call = ToolCall {
            call_id: "call_1".into(),
            name: "read_file".into(),
            args: serde_json::json!({"path": "a.txt"}),
        };
        let request = CompletionRequest::new(vec![
            Message::user("list files"),
            Message::assistant_with_tool_calls("looking", vec![call]),
            Message::tool_result("call_1", "boom", true),
            Message::user("thanks"),
        ]);

        let value = serde_json::to_value(client.build_body(&request)).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "model": "gpt-test",
                "messages": [
                    {"role": "user", "content": "list files"},
                    {
                        "role": "assistant",
                        "content": "looking",
                        "tool_calls": [{
                            "id": "call_1",
                            "type": "function",
                            "function": {"name": "read_file", "arguments": "{\"path\":\"a.txt\"}"}
                        }]
                    },
                    {"role": "tool", "tool_call_id": "call_1", "content": "[error] boom"},
                    {"role": "user", "content": "thanks"}
                ]
            })
        );
    }

    #[test]
    fn tools_are_omitted_when_empty_and_rendered_when_present() {
        let client = client();
        let plain = CompletionRequest::new(vec![Message::user("hi")]);
        assert_eq!(
            serde_json::to_value(client.build_body(&plain)).unwrap()["tools"],
            Value::Null
        );

        let with_tools =
            CompletionRequest::new(vec![Message::user("hi")]).with_tools(vec![ToolSpec {
                name: "read_file".into(),
                description: "Read a file".into(),
                parameters: serde_json::json!({"type": "object"}),
            }]);
        let value = serde_json::to_value(client.build_body(&with_tools)).unwrap();
        assert_eq!(
            value["tools"],
            serde_json::json!([{
                "type": "function",
                "function": {
                    "name": "read_file",
                    "description": "Read a file",
                    "parameters": {"type": "object"}
                }
            }])
        );
    }

    #[test]
    fn max_tokens_is_sent_only_when_requested() {
        let client = client();
        let plain = CompletionRequest::new(vec![Message::user("hi")]);
        assert_eq!(
            serde_json::to_value(client.build_body(&plain)).unwrap()["max_tokens"],
            Value::Null
        );

        let capped = CompletionRequest::new(vec![Message::user("hi")]).with_max_tokens(512);
        assert_eq!(
            serde_json::to_value(client.build_body(&capped)).unwrap()["max_tokens"],
            serde_json::json!(512)
        );
    }

    #[test]
    fn reasoning_effort_is_omitted_for_auto_and_absent() {
        let client = client();
        let plain = CompletionRequest::new(vec![Message::user("hi")]);
        assert_eq!(
            serde_json::to_value(client.build_body(&plain)).unwrap()["reasoning_effort"],
            Value::Null
        );
        let auto = CompletionRequest::new(vec![Message::user("hi")])
            .with_reasoning_effort(Some(ReasoningEffort::Auto));
        assert_eq!(
            serde_json::to_value(client.build_body(&auto)).unwrap()["reasoning_effort"],
            Value::Null
        );
        let off = CompletionRequest::new(vec![Message::user("hi")])
            .with_reasoning_effort(Some(ReasoningEffort::Off));
        assert_eq!(
            serde_json::to_value(client.build_body(&off)).unwrap()["reasoning_effort"],
            Value::Null
        );
    }

    #[test]
    fn reasoning_effort_maps_to_low_medium_high() {
        let client = client();
        for (effort, expected) in [
            (ReasoningEffort::Low, "low"),
            (ReasoningEffort::Medium, "medium"),
            (ReasoningEffort::High, "high"),
            (ReasoningEffort::XHigh, "xhigh"),
            (ReasoningEffort::Max, "max"),
        ] {
            let request = CompletionRequest::new(vec![Message::user("hi")])
                .with_reasoning_effort(Some(effort));
            assert_eq!(
                serde_json::to_value(client.build_body(&request)).unwrap()["reasoning_effort"],
                serde_json::json!(expected)
            );
        }
    }

    #[test]
    fn request_effort_overrides_client_default() {
        let client = client().with_reasoning_effort(Some(ReasoningEffort::Low));
        let request = CompletionRequest::new(vec![Message::user("hi")])
            .with_reasoning_effort(Some(ReasoningEffort::High));
        assert_eq!(
            serde_json::to_value(client.build_body(&request)).unwrap()["reasoning_effort"],
            serde_json::json!("high")
        );
    }

    #[test]
    fn request_carries_bearer_auth_and_endpoint() {
        let client = client();
        let body = client.build_body(&CompletionRequest::new(vec![]));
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
    fn parses_usage_including_cached_tokens() {
        let fixture = r#"{
            "choices": [{"message": {"role": "assistant", "content": "hi"}}],
            "usage": {
                "prompt_tokens": 11,
                "completion_tokens": 7,
                "total_tokens": 18,
                "prompt_tokens_details": {"cached_tokens": 3}
            }
        }"#;
        let response = OpenAiClient::parse_body(fixture).unwrap();
        assert_eq!(response.usage, Some(TokenUsage::new(11, 7, 3)));
    }

    #[test]
    fn omits_usage_when_absent_or_zero() {
        let absent = r#"{"choices":[{"message":{"content":"hi"}}]}"#;
        assert_eq!(
            OpenAiClient::parse_body(absent).unwrap().usage,
            None,
            "a response without a usage object carries no usage"
        );

        let zero = r#"{"choices":[{"message":{"content":"hi"}}],
                      "usage":{"prompt_tokens":0,"completion_tokens":0}}"#;
        assert_eq!(
            OpenAiClient::parse_body(zero).unwrap().usage,
            None,
            "an all-zero usage object is treated as absent"
        );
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

    #[test]
    fn stream_body_keeps_the_plain_body_and_adds_the_flag() {
        let client = client();
        let request = CompletionRequest::new(vec![Message::user("hi")]);

        let plain = serde_json::to_value(client.build_body(&request)).unwrap();
        let streamed = serde_json::to_value(client.build_stream_body(&request)).unwrap();

        assert_eq!(streamed["stream"], serde_json::json!(true));
        assert_eq!(
            streamed["stream_options"],
            serde_json::json!({"include_usage": true})
        );
        assert_eq!(streamed["model"], plain["model"]);
        assert_eq!(streamed["messages"], plain["messages"]);
    }

    #[test]
    fn parses_deepseek_prompt_cache_hit_tokens() {
        let fixture = r#"{
            "choices": [{"message": {"role": "assistant", "content": "hi"}}],
            "usage": {
                "prompt_tokens": 40,
                "completion_tokens": 6,
                "prompt_cache_hit_tokens": 24,
                "prompt_cache_miss_tokens": 16
            }
        }"#;
        let response = OpenAiClient::parse_body(fixture).unwrap();
        assert_eq!(response.usage, Some(TokenUsage::new(40, 6, 24)));
    }

    #[test]
    fn deepseek_cache_hit_tokens_default_when_absent_or_null() {
        let fixture = r#"{
            "choices": [{"message": {"role": "assistant", "content": "hi"}}],
            "usage": {
                "prompt_tokens": 10,
                "completion_tokens": 2,
                "prompt_cache_hit_tokens": null
            }
        }"#;
        let response = OpenAiClient::parse_body(fixture).unwrap();
        assert_eq!(response.usage, Some(TokenUsage::new(10, 2, 0)));
    }

    #[test]
    fn openai_and_deepseek_cached_sources_take_the_larger() {
        let fixture = r#"{
            "choices": [{"message": {"role": "assistant", "content": "hi"}}],
            "usage": {
                "prompt_tokens": 100,
                "completion_tokens": 5,
                "prompt_tokens_details": {"cached_tokens": 12},
                "prompt_cache_hit_tokens": 30
            }
        }"#;
        let response = OpenAiClient::parse_body(fixture).unwrap();
        assert_eq!(response.usage, Some(TokenUsage::new(100, 5, 30)));
    }
}

/// Drives one `complete_streamed` call against a local SSE server.
#[cfg(test)]
async fn stream_once(
    body: &str,
) -> (
    Result<CompletionResponse>,
    Vec<StreamDelta>,
    crate::provider::test_server::SseServer,
) {
    let server = crate::provider::test_server::SseServer::start(body).await;
    let client = local_client(server.base_url());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();

    let response = client
        .complete_streamed(CompletionRequest::new(vec![Message::user("hi")]), Some(tx))
        .await;

    let mut deltas = Vec::new();
    while let Ok(delta) = rx.try_recv() {
        deltas.push(delta);
    }
    (response, deltas, server)
}

/// A client aimed at the loopback server that ignores environment proxies.
#[cfg(test)]
fn local_client(base_url: &str) -> OpenAiClient {
    OpenAiClient {
        http: reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("build a proxy-free client"),
        api_key: "sk-test".into(),
        base_url: base_url.into(),
        model: "gpt-test".into(),
        extra_headers: Vec::new(),
        reasoning_effort: None,
    }
}

#[cfg(test)]
#[test]
fn opencode_base_url_attaches_session_header() {
    let client = OpenAiClient::new(
        "public",
        "https://opencode.ai/zen/v1",
        "deepseek-v4.1-flash",
    );
    let req = client
        .build_request(&serde_json::json!({}))
        .build()
        .expect("build request");
    let session = req
        .headers()
        .get("x-opencode-session")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert!(
        session.starts_with("ses_"),
        "expected x-opencode-session header, got `{session}`"
    );
}

#[cfg(test)]
#[test]
fn parses_explicit_null_tool_calls_and_usage_fields() {
    let body = r#"{
        "choices": [{
            "message": {
                "role": "assistant",
                "content": "hello back",
                "tool_calls": null
            }
        }],
        "usage": {
            "prompt_tokens": 12,
            "completion_tokens": 4,
            "prompt_tokens_details": { "cached_tokens": null }
        }
    }"#;
    let parsed = OpenAiClient::parse_body(body).expect("null tool_calls should parse");
    assert_eq!(parsed.content, "hello back");
    assert!(parsed.tool_calls.is_empty());
    assert_eq!(parsed.usage.unwrap().input_tokens, 12);
}

#[cfg(test)]
mod stream_tests {
    use super::*;

    const SSE: &str = concat!(
        "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\
         \"function\":{\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\
         \"function\":{\"arguments\":\"\\\"a.txt\\\"}\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":1,\"id\":\"call_2\",\
         \"function\":{\"name\":\"echo\",\"arguments\":\"{}\"}}]}}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":9,\
         \"prompt_tokens_details\":{\"cached_tokens\":5}}}\n\n",
        "data: [DONE]\n\n",
    );

    #[tokio::test]
    async fn deltas_arrive_in_order_and_assemble_into_the_response() {
        let (response, deltas, server) = stream_once(SSE).await;
        let response = response.expect("the stream must succeed");

        assert_eq!(
            deltas,
            [
                StreamDelta::Text("Hel".into()),
                StreamDelta::Text("lo".into())
            ]
        );
        assert_eq!(response.content, "Hello");
        assert_eq!(response.tool_calls.len(), 2);
        assert_eq!(response.tool_calls[0].call_id, "call_1");
        assert_eq!(response.tool_calls[0].name, "read_file");
        assert_eq!(
            response.tool_calls[0].args,
            serde_json::json!({"path": "a.txt"})
        );
        assert_eq!(response.tool_calls[1].call_id, "call_2");
        assert_eq!(response.tool_calls[1].name, "echo");
        assert_eq!(response.tool_calls[1].args, serde_json::json!({}));
        assert_eq!(response.usage, Some(TokenUsage::new(20, 9, 5)));

        let request = server.request().await;
        assert!(request.starts_with("POST /chat/completions "));
        assert!(request.contains("\"stream\":true"));
        assert!(request.contains("\"include_usage\":true"));
    }

    #[tokio::test]
    async fn a_stream_without_done_still_returns_what_arrived() {
        let body = "data: {\"choices\":[{\"delta\":{\"content\":\"tail\"}}]}\n\n";
        let (response, deltas, _) = stream_once(body).await;
        let response = response.expect("end of stream ends the call");

        assert_eq!(deltas, [StreamDelta::Text("tail".into())]);
        assert_eq!(response.content, "tail");
        assert!(response.tool_calls.is_empty());
    }

    #[tokio::test]
    async fn reasoning_content_chunks_emit_separate_reasoning_deltas() {
        let body = concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"step 1 \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"step 2\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"answer\"}}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":4}}\n\n",
            "data: [DONE]\n\n",
        );
        let (response, deltas, _) = stream_once(body).await;
        let response = response.expect("stream must succeed");

        assert_eq!(
            deltas,
            [
                StreamDelta::Reasoning("step 1 ".into()),
                StreamDelta::Reasoning("step 2".into()),
                StreamDelta::Text("answer".into()),
            ]
        );
        // Reasoning never leaks into the assembled assistant content.
        assert_eq!(response.content, "answer");
    }

    #[tokio::test]
    async fn reasoning_field_alias_also_emits_reasoning_deltas() {
        let body = concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning\":\"think\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n",
            "data: [DONE]\n\n",
        );
        let (response, deltas, _) = stream_once(body).await;
        assert_eq!(response.unwrap().content, "ok");
        assert_eq!(
            deltas,
            [
                StreamDelta::Reasoning("think".into()),
                StreamDelta::Text("ok".into()),
            ]
        );
    }

    #[tokio::test]
    async fn a_malformed_frame_is_reported_as_a_model_error() {
        let body = "data: {not json}\n\n";
        let (response, deltas, _) = stream_once(body).await;

        assert!(response.is_err());
        assert!(deltas.is_empty());
    }

    #[tokio::test]
    async fn invalid_accumulated_arguments_are_reported_with_the_call_id() {
        let body = concat!(
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_9\",\
             \"function\":{\"name\":\"read_file\",\"arguments\":\"{oops\"}}]}}]}\n\n",
            "data: [DONE]\n\n",
        );
        let (response, _, _) = stream_once(body).await;

        let error = response.expect_err("broken arguments must fail");
        assert!(error.to_string().contains("call_9"));
    }
}
