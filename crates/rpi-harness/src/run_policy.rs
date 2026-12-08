use rpi_agent::{CancellationToken, HookError, ModelRetryContext, ModelRetryDecision};
use rpi_ai::StreamErrorKind;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

#[derive(Debug)]
pub(crate) struct RunPolicy {
    pub requests: AtomicUsize,
    pub limit: usize,
    pub model_retries: usize,
}

impl RunPolicy {
    pub(crate) fn reserve_request(&self) -> Result<(), HookError> {
        self.requests
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |requests| {
                (requests < self.limit).then(|| requests + 1)
            })
            .map(|_| ())
            .map_err(|_| HookError::new(format!("model request limit reached ({})", self.limit)))
    }

    pub async fn retry_model(
        &self,
        context: ModelRetryContext,
        cancellation: CancellationToken,
    ) -> ModelRetryDecision {
        let retryable_status = context
            .error
            .status()
            .is_some_and(|status| status == 408 || status == 429 || (500..600).contains(&status));
        let retryable = match context.error.kind() {
            StreamErrorKind::Http => context.error.status().is_none() || retryable_status,
            StreamErrorKind::Timeout | StreamErrorKind::Truncated | StreamErrorKind::Sse => true,
            StreamErrorKind::Provider => retryable_status,
            _ => false,
        };
        if !retryable
            || context.retries >= self.model_retries
            || self.requests.load(Ordering::Relaxed) >= self.limit
        {
            return ModelRetryDecision::Stop;
        }
        // A short bounded exponential backoff prevents hot loops on failed providers.
        let delay = Duration::from_millis(100 * (1_u64 << context.retries.min(5)));
        tokio::select! {
            _ = cancellation.cancelled() => ModelRetryDecision::Stop,
            _ = tokio::time::sleep(delay) => ModelRetryDecision::Retry,
        }
    }
}
