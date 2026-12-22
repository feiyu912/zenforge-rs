//! Anthropic Messages API provider.

use std::collections::BTreeMap;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use zf_core::{Message, Result, Role, TokenUsage, ToolCall, ToolSpec, ZfError};

use crate::provider::send_with_retry;
use crate::sse::SseParser;
use crate::{CompletionRequest, CompletionResponse, ModelClient, ReasoningEffort, StreamDelta};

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
    reasoning_effort: Option<ReasoningEffort>,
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
            reasoning_effort: None,
        }
    }

    /// Sets the client-wide default reasoning effort. A request's own
    /// `reasoning_effort` takes precedence when set.
    pub fn with_reasoning_effort(mut self, effort: Option<ReasoningEffort>) -> Self {
        self.reasoning_effort = effort;
        self
    }

    fn messages_url(&self) -> String {
        format!("{}/v1/messages", self.base_url)
    }

    /// Renders one completion request as a `POST /v1/messages` body.
    ///
    /// System turns are lifted to the top-level `system` string. The tool
    /// protocol uses content blocks: an assistant turn with calls becomes
    /// `text` (when non-empty) plus one `tool_use` block per call, and a
    /// contiguous run of tool results becomes a *single* `user` turn holding
    /// one `tool_result` block per call, in call order. The Messages API
    /// rejects consecutive same-role turns, so a run that answered several
    /// `tool_use` blocks must not be emitted as one user turn each.
    pub(crate) fn build_body(&self, request: &CompletionRequest) -> Value {
        let system_parts: Vec<&str> = request
            .messages
            .iter()
            .filter(|message| message.role == Role::System && !message.content.is_empty())
            .map(|message| message.content.as_str())
            .collect();

        let mut messages = Vec::with_capacity(request.messages.len());
        // Blocks of the tool-result run currently being accumulated.
        let mut pending_results: Option<Vec<Value>> = None;

        for message in request.messages.iter().filter(|m| m.role != Role::System) {
            match (message.role == Role::Tool, message.tool_call_id.as_deref()) {
                (true, Some(call_id)) => {
                    pending_results
                        .get_or_insert_with(Vec::new)
                        .push(tool_result_block(call_id, message));
                }
                // Any other turn closes the open run first; an unaddressed
                // tool result degrades to the plain text turn it always was.
                _ => {
                    flush_tool_results(&mut messages, &mut pending_results);
                    messages.push(message_body(message));
                }
            }
        }
        flush_tool_results(&mut messages, &mut pending_results);

        let mut body = json!({
            "model": self.model,
            "max_tokens": request.max_tokens.unwrap_or(MAX_TOKENS),
            "messages": messages,
        });

        if !system_parts.is_empty() {
            let joined = system_parts.join("\n\n");
            match request.cache_prefix_bytes {
                Some(prefix_bytes) => {
                    body["system"] = system_with_cache_breakpoint(&joined, prefix_bytes)
                }
                None => body["system"] = json!(joined),
            }
        }
        if !request.tools.is_empty() {
            body["tools"] = json!(request.tools.iter().map(tool_body).collect::<Vec<Value>>());
        }
        let effort = request.reasoning_effort.or(self.reasoning_effort);
        if let Some(budget) = effort.and_then(ReasoningEffort::anthropic_budget) {
            // The API requires `max_tokens` to exceed the thinking budget.
            let max_tokens = request.max_tokens.unwrap_or(MAX_TOKENS).max(budget + 1);
            body["max_tokens"] = json!(max_tokens);
            body["thinking"] = json!({"type": "enabled", "budget_tokens": budget});
        }
        body
    }

    /// [`Self::build_body`] plus the `stream` flag, which is what makes the
    /// endpoint answer with `text/event-stream` instead of one JSON document.
    pub(crate) fn build_stream_body(&self, request: &CompletionRequest) -> Value {
        let mut body = self.build_body(request);
        body["stream"] = json!(true);
        body
    }

    fn build_request(&self, body: &Value) -> reqwest::RequestBuilder {
        self.http
            .post(self.messages_url())
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", API_VERSION)
            .json(body)
    }

    fn parse_body(body: &str) -> Result<CompletionResponse> {
        let response: MessagesResponse = serde_json::from_str(body)
            .map_err(|err| ZfError::Model(format!("anthropic returned invalid JSON: {err}")))?;

        let usage = response.usage.and_then(UsageBlock::into_token_usage);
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
            usage,
        })
    }
}

