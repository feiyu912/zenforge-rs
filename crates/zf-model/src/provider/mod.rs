//! Real model providers.
//!
//! Each provider is a thin adapter over its chat API: one
//! [`CompletionRequest`](crate::CompletionRequest) in, one
//! [`CompletionResponse`](crate::CompletionResponse) out. Streaming is not
//! wired into the [`ModelClient`](crate::ModelClient) trait yet; that is an
//! M3 leftover scheduled for the runtime integration milestone.
//! [`crate::sse::SseParser`] already exists so streaming can be built on it
//! without touching the non-streaming contract.

pub mod anthropic;
pub mod openai;

pub use anthropic::AnthropicClient;
pub use openai::OpenAiClient;

use zf_core::ZfError;

/// Maximum number of response-body characters copied into a model error.
pub(crate) const ERROR_BODY_LIMIT: usize = 512;

/// Truncates a response body to [`ERROR_BODY_LIMIT`] characters, counting
/// chars (not bytes) so multi-byte payloads never split mid-codepoint.
pub(crate) fn truncated_body(body: &str) -> String {
    body.chars().take(ERROR_BODY_LIMIT).collect()
}

/// Builds the `ZfError::Model` used for every non-2xx provider response.
pub(crate) fn http_error(provider: &str, status: reqwest::StatusCode, body: &str) -> ZfError {
    ZfError::Model(format!(
        "{provider} returned HTTP {}: {}",
        status.as_u16(),
        truncated_body(body)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_body_is_truncated_to_512_chars() {
        let long = "x".repeat(ERROR_BODY_LIMIT + 50);
        let error = http_error("openai", reqwest::StatusCode::BAD_REQUEST, &long);
        let ZfError::Model(message) = error else {
            panic!("expected a model error");
        };

        assert!(message.contains("400"));
        assert_eq!(message.matches('x').count(), ERROR_BODY_LIMIT);
    }

    #[test]
    fn truncation_respects_multibyte_boundaries() {
        let long = "语".repeat(ERROR_BODY_LIMIT + 5);
        let error = http_error("anthropic", reqwest::StatusCode::TOO_MANY_REQUESTS, &long);
        let message = error.to_string();

        assert!(message.contains("429"));
        assert!(message.ends_with(&"语".repeat(ERROR_BODY_LIMIT)));
    }
}
