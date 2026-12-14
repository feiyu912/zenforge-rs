//! Exponential-backoff retries for async fallible operations.

use std::future::Future;
use std::time::Duration;

use zf_core::{Result, ZfError};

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
    if attempts == 0 {
        return Err(ZfError::Model(
            "retry_async requires at least one attempt".into(),
        ));
    }

    let mut last_error = None;
    for attempt in 0..attempts {
        match f().await {
            Ok(value) => return Ok(value),
            Err(error) => {
                last_error = Some(error);
                if attempt + 1 < attempts {
                    // Cap the exponent so the shift cannot overflow; the
                    // Duration multiplication saturates instead of panicking.
                    let delay = base_delay.saturating_mul(1u32 << attempt.min(31));
                    tokio::time::sleep(delay).await;
                }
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
}
