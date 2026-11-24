//! Exponential-backoff retries for async fallible operations.

use std::future::Future;
use std::time::Duration;

use zf_core::{Result, ZfError};

/// One failed attempt plus the caller's verdict on whether another try is
/// worth it. Providers know which failures are transient (HTTP 429, 5xx,
/// connection errors) and which will fail again identically (400, 401, 403),
/// so retrying is a caller decision rather than a blanket policy.
#[derive(Debug)]
pub(crate) struct Failure {
    pub(crate) error: ZfError,
    pub(crate) retry: bool,
}

impl Failure {
    pub(crate) fn new(error: ZfError, retry: bool) -> Self {
        Self { error, retry }
    }
}

/// Runs `f` until it succeeds, calling it at most `attempts` times in total.
///
/// After failure `n` (zero-based) and before the next attempt the task sleeps
/// for `base_delay * 2^n`, so delays grow exponentially. `attempts` must be
/// at least one; zero is rejected without ever calling `f`.
pub async fn retry_async<T, F, Fut>(attempts: u32, base_delay: Duration, mut f: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    retry_async_if(attempts, base_delay, move || {
        let attempt = f();
        async move { attempt.await.map_err(|error| Failure::new(error, true)) }
    })
    .await
}

/// [`retry_async`] for callers that classify their own failures.
///
/// A [`Failure`] with `retry == false` stops the loop immediately: no further attempt
/// runs and no backoff sleep is paid, because the same request would fail the
/// same way.
pub(crate) async fn retry_async_if<T, F, Fut>(
    attempts: u32,
    base_delay: Duration,
    mut f: F,
) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = std::result::Result<T, Failure>>,
{
    if attempts == 0 {
        return Err(ZfError::Model(
            "retry_async requires at least one attempt".into(),
        ));
    }

    let mut last_error = None;
    for attempt in 0..attempts {
        match f().await {
            Ok(value) => return Ok(value),
            Err(failure) => {
                let retry = failure.retry;
                last_error = Some(failure.error);
                if !retry || attempt + 1 >= attempts {
                    break;
                }
                // Cap the exponent so the shift cannot overflow; the
                // Duration multiplication saturates instead of panicking.
                let delay = base_delay.saturating_mul(1u32 << attempt.min(31));
                tokio::time::sleep(delay).await;
            }
        }
    }

    Err(last_error.expect("attempts >= 1 guarantees at least one attempt ran"))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    #[tokio::test]
    async fn zero_attempts_is_rejected_without_calling_the_operation() {
        let calls = Arc::new(AtomicU32::new(0));
        let counter = Arc::clone(&calls);

        let result: Result<()> = retry_async(0, Duration::from_millis(1), move || {
            counter.fetch_add(1, Ordering::SeqCst);
            async { Ok::<(), ZfError>(()) }
        })
        .await;

        assert!(result.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn succeeds_without_retrying_when_the_first_call_works() {
        let calls = Arc::new(AtomicU32::new(0));
        let counter = Arc::clone(&calls);

        let result = retry_async(3, Duration::from_millis(1), move || {
            counter.fetch_add(1, Ordering::SeqCst);
            async { Ok(42u32) }
        })
        .await;

        assert_eq!(result.unwrap(), 42);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn succeeds_after_two_failures() {
        let calls = Arc::new(AtomicU32::new(0));
        let counter = Arc::clone(&calls);

        let result = retry_async(3, Duration::from_millis(1), move || {
            let attempt = counter.fetch_add(1, Ordering::SeqCst) + 1;
            async move {
                if attempt < 3 {
                    Err(ZfError::Model(format!("boom {attempt}")))
                } else {
                    Ok(attempt)
                }
            }
        })
        .await;

        assert_eq!(result.unwrap(), 3);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn exhaustion_returns_the_last_error_after_all_attempts() {
        let calls = Arc::new(AtomicU32::new(0));
        let counter = Arc::clone(&calls);

        let result: Result<()> = retry_async(2, Duration::from_millis(1), move || {
            counter.fetch_add(1, Ordering::SeqCst);
            async { Err(ZfError::Model("always broken".into())) }
        })
        .await;

        let message = result.unwrap_err().to_string();
        assert!(message.contains("always broken"));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_retryable_failure_is_retried_until_it_succeeds() {
        let calls = Arc::new(AtomicU32::new(0));
        let counter = Arc::clone(&calls);

        let result = retry_async_if(3, Duration::from_millis(1), move || {
            let attempt = counter.fetch_add(1, Ordering::SeqCst) + 1;
            async move {
                if attempt < 2 {
                    Err(Failure::new(ZfError::Model("429".into()), true))
                } else {
                    Ok(attempt)
                }
            }
        })
        .await;

        assert_eq!(result.unwrap(), 2);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_fatal_failure_stops_after_one_attempt() {
        let calls = Arc::new(AtomicU32::new(0));
        let counter = Arc::clone(&calls);

        let result: Result<()> = retry_async_if(3, Duration::from_millis(1), move || {
            counter.fetch_add(1, Ordering::SeqCst);
            async { Err(Failure::new(ZfError::Model("400".into()), false)) }
        })
        .await;

        assert!(result.unwrap_err().to_string().contains("400"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