#[async_trait]
impl ModelClient for AnthropicClient {
    async fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse> {
        let body = self.build_body(&request);
        // 429/5xx/connect errors retry inside; 400/401/403 fail at once.
        let response = send_with_retry("anthropic", || self.build_request(&body)).await?;
        let text = response
            .text()
            .await
            .map_err(|err| ZfError::Model(format!("anthropic response read failed: {err}")))?;
        Self::parse_body(&text)
    }

    async fn complete_streamed(
        &self,
        request: CompletionRequest,
        delta: Option<tokio::sync::mpsc::UnboundedSender<StreamDelta>>,
    ) -> Result<CompletionResponse> {
        let body = self.build_stream_body(&request);
        // The handshake retries exactly like `complete`: a 429, 5xx or connect
        // failure happens before any body byte is consumed, so no delta has
        // reached the caller and replaying the request is unobservable.
        // Everything after this point is deliberately not retried -- a failure
        // mid-stream is returned as-is, because a second attempt would re-send
        // slices the caller has already seen.
        let response = send_with_retry("anthropic", || self.build_request(&body)).await?;

        let mut parser = SseParser::new();
        let mut content = String::new();
        let mut calls: BTreeMap<u32, PendingToolUse> = BTreeMap::new();
        let mut usage = UsageAccumulator::default();
        let mut response = response;
        let mut finished = false;

        // `chunk()` yields whatever the transport has buffered, so one event
        // may arrive split across chunks and several may share one.
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|err| ZfError::Model(format!("anthropic stream read failed: {err}")))?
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
            usage: usage.finish(),
        })
    }
}

/// One `tool_use` block reassembled from its stream events.
#[derive(Debug, Default)]
struct PendingToolUse {
    call_id: String,
    name: String,
    /// Concatenated `input_json_delta.partial_json` fragments; the block is
    /// only valid JSON once the stream stops appending to it.
    input: String,
}

