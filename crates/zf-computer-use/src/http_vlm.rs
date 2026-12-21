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

/// Builds a bounded HTTP client for one VLM backend.
pub(crate) fn build_client(timeout_ms: u64) -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent("zenforge/0.1")
        .timeout(Duration::from_millis(timeout_ms.max(1)))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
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
    let body = json!({
        "model": model,
        "temperature": 0,
        "max_tokens": max_tokens,
        "messages": [
            { "role": "system", "content": system },
            { "role": "user", "content": user_content }
        ]
    });
    let url = chat_completions_url(endpoint);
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
        }
    }

    /// Overrides the `max_tokens` budget sent to the chat-completions endpoint.
    pub fn with_max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = max_tokens;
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
    fn data_url_detects_jpeg_vs_png_from_magic_bytes() {
        let jpeg = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A];
        assert!(image_data_url(&jpeg).starts_with("data:image/jpeg;base64,"));
        assert!(image_data_url(&png).starts_with("data:image/png;base64,"));
        // Non-JPEG payloads (including short ones) fall back to PNG.
        assert!(image_data_url(&[0x89, b'P']).starts_with("data:image/png;base64,"));
        assert!(image_data_url(&[]).starts_with("data:image/png;base64,"));
    }
}
