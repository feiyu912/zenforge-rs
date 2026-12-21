//! Small shared client for OpenAI-compatible `/v1/chat/completions` vision
//! endpoints, used by both the HTTP perception and HTTP policy backends.

use std::time::Duration;

use serde_json::{Value, json};

use crate::vla::encode_base64;

/// Normalizes an endpoint into a `/v1/chat/completions` URL.
pub(crate) fn chat_completions_url(endpoint: &str) -> String {
    let trimmed = endpoint.trim().trim_end_matches('/');
    if trimmed.ends_with("/chat/completions") {
        trimmed.to_string()
    } else if trimmed.ends_with("/v1") {
        format!("{trimmed}/chat/completions")
    } else {
        format!("{trimmed}/v1/chat/completions")
    }
}

/// Returns `true` when `url` targets the OpenCode gateway, which requires an
/// `x-opencode-session` header and benefits from explicit thinking opt-out.
pub(crate) fn is_opencode_endpoint(url: &str) -> bool {
    url.to_ascii_lowercase().contains("opencode.ai")
}

/// Fresh `x-opencode-session` value pinned once per client by [`build_client_for_endpoint`].
fn opencode_session_value() -> String {
    format!("ses_{}", uuid::Uuid::now_v7().simple())
}

/// Builds a bounded HTTP client for one VLM backend, pinning a stable OpenCode
/// session per client so concurrent frames keep KV-cache routing affinity.
pub(crate) fn build_client_for_endpoint(timeout_ms: u64, endpoint: &str) -> reqwest::Client {
    let mut builder = reqwest::Client::builder()
        .user_agent("zenforge/0.1")
        .timeout(Duration::from_millis(timeout_ms.max(1)));
    if is_opencode_endpoint(endpoint) {
        let mut headers = reqwest::header::HeaderMap::new();
        if let Ok(value) = reqwest::header::HeaderValue::from_str(&opencode_session_value()) {
            headers.insert("x-opencode-session", value);
        }
        builder = builder.default_headers(headers);
    }
    builder.build().unwrap_or_else(|_| reqwest::Client::new())
}

/// Builds the request body for one chat-completions call.
fn build_chat_body(
    url: &str,
    model: &str,
    max_tokens: u32,
    system: &str,
    user_content: Vec<Value>,
    stream: bool,
    thinking: bool,
) -> Value {
    let mut body = json!({
        "model": model,
        "temperature": 0,
        "max_tokens": max_tokens,
        "messages": [
            { "role": "system", "content": system },
            { "role": "user", "content": user_content }
        ]
    });
    if stream {
        body["stream"] = json!(true);
    }
    if is_opencode_endpoint(url) {
        if thinking {
            body["reasoning_effort"] = json!("low");
        } else {
            body["thinking"] = json!({ "type": "disabled" });
            body["reasoning_effort"] = json!("none");
        }
    }
    body
}

/// Returns the `data:` URL media type for a raw image payload, sniffing JPEG
/// (`FF D8 FF`) from magic bytes and otherwise assuming PNG.
fn image_media_type(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else {
        "image/png"
    }
}

/// Builds the `data:image/...;base64,...` URL for `bytes` using [`image_media_type`].
pub(crate) fn image_data_url(bytes: &[u8]) -> String {
    format!(
        "data:{};base64,{}",
        image_media_type(bytes),
        encode_base64(bytes)
    )
}

