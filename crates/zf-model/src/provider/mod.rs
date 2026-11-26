//! Real model providers.
//!
//! Each provider is a thin adapter over its chat API: one
//! [`CompletionRequest`](crate::CompletionRequest) in, one
//! [`CompletionResponse`](crate::CompletionResponse) out.
//!
//! Both providers also implement
//! [`ModelClient::complete_streamed`](crate::ModelClient::complete_streamed):
//! the body gains `"stream": true`, the response bytes are fed through
//! [`crate::sse::SseParser`], and each content slice is forwarded while tool
//! calls are accumulated by index. The assembled response has the same shape
//! as the non-streaming one, so callers never branch on which transport ran.

pub mod anthropic;
pub mod openai;

#[cfg(test)]
pub(crate) mod test_server;

pub use anthropic::AnthropicClient;
pub use openai::OpenAiClient;

use std::time::Duration;

use zf_core::{Result, ZfError};

use crate::retry::{Failure, retry_async_if};

/// Maximum number of response-body characters copied into a model error.
pub(crate) const ERROR_BODY_LIMIT: usize = 512;

/// A provider request is tried this many times in total.
pub(crate) const RETRY_ATTEMPTS: u32 = 3;
/// First backoff delay; later delays double (200ms, 400ms, ...).
pub(crate) const RETRY_BASE_DELAY: Duration = Duration::from_millis(200);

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

/// Whether a failed provider call is worth another attempt.
///
/// Only rate limiting (429), server faults (5xx) and connection errors are
/// transient. Rejections such as 400, 401 or 403 describe the request itself
/// and would fail identically, so they are never retried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FailureKind {
    Transient,
    Permanent,
}

impl FailureKind {
    pub(crate) fn of_status(status: reqwest::StatusCode) -> Self {
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
            Self::Transient
        } else {
            Self::Permanent
        }
    }

    pub(crate) fn of_transport(error: &reqwest::Error) -> Self {
        if error.is_connect() {
            Self::Transient
        } else {
            Self::Permanent
        }
    }

    pub(crate) fn is_transient(self) -> bool {
        matches!(self, Self::Transient)
    }
}

/// Sends a provider request, retrying only transient failures.
///
/// `build` runs once per attempt because a `reqwest::RequestBuilder` is
/// consumed by `send`. Non-2xx responses are folded into the usual
/// [`http_error`] so callers keep one error shape; the status also decides
/// whether the next attempt happens.
pub(crate) async fn send_with_retry<F>(provider: &str, mut build: F) -> Result<reqwest::Response>
where
    F: FnMut() -> reqwest::RequestBuilder,
{
    retry_async_if(RETRY_ATTEMPTS, RETRY_BASE_DELAY, move || {
        let request = build();
        async move {
            let response = request.send().await.map_err(|err| {
                Failure::new(
                    ZfError::Model(format!("{provider} request failed: {err}")),
                    FailureKind::of_transport(&err).is_transient(),
                )
            })?;
            let status = response.status();
            if status.is_success() {
                return Ok(response);
            }
            let body = response.text().await.unwrap_or_default();
            Err(Failure::new(
                http_error(provider, status, &body),
                FailureKind::of_status(status).is_transient(),
            ))
        }
    })
    .await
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

    #[test]
    fn only_429_and_5xx_statuses_are_transient() {
        let transient = [
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            reqwest::StatusCode::INTERNAL_SERVER_ERROR,
            reqwest::StatusCode::BAD_GATEWAY,
            reqwest::StatusCode::SERVICE_UNAVAILABLE,
        ];
        for status in transient {
            assert!(FailureKind::of_status(status).is_transient(), "{status}");
        }

        let permanent = [
            reqwest::StatusCode::BAD_REQUEST,
            reqwest::StatusCode::UNAUTHORIZED,
            reqwest::StatusCode::FORBIDDEN,
            reqwest::StatusCode::NOT_FOUND,
            reqwest::StatusCode::PAYLOAD_TOO_LARGE,
        ];
        for status in permanent {
            assert!(!FailureKind::of_status(status).is_transient(), "{status}");
        }
    }

    #[tokio::test]
    async fn a_rate_limited_attempt_is_retried_until_it_succeeds() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU32, Ordering};

        let statuses = [
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            reqwest::StatusCode::INTERNAL_SERVER_ERROR,
            reqwest::StatusCode::OK,
        ];
        let calls = Arc::new(AtomicU32::new(0));
        let counter = Arc::clone(&calls);

        let result = retry_async_if(3, Duration::from_millis(1), move || {
            let index = counter.fetch_add(1, Ordering::SeqCst) as usize;
            let status = statuses[index];
            async move {
                if status.is_success() {
                    Ok(status)
                } else {
                    Err(Failure::new(
                        http_error("openai", status, "try later"),
                        FailureKind::of_status(status).is_transient(),
                    ))
                }
            }
        })
        .await;

        assert_eq!(result.unwrap(), reqwest::StatusCode::OK);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn a_rejected_request_is_not_retried() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU32, Ordering};

        let calls = Arc::new(AtomicU32::new(0));
        let counter = Arc::clone(&calls);

        let result: Result<()> = retry_async_if(3, Duration::from_millis(1), move || {
            let status = reqwest::StatusCode::BAD_REQUEST;
            counter.fetch_add(1, Ordering::SeqCst);
            async move {
                Err(Failure::new(
                    http_error("openai", status, "bad request"),
                    FailureKind::of_status(status).is_transient(),
                ))
            }
        })
        .await;

        assert!(result.unwrap_err().to_string().contains("400"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
