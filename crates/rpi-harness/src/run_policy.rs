use rpi_agent::{CancellationToken, HookError, ModelRetryContext, ModelRetryDecision};
use rpi_ai::StreamErrorKind;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

#[derive(Debug)]
pub(crate) struct RunPolicy {
    pub max_steps: usize,
    pub model_retries: usize,
    pub hit_max_steps: AtomicBool,
}

impl RunPolicy {
    pub(crate) fn new(max_steps: usize, model_retries: usize) -> Self {
        Self {
            max_steps,
            model_retries,
            hit_max_steps: AtomicBool::new(false),
        }
    }

    /// Enforces `max_steps` strictly by 1-based `step_index` before scheduling step `completed_step + 1`.
    pub(crate) fn check_next_step(&self, completed_step_index: usize) -> Result<(), HookError> {
        if completed_step_index >= self.max_steps {
            self.hit_max_steps.store(true, Ordering::SeqCst);
            return Err(HookError::new(format!(
                "max_steps limit reached ({})",
                self.max_steps
            )));
        }
        Ok(())
    }

    pub(crate) fn reached_max_steps(&self) -> bool {
        self.hit_max_steps.load(Ordering::SeqCst)
    }

    /// Evaluates transient stream retries within the current step using `transient_retries`
    /// (excluding Layer 4 `ContextOverflow` recovery attempts).
    ///
    /// Retries are bounded strictly by `model_retries` and do NOT consume `max_steps`.
    pub async fn retry_transient_model(
        &self,
        context: &ModelRetryContext,
        transient_retries: usize,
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
        if !retryable || transient_retries >= self.model_retries {
            return ModelRetryDecision::Stop;
        }
        // A short bounded exponential backoff prevents hot loops on failed providers.
        let delay = Duration::from_millis(100 * (1_u64 << transient_retries.min(5)));
        tokio::select! {
            _ = cancellation.cancelled() => ModelRetryDecision::Stop,
            _ = tokio::time::sleep(delay) => ModelRetryDecision::Retry,
        }
    }
}