/// Sends one system + user message (with an optional PNG/JPEG screenshot) and
/// returns the assistant text content.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn post_chat(
    client: &reqwest::Client,
    endpoint: &str,
    api_key: Option<&str>,
    model: &str,
    system: &str,
    user_text: &str,
    image_png: Option<&[u8]>,
    max_tokens: u32,
    thinking: bool,
) -> std::result::Result<String, String> {
    let mut user_content = vec![json!({ "type": "text", "text": user_text })];
    if let Some(png) = image_png
        && !png.is_empty()
    {
        user_content.push(json!({
            "type": "image_url",
            "image_url": { "url": image_data_url(png) }
        }));
    }
    let url = chat_completions_url(endpoint);
    let body = build_chat_body(
        &url,
        model,
        max_tokens,
        system,
        user_content,
        false,
        thinking,
    );
    let mut request = client.post(&url).json(&body);
    if let Some(key) = api_key.filter(|key| !key.is_empty()) {
        request = request.bearer_auth(key);
    }
    let response = request
        .send()
        .await
        .map_err(|error| format!("chat completions request failed: {error}"))?;
    let status = response.status();
    let raw = response
        .text()
        .await
        .map_err(|error| format!("chat completions response read failed: {error}"))?;
    if !status.is_success() {
        let preview: String = raw.chars().take(240).collect();
        return Err(format!(
            "chat completions returned HTTP {status}: {preview}"
        ));
    }
    let parsed: Value = serde_json::from_str(&raw)
        .map_err(|error| format!("invalid chat completions JSON: {error}"))?;
    extract_content(&parsed)
        .ok_or_else(|| "chat completions response had no assistant content".to_string())
}

/// Extracts incremental assistant text from one streamed SSE delta chunk.
fn extract_sse_delta(body: &Value) -> Option<String> {
    let delta = body.pointer("/choices/0/delta")?;
    if let Some(text) = delta.get("content").and_then(Value::as_str) {
        return Some(text.to_string());
    }
    let parts = delta.get("content")?.as_array()?;
    let joined: String = parts
        .iter()
        .filter_map(|part| {
            part.get("text")
                .and_then(Value::as_str)
                .or_else(|| part.as_str())
        })
        .collect::<Vec<_>>()
        .join("\n");
    (!joined.is_empty()).then_some(joined)
}

/// Sends the same chat-completions request as [`post_chat`] with
/// `"stream": true`. When the server answers with `text/event-stream`, each
/// completed line of assistant text is emitted to `on_line` the moment it
/// arrives so callers can execute actions without waiting for the full
/// response. Servers that ignore streaming and return plain JSON fall back to
/// line-splitting the complete content before returning it.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn post_chat_stream<F>(
    client: &reqwest::Client,
    endpoint: &str,
    api_key: Option<&str>,
    model: &str,
    system: &str,
    user_text: &str,
    image_png: Option<&[u8]>,
    max_tokens: u32,
    thinking: bool,
    mut on_line: F,
) -> std::result::Result<String, String>
where
    F: FnMut(&str) + Send,
{
    let mut user_content = vec![json!({ "type": "text", "text": user_text })];
    if let Some(png) = image_png
        && !png.is_empty()
    {
        user_content.push(json!({
            "type": "image_url",
            "image_url": { "url": image_data_url(png) }
        }));
    }
    let url = chat_completions_url(endpoint);
    let body = build_chat_body(
        &url,
        model,
        max_tokens,
        system,
        user_content,
        true,
        thinking,
    );
    let mut request = client.post(&url).json(&body);
    if let Some(key) = api_key.filter(|key| !key.is_empty()) {
        request = request.bearer_auth(key);
    }
    let mut response = request
        .send()
        .await
        .map_err(|error| format!("chat completions request failed: {error}"))?;
    let status = response.status();
    if !status.is_success() {
        let raw = response.text().await.unwrap_or_default();
        let preview: String = raw.chars().take(240).collect();
        return Err(format!(
            "chat completions returned HTTP {status}: {preview}"
        ));
    }

    let is_sse = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|content_type| content_type.contains("text/event-stream"));
    if !is_sse {
        let raw = response
            .text()
            .await
            .map_err(|error| format!("chat completions response read failed: {error}"))?;
        let parsed: Value = serde_json::from_str(&raw)
            .map_err(|error| format!("invalid chat completions JSON: {error}"))?;
        let content = extract_content(&parsed)
            .ok_or_else(|| "chat completions response had no assistant content".to_string())?;
        for line in content.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                on_line(trimmed);
            }
        }
        return Ok(content);
    }

    let mut full_text = String::new();
    let mut line_buf = String::new();
    let mut sse_buf = String::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("chat completions stream read failed: {error}"))?
    {
        sse_buf.push_str(&String::from_utf8_lossy(&chunk));
        while let Some(newline) = sse_buf.find('\n') {
            let raw_line: String = sse_buf.drain(..=newline).collect();
            let raw_line = raw_line.trim_end_matches(['\r', '\n']);
            let Some(data) = raw_line.strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data.is_empty() || data == "[DONE]" {
                continue;
            }
            let Ok(parsed) = serde_json::from_str::<Value>(data) else {
                continue;
            };
            let Some(delta) = extract_sse_delta(&parsed) else {
                continue;
            };
            full_text.push_str(&delta);
            line_buf.push_str(&delta);
            while let Some(newline) = line_buf.find('\n') {
                let line: String = line_buf.drain(..=newline).collect();
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    on_line(trimmed);
                }
            }
        }
    }
    let trailing = line_buf.trim();
    if !trailing.is_empty() {
        on_line(trailing);
    }
    Ok(full_text)
}