impl PendingToolUse {
    /// Turns the accumulated fragments into a [`ToolCall`], parsing the input
    /// with the same rules as the non-streaming path.
    fn finish(self) -> Result<ToolCall> {
        let args = if self.input.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&self.input).map_err(|err| {
                ZfError::Model(format!(
                    "anthropic tool call `{}` carried invalid input: {err}",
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

/// Applies one `data:` payload, returning `true` once `message_stop` was seen.
///
/// A `content_block_start` of type `tool_use` is the only event carrying the
/// call id and name; the `input_json_delta` events that follow carry input
/// fragments keyed by the same block index, which is what lets them be
/// reassembled even when text and tool blocks interleave.
fn apply_stream_frame(
    payload: &str,
    content: &mut String,
    calls: &mut BTreeMap<u32, PendingToolUse>,
    usage: &mut UsageAccumulator,
    delta: Option<&tokio::sync::mpsc::UnboundedSender<StreamDelta>>,
) -> Result<bool> {
    let event: StreamEvent = serde_json::from_str(payload)
        .map_err(|err| ZfError::Model(format!("anthropic stream frame was not JSON: {err}")))?;

    match event {
        StreamEvent::MessageStart {
            message: Some(message),
        } => {
            if let Some(block) = message.usage {
                usage.absorb(&block);
            }
        }
        StreamEvent::MessageDelta { usage: Some(block) } => usage.absorb(&block),
        StreamEvent::ContentBlockStart {
            index,
            content_block: Some(StartedBlock::ToolUse { id, name }),
        } => {
            let call = calls.entry(index).or_default();
            call.call_id = id;
            call.name = name;
        }
        StreamEvent::ContentBlockDelta {
            delta: Some(BlockDelta::TextDelta { text }),
            ..
        } => {
            if !text.is_empty() {
                content.push_str(&text);
                if let Some(delta) = delta {
                    // A closed receiver only means the caller stopped listening.
                    let _ = delta.send(StreamDelta::Text(text));
                }
            }
        }
        StreamEvent::ContentBlockDelta {
            delta: Some(BlockDelta::ThinkingDelta { thinking }),
            ..
        } => {
            if !thinking.is_empty()
                && let Some(delta) = delta
            {
                let _ = delta.send(StreamDelta::Reasoning(thinking));
            }
        }
        StreamEvent::ContentBlockDelta {
            index,
            delta: Some(BlockDelta::InputJsonDelta { partial_json }),
        } => {
            calls
                .entry(index)
                .or_default()
                .input
                .push_str(&partial_json);
        }
        StreamEvent::MessageStop => return Ok(true),
        // ping, content_block_stop and unknown event types carry nothing this
        // adapter needs.
        _ => {}
    }

    Ok(false)
}

/// Renders the top-level `system` field as Anthropic system content blocks
/// with an ephemeral `cache_control` breakpoint at `prefix_bytes`.
///
/// The breakpoint must sit on a block boundary, so the joined system text is
/// split at the last char boundary not past `prefix_bytes`; a zero or
/// out-of-range offset places the breakpoint on the whole text.
fn system_with_cache_breakpoint(system: &str, prefix_bytes: usize) -> Value {
    let end = prefix_bytes.min(system.len());
    let mut split = end;
    while split > 0 && !system.is_char_boundary(split) {
        split -= 1;
    }
    let (prefix, tail) = system.split_at(split);

    let mut blocks = Vec::with_capacity(2);
    blocks.push(json!({
        "type": "text",
        "text": prefix,
        "cache_control": {"type": "ephemeral"},
    }));
    if !tail.is_empty() {
        blocks.push(json!({"type": "text", "text": tail}));
    }
    Value::Array(blocks)
}

/// Appends the accumulated tool-result run as one `user` turn and clears it.
fn flush_tool_results(messages: &mut Vec<Value>, pending: &mut Option<Vec<Value>>) {
    if let Some(blocks) = pending.take() {
        messages.push(json!({"role": "user", "content": blocks}));
    }
}

/// One `tool_result` content block addressing an assistant `tool_use` id.
fn tool_result_block(call_id: &str, message: &Message) -> Value {
    json!({
        "type": "tool_result",
        "tool_use_id": call_id,
        "content": [{"type": "text", "text": message.content}],
        "is_error": message.is_error,
    })
}

/// Maps one non-aggregated conversation turn onto the Messages API schema.
/// Addressed tool results are merged by [`AnthropicClient::build_body`]; the
/// `Role::Tool` arm here only covers a result without a `tool_call_id`, which
/// cannot be addressed by `tool_use_id` and degrades to a plain text turn.
fn message_body(message: &Message) -> Value {
    match message.role {
        Role::Assistant if !message.tool_calls.is_empty() => {
            let mut blocks = Vec::with_capacity(message.tool_calls.len() + 1);
            if !message.content.is_empty() {
                blocks.push(json!({"type": "text", "text": message.content}));
            }
            blocks.extend(message.tool_calls.iter().map(|call| {
                json!({
                    "type": "tool_use",
                    "id": call.call_id,
                    "name": call.name,
                    "input": call.args,
                })
            }));
            json!({"role": "assistant", "content": blocks})
        }
        Role::Tool => json!({"role": "user", "content": tool_text(message)}),
        _ if !message.images.is_empty() => {
            let mut blocks: Vec<Value> = message
                .images
                .iter()
                .filter(|image| !image.data_base64.is_empty())
                .map(|image| {
                    json!({
                        "type": "image",
                        "source": {
                            "type": "base64",
                            "media_type": image.media_type,
                            "data": image.data_base64,
                        },
                    })
                })
                .collect();
            if !message.content.is_empty() {
                blocks.push(json!({"type": "text", "text": message.content}));
            }
            json!({"role": api_role(&message.role), "content": blocks})
        }
        _ => json!({"role": api_role(&message.role), "content": message.content}),
    }
}

fn tool_text(message: &Message) -> String {
    if message.is_error {
        format!("[error] {}", message.content)
    } else {
        message.content.clone()
    }
}

fn tool_body(spec: &ToolSpec) -> Value {
    json!({
        "name": spec.name,
        "description": spec.description,
        "input_schema": spec.parameters,
    })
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

#[derive(Debug, Deserialize)]
struct MessagesResponse {
    #[serde(default)]
    content: Vec<ContentBlock>,
    #[serde(default)]
    usage: Option<UsageBlock>,
}

/// The `usage` object Anthropic returns on a message and inside the
/// `message_start` / `message_delta` stream events.
///
/// `input_tokens` counts only the non-cached prompt, so the full prompt is
/// `input + cache_creation + cache_read`; [`UsageBlock::into_token_usage`]
/// folds that into the provider-neutral [`TokenUsage`].
#[derive(Debug, Default, Deserialize)]
struct UsageBlock {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    cache_read_input_tokens: u64,
    #[serde(default)]
    cache_creation_input_tokens: u64,
}

impl UsageBlock {
    fn into_token_usage(self) -> Option<TokenUsage> {
        let input = self
            .input_tokens
            .saturating_add(self.cache_read_input_tokens)
            .saturating_add(self.cache_creation_input_tokens);
        if input == 0 && self.output_tokens == 0 {
            return None;
        }
        Some(TokenUsage::new(
            input,
            self.output_tokens,
            self.cache_read_input_tokens,
        ))
    }
}

/// Folds partial stream usage frames: `message_start` carries the input
/// counts and `message_delta` the final output count.
#[derive(Debug, Default)]
struct UsageAccumulator {
    block: UsageBlock,
    seen: bool,
}

impl UsageAccumulator {
    fn absorb(&mut self, frame: &UsageBlock) {
        for (slot, value) in [
            (&mut self.block.input_tokens, frame.input_tokens),
            (&mut self.block.output_tokens, frame.output_tokens),
            (
                &mut self.block.cache_read_input_tokens,
                frame.cache_read_input_tokens,
            ),
            (
                &mut self.block.cache_creation_input_tokens,
                frame.cache_creation_input_tokens,
            ),
        ] {
            if value > 0 {
                *slot = value;
                self.seen = true;
            }
        }
    }

    fn finish(self) -> Option<TokenUsage> {
        if !self.seen {
            return None;
        }
        self.block.into_token_usage()
    }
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

/// One `data:` frame of a streamed message.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum StreamEvent {
    MessageStart {
        #[serde(default)]
        message: Option<StartedMessage>,
    },
    MessageDelta {
        #[serde(default)]
        usage: Option<UsageBlock>,
    },
    ContentBlockStart {
        #[serde(default)]
        index: u32,
        #[serde(default)]
        content_block: Option<StartedBlock>,
    },
    ContentBlockDelta {
        #[serde(default)]
        index: u32,
        #[serde(default)]
        delta: Option<BlockDelta>,
    },
    MessageStop,
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize)]
struct StartedMessage {
    #[serde(default)]
    usage: Option<UsageBlock>,
}

/// The block announced by `content_block_start`; only `tool_use` carries an
/// identity worth keeping.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum StartedBlock {
    ToolUse {
        id: String,
        name: String,
    },
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum BlockDelta {
    TextDelta {
        #[serde(default)]
        text: String,
    },
    ThinkingDelta {
        #[serde(default)]
        thinking: String,
    },
    InputJsonDelta {
        #[serde(default)]
        partial_json: String,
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
        let request = CompletionRequest::new(vec![
            Message::system("first rule"),
            Message::user("hi"),
            Message::system("second rule"),
            Message::assistant("hello"),
            Message::tool("result"),
        ]);

        let value = serde_json::to_value(client.build_body(&request)).unwrap();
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
    fn user_images_render_as_base64_image_blocks() {
        let client = client();
        let image = zf_core::ImageAttachment {
            media_type: "image/png".into(),
            data_base64: "aGVsbG8=".into(),
            artifact_id: None,
            filename: Some("shot.png".into()),
        };
        let request = CompletionRequest::new(vec![
            Message::user_with_images("what is this?", vec![image]),
            Message::assistant("hello"),
        ]);
        let value = serde_json::to_value(client.build_body(&request)).unwrap();
        assert_eq!(
            value["messages"],
            serde_json::json!([
                {
                    "role": "user",
                    "content": [
                        {
                            "type": "image",
                            "source": {
                                "type": "base64",
                                "media_type": "image/png",
                                "data": "aGVsbG8=",
                            },
                        },
                        {"type": "text", "text": "what is this?"},
                    ],
                },
                {"role": "assistant", "content": "hello"},
            ])
        );
    }

    #[test]
    fn image_only_message_has_no_text_block_and_skips_empty_data() {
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
                    "type": "image",
                    "source": {"type": "base64", "media_type": "image/jpeg", "data": "AAAA"},
                }],
            })
        );
    }

    #[test]
    fn two_round_tool_conversation_uses_tool_use_and_tool_result_blocks() {
        let client = client();
        let call = ToolCall {
            call_id: "toolu_1".into(),
            name: "read_file".into(),
            args: serde_json::json!({"path": "a.txt"}),
        };
        let request = CompletionRequest::new(vec![
            Message::user("list files"),
            Message::assistant_with_tool_calls("looking", vec![call]),
            Message::tool_result("toolu_1", "boom", true),
            Message::user("thanks"),
        ]);

        let value = serde_json::to_value(client.build_body(&request)).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "model": "claude-test",
                "max_tokens": 1024,
                "messages": [
                    {"role": "user", "content": "list files"},
                    {
                        "role": "assistant",
                        "content": [
                            {"type": "text", "text": "looking"},
                            {"type": "tool_use", "id": "toolu_1", "name": "read_file", "input": {"path": "a.txt"}}
                        ]
                    },
                    {
                        "role": "user",
                        "content": [{
                            "type": "tool_result",
                            "tool_use_id": "toolu_1",
                            "content": [{"type": "text", "text": "boom"}],
                            "is_error": true
                        }]
                    },
                    {"role": "user", "content": "thanks"}
                ]
            })
        );
    }

    #[test]
    fn consecutive_tool_results_merge_into_one_user_turn() {
        let client = client();
        let call_one = ToolCall {
            call_id: "call-1".into(),
            name: "read_file".into(),
            args: serde_json::json!({"path": "a.txt"}),
        };
        let call_two = ToolCall {
            call_id: "call-2".into(),
            name: "read_file".into(),
            args: serde_json::json!({"path": "b.txt"}),
        };
        let request = CompletionRequest::new(vec![
            Message::user("read both"),
            Message::assistant_with_tool_calls("", vec![call_one, call_two]),
            Message::tool_result("call-1", "A", false),
            Message::tool_result("call-2", "B", true),
        ]);

        let value = serde_json::to_value(client.build_body(&request)).unwrap();
        let messages = value["messages"].as_array().unwrap();
        // The assistant turn plus exactly one merged user turn answer both calls.
        assert_eq!(messages.len(), 3);
        let merged = &messages[2];
        assert_eq!(merged["role"], "user");
        let blocks = merged["content"].as_array().unwrap();
        assert_eq!(blocks.len(), 2);

        let ids: Vec<&str> = blocks
            .iter()
            .map(|block| block["tool_use_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["call-1", "call-2"]);

        assert_eq!(
            blocks[0],
            serde_json::json!({
                "type": "tool_result",
                "tool_use_id": "call-1",
                "content": [{"type": "text", "text": "A"}],
                "is_error": false
            })
        );
        assert_eq!(
            blocks[1],
            serde_json::json!({
                "type": "tool_result",
                "tool_use_id": "call-2",
                "content": [{"type": "text", "text": "B"}],
                "is_error": true
            })
        );
    }

    #[test]
    fn tool_results_split_by_an_assistant_turn_merge_per_segment() {
        let client = client();
        let first = ToolCall {
            call_id: "call-1".into(),
            name: "echo".into(),
            args: serde_json::json!({}),
        };
        let second = ToolCall {
            call_id: "call-2".into(),
            name: "echo".into(),
            args: serde_json::json!({}),
        };
        let request = CompletionRequest::new(vec![
            Message::assistant_with_tool_calls("", vec![first]),
            Message::tool_result("call-1", "one", false),
            Message::assistant_with_tool_calls("again", vec![second]),
            Message::tool_result("call-2", "two", false),
        ]);

        let value = serde_json::to_value(client.build_body(&request)).unwrap();
        let messages = value["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 4);

        let first_user = &messages[1];
        assert_eq!(first_user["role"], "user");
        let first_blocks = first_user["content"].as_array().unwrap();
        assert_eq!(first_blocks.len(), 1);
        assert_eq!(first_blocks[0]["tool_use_id"], "call-1");

        let second_user = &messages[3];
        assert_eq!(second_user["role"], "user");
        let second_blocks = second_user["content"].as_array().unwrap();
        assert_eq!(second_blocks.len(), 1);
        assert_eq!(second_blocks[0]["tool_use_id"], "call-2");
    }

    #[test]
    fn empty_assistant_content_is_dropped_from_tool_call_blocks() {
        let client = client();
        let call = ToolCall {
            call_id: "toolu_1".into(),
            name: "echo".into(),
            args: serde_json::json!({}),
        };
        let request =
            CompletionRequest::new(vec![Message::assistant_with_tool_calls("", vec![call])]);

        let value = serde_json::to_value(client.build_body(&request)).unwrap();
        assert_eq!(
            value["messages"],
            serde_json::json!([{
                "role": "assistant",
                "content": [{"type": "tool_use", "id": "toolu_1", "name": "echo", "input": {}}]
            }])
        );
    }

    #[test]
    fn tools_are_omitted_when_empty_and_use_input_schema_when_present() {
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
                "name": "read_file",
                "description": "Read a file",
                "input_schema": {"type": "object"}
            }])
        );
    }

    #[test]
    fn max_tokens_defaults_and_can_be_overridden() {
        let client = client();
        let plain = CompletionRequest::new(vec![Message::user("hi")]);
        assert_eq!(
            serde_json::to_value(client.build_body(&plain)).unwrap()["max_tokens"],
            serde_json::json!(MAX_TOKENS)
        );

        let capped = CompletionRequest::new(vec![Message::user("hi")]).with_max_tokens(4096);
        assert_eq!(
            serde_json::to_value(client.build_body(&capped)).unwrap()["max_tokens"],
            serde_json::json!(4096)
        );
    }

    #[test]
    fn system_field_is_omitted_without_system_messages() {
        let client = client();
        let request = CompletionRequest::new(vec![Message::user("hi")]);

        let value = serde_json::to_value(client.build_body(&request)).unwrap();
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
    fn reasoning_effort_maps_to_thinking_budget_with_larger_max_tokens() {
        let client = client();
        for (effort, budget) in [
            (ReasoningEffort::Low, 1024),
            (ReasoningEffort::Medium, 4096),
            (ReasoningEffort::High, 16384),
            (ReasoningEffort::XHigh, 32768),
            (ReasoningEffort::Max, 65536),
        ] {
            let request = CompletionRequest::new(vec![Message::user("hi")])
                .with_reasoning_effort(Some(effort));
            let value = serde_json::to_value(client.build_body(&request)).unwrap();
            assert_eq!(
                value["thinking"],
                serde_json::json!({"type": "enabled", "budget_tokens": budget})
            );
            let max_tokens = value["max_tokens"].as_u64().unwrap();
            assert!(
                max_tokens > budget as u64,
                "max_tokens {max_tokens} must exceed budget {budget}"
            );
        }
    }

    #[test]
    fn auto_or_absent_effort_omits_thinking() {
        let client = client();
        let plain = CompletionRequest::new(vec![Message::user("hi")]);
        let value = serde_json::to_value(client.build_body(&plain)).unwrap();
        assert_eq!(value["thinking"], Value::Null);
        assert_eq!(value["max_tokens"], serde_json::json!(MAX_TOKENS));

        let auto = CompletionRequest::new(vec![Message::user("hi")])
            .with_reasoning_effort(Some(ReasoningEffort::Auto));
        assert_eq!(
            serde_json::to_value(client.build_body(&auto)).unwrap()["thinking"],
            Value::Null
        );

        let off = CompletionRequest::new(vec![Message::user("hi")])
            .with_reasoning_effort(Some(ReasoningEffort::Off));
        let value = serde_json::to_value(client.build_body(&off)).unwrap();
        assert_eq!(value["thinking"], Value::Null);
        assert_eq!(value["max_tokens"], serde_json::json!(MAX_TOKENS));
    }

    #[test]
    fn client_default_effort_applies_and_request_override_wins() {
        let client = client().with_reasoning_effort(Some(ReasoningEffort::Medium));
        let plain = CompletionRequest::new(vec![Message::user("hi")]);
        assert_eq!(
            serde_json::to_value(client.build_body(&plain)).unwrap()["thinking"]["budget_tokens"],
            serde_json::json!(4096)
        );
        let overridden = CompletionRequest::new(vec![Message::user("hi")])
            .with_reasoning_effort(Some(ReasoningEffort::High));
        assert_eq!(
            serde_json::to_value(client.build_body(&overridden)).unwrap()["thinking"]["budget_tokens"],
            serde_json::json!(16384)
        );
    }

    #[test]
    fn request_carries_api_key_version_and_endpoint() {
        let client = client();
        let body = client.build_body(&CompletionRequest::new(vec![]));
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
    fn parses_usage_folding_cache_into_the_prompt() {
        let fixture = r#"{
            "content": [{"type": "text", "text": "hi"}],
            "usage": {
                "input_tokens": 11,
                "output_tokens": 7,
                "cache_read_input_tokens": 3,
                "cache_creation_input_tokens": 2
            }
        }"#;
        let response = AnthropicClient::parse_body(fixture).unwrap();
        // 11 uncached + 3 cache-read + 2 cache-creation = 16 prompt tokens,
        // with 3 of them reported as cache reads.
        assert_eq!(response.usage, Some(TokenUsage::new(16, 7, 3)));
    }

    #[test]
    fn omits_usage_when_absent() {
        let response = AnthropicClient::parse_body(r#"{"content": []}"#).unwrap();
        assert_eq!(response.usage, None);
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

    #[test]
    fn stream_body_keeps_the_plain_body_and_adds_the_flag() {
        let client = client();
        let request = CompletionRequest::new(vec![Message::user("hi")]);

        let plain = serde_json::to_value(client.build_body(&request)).unwrap();
        let streamed = serde_json::to_value(client.build_stream_body(&request)).unwrap();

        assert_eq!(streamed["stream"], serde_json::json!(true));
        assert_eq!(streamed["model"], plain["model"]);
        assert_eq!(streamed["messages"], plain["messages"]);
    }

    #[test]
    fn cache_prefix_bytes_emits_ephemeral_system_blocks() {
        let client = client();
        // "prefix" is 6 bytes followed by "\n\n" + "tail".
        let request =
            CompletionRequest::new(vec![Message::system("prefix\n\ntail"), Message::user("hi")])
                .with_cache_prefix_bytes(6);

        let value = serde_json::to_value(client.build_body(&request)).unwrap();
        assert_eq!(
            value["system"],
            serde_json::json!([
                {"type": "text", "text": "prefix", "cache_control": {"type": "ephemeral"}},
                {"type": "text", "text": "\n\ntail"},
            ])
        );
    }

    #[test]
    fn cache_breakpoint_at_whole_system_text_emits_one_block() {
        let client = client();
        let request =
            CompletionRequest::new(vec![Message::system("all of it"), Message::user("hi")])
                .with_cache_prefix_bytes(9);

        let value = serde_json::to_value(client.build_body(&request)).unwrap();
        assert_eq!(
            value["system"],
            serde_json::json!([
                {"type": "text", "text": "all of it", "cache_control": {"type": "ephemeral"}},
            ])
        );
    }

    #[test]
    fn cache_breakpoint_splits_on_a_char_boundary() {
        let client = client();
        // "é" is two bytes; requesting a split inside it backs up to the start.
        let request = CompletionRequest::new(vec![Message::system("éx"), Message::user("hi")])
            .with_cache_prefix_bytes(1);

        let value = serde_json::to_value(client.build_body(&request)).unwrap();
        assert_eq!(
            value["system"],
            serde_json::json!([
                {"type": "text", "text": "", "cache_control": {"type": "ephemeral"}},
                {"type": "text", "text": "éx"},
            ])
        );
    }

    #[test]
    fn absent_cache_prefix_keeps_plain_system_string() {
        let client = client();
        let request = CompletionRequest::new(vec![Message::system("plain"), Message::user("hi")]);
        let value = serde_json::to_value(client.build_body(&request)).unwrap();
        assert_eq!(value["system"], serde_json::json!("plain"));
    }
}

/// A client aimed at the loopback server that ignores environment proxies.
#[cfg(test)]
fn local_client(base_url: &str) -> AnthropicClient {
    AnthropicClient {
        http: reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("build a proxy-free client"),
        api_key: "sk-ant-test".into(),
        base_url: base_url.into(),
        model: "claude-test".into(),
        reasoning_effort: None,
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

#[cfg(test)]
mod stream_tests {
    use super::*;

    const SSE: &str = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"content\":[],\
         \"usage\":{\"input_tokens\":12,\"cache_read_input_tokens\":4,\"output_tokens\":1}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\
         \"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\
         \"delta\":{\"type\":\"text_delta\",\"text\":\"Hel\"}}\n\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\
         \"delta\":{\"type\":\"text_delta\",\"text\":\"lo\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":1,\
         \"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\
         \"name\":\"read_file\",\"input\":{}}}\n\n",
        "data: {\"type\":\"content_block_delta\",\"index\":1,\
         \"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\"}}\n\n",
        "data: {\"type\":\"content_block_delta\",\"index\":1,\
         \"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"\\\"a.txt\\\"}\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\
         \"usage\":{\"output_tokens\":8}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n",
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
        assert_eq!(response.tool_calls.len(), 1);
        assert_eq!(response.tool_calls[0].call_id, "toolu_1");
        assert_eq!(response.tool_calls[0].name, "read_file");
        assert_eq!(
            response.tool_calls[0].args,
            serde_json::json!({"path": "a.txt"})
        );
        // message_start carried 12 uncached + 4 cache-read input tokens and
        // message_delta upgraded the output count from 1 to 8.
        assert_eq!(response.usage, Some(TokenUsage::new(16, 8, 4)));

        let request = server.request().await;
        assert!(request.starts_with("POST /v1/messages "));
        assert!(request.contains("\"stream\":true"));
    }

    #[tokio::test]
    async fn a_stream_without_message_stop_still_returns_what_arrived() {
        let body = "data: {\"type\":\"content_block_delta\",\"index\":0,\
                    \"delta\":{\"type\":\"text_delta\",\"text\":\"tail\"}}\n\n";
        let (response, deltas, _) = stream_once(body).await;
        let response = response.expect("end of stream ends the call");

        assert_eq!(deltas, [StreamDelta::Text("tail".into())]);
        assert_eq!(response.content, "tail");
    }

    #[tokio::test]
    async fn thinking_delta_emits_separate_reasoning_deltas() {
        let body = concat!(
            "data: {\"type\":\"content_block_delta\",\"index\":0,\
             \"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"hmm \"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\
             \"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"ok\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\
             \"delta\":{\"type\":\"text_delta\",\"text\":\"final\"}}\n\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        );
        let (response, deltas, _) = stream_once(body).await;
        let response = response.expect("stream must succeed");

        assert_eq!(
            deltas,
            [
                StreamDelta::Reasoning("hmm ".into()),
                StreamDelta::Reasoning("ok".into()),
                StreamDelta::Text("final".into()),
            ]
        );
        // Thinking never leaks into the assembled assistant content.
        assert_eq!(response.content, "final");
    }

    #[tokio::test]
    async fn a_malformed_frame_is_reported_as_a_model_error() {
        let (response, deltas, _) = stream_once("data: {not json}\n\n").await;

        assert!(response.is_err());
        assert!(deltas.is_empty());
    }

    #[tokio::test]
    async fn invalid_accumulated_input_is_reported_with_the_call_id() {
        let body = concat!(
            "data: {\"type\":\"content_block_start\",\"index\":0,\
             \"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_9\",\
             \"name\":\"read_file\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\
             \"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{oops\"}}\n\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        );
        let (response, _, _) = stream_once(body).await;

        let error = response.expect_err("broken input must fail");
        assert!(error.to_string().contains("toolu_9"));
    }
}