/// Extracts assistant text from an OpenAI-compatible response body.
fn extract_content(body: &Value) -> Option<String> {
    let message = body.pointer("/choices/0/message")?;
    if let Some(text) = message.get("content").and_then(Value::as_str) {
        return Some(text.to_string());
    }
    if let Some(parts) = message.get("content").and_then(Value::as_array) {
        let joined: String = parts
            .iter()
            .filter_map(|part| {
                part.get("text")
                    .and_then(Value::as_str)
                    .or_else(|| part.as_str())
            })
            .collect::<Vec<_>>()
            .join("\n");
        if !joined.is_empty() {
            return Some(joined);
        }
    }
    body.pointer("/choices/0/text")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// Finds the first balanced-looking JSON object inside model text, tolerating
/// markdown code fences and surrounding prose.
pub(crate) fn extract_json_object(text: &str) -> Option<&str> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    (end >= start).then_some(&text[start..=end])
}

/// Shared backend configuration for HTTP VLM perception/policy clients.
#[derive(Debug, Clone)]
pub struct VlmHttpConfig {
    pub name: String,
    pub endpoint: String,
    pub model: String,
    pub api_key: Option<String>,
    pub timeout_ms: u64,
    pub max_tokens: u32,
    pub thinking: bool,
}

impl VlmHttpConfig {
    pub fn new(
        name: impl Into<String>,
        endpoint: impl Into<String>,
        model: impl Into<String>,
        timeout_ms: u64,
    ) -> Self {
        Self {
            name: name.into(),
            endpoint: endpoint.into(),
            model: model.into(),
            api_key: None,
            timeout_ms,
            max_tokens: 1024,
            thinking: false,
        }
    }

    /// Overrides the `max_tokens` budget sent to the chat-completions endpoint.
    pub fn with_max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = max_tokens;
        self
    }

    /// Enables or disables model thinking on endpoints that support it.
    pub fn with_thinking(mut self, thinking: bool) -> Self {
        self.thinking = thinking;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_url_normalizes_common_shapes() {
        assert_eq!(
            chat_completions_url("http://127.0.0.1:8000"),
            "http://127.0.0.1:8000/v1/chat/completions"
        );
        assert_eq!(
            chat_completions_url("http://127.0.0.1:8000/v1/"),
            "http://127.0.0.1:8000/v1/chat/completions"
        );
        assert_eq!(
            chat_completions_url("https://api.example.com/v1/chat/completions"),
            "https://api.example.com/v1/chat/completions"
        );
    }

    #[test]
    fn extracts_string_and_block_content() {
        let body = json!({
            "choices": [{ "message": { "content": "hello" } }]
        });
        assert_eq!(extract_content(&body).as_deref(), Some("hello"));

        let blocks = json!({
            "choices": [{
                "message": { "content": [
                    { "type": "text", "text": "a" },
                    { "type": "text", "text": "b" }
                ] }
            }]
        });
        assert_eq!(extract_content(&blocks).as_deref(), Some("a\nb"));
    }

    #[test]
    fn extracts_json_from_fenced_text() {
        let text = "Here you go:\n```json\n{\"action\":\"done\",\"summary\":\"ok\"}\n```";
        assert_eq!(
            extract_json_object(text),
            Some("{\"action\":\"done\",\"summary\":\"ok\"}")
        );
        assert_eq!(extract_json_object("no json here"), None);
    }

    #[test]
    fn extracts_text_from_sse_delta() {
        let string_delta = json!({
            "choices": [{ "delta": { "content": "{\"action\":\"done\"}" } }]
        });
        assert_eq!(
            extract_sse_delta(&string_delta).as_deref(),
            Some("{\"action\":\"done\"}")
        );

        let block_delta = json!({
            "choices": [{
                "delta": { "content": [
                    { "type": "text", "text": "a" },
                    { "type": "text", "text": "b" }
                ] }
            }]
        });
        assert_eq!(extract_sse_delta(&block_delta).as_deref(), Some("a\nb"));

        // Non-content deltas (role-only / empty) yield nothing to emit.
        let role_only = json!({ "choices": [{ "delta": { "role": "assistant" } }] });
        assert_eq!(extract_sse_delta(&role_only), None);
        let no_choices = json!({});
        assert_eq!(extract_sse_delta(&no_choices), None);
    }

    #[test]
    fn data_url_detects_jpeg_vs_png_from_magic_bytes() {
        let jpeg = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A];
        assert!(image_data_url(&jpeg).starts_with("data:image/jpeg;base64,"));
        assert!(image_data_url(&png).starts_with("data:image/png;base64,"));
        // Non-JPEG payloads (including short ones) fall back to PNG.
        assert!(image_data_url(&[0x89, b'P']).starts_with("data:image/png;base64,"));
        assert!(image_data_url(&[]).starts_with("data:image/png;base64,"));
    }

    #[test]
    fn opencode_endpoint_disables_thinking() {
        assert!(is_opencode_endpoint(
            "https://opencode.ai/zen/go/v1/chat/completions"
        ));
        assert!(is_opencode_endpoint(
            "https://OpenCode.AI/zen/go/v1/chat/completions"
        ));
        assert!(!is_opencode_endpoint(
            "https://api.example.com/v1/chat/completions"
        ));

        let opencode_url = "https://opencode.ai/zen/go/v1/chat/completions";
        // Fast / no-think (thinking = false) explicitly disables thinking.
        let opencode_body = build_chat_body(
            opencode_url,
            "deepseek-v4.1-flash",
            512,
            "sys",
            vec![json!({ "type": "text", "text": "hi" })],
            false,
            false,
        );
        assert_eq!(
            opencode_body.get("thinking"),
            Some(&json!({ "type": "disabled" }))
        );
        assert_eq!(
            opencode_body
                .get("reasoning_effort")
                .and_then(Value::as_str),
            Some("none")
        );
        assert!(opencode_body.get("stream").is_none());

        // Smart Thinking (thinking = true) caps reasoning effort at "low" so it
        // stays focused and fast, and omits the disable field.
        let thinking_body = build_chat_body(
            opencode_url,
            "deepseek-v4.1-flash",
            4096,
            "sys",
            vec![json!({ "type": "text", "text": "hi" })],
            false,
            true,
        );
        assert!(thinking_body.get("thinking").is_none());
        assert_eq!(
            thinking_body
                .get("reasoning_effort")
                .and_then(Value::as_str),
            Some("low")
        );

        let generic_url = "https://api.example.com/v1/chat/completions";
        let generic_body = build_chat_body(
            generic_url,
            "generic-model",
            512,
            "sys",
            vec![json!({ "type": "text", "text": "hi" })],
            true,
            false,
        );
        assert!(generic_body.get("thinking").is_none());
        assert!(generic_body.get("reasoning_effort").is_none());
        assert_eq!(generic_body.get("stream"), Some(&json!(true)));
    }
}
