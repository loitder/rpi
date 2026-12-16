//! Model-backed AI Safety Classifier ([`ModelSafetyClassifier`]) implementing
//! [`rpi_policy::SafetyClassifier`] with a decoupled lightweight judge model.

use rpi_agent::CancellationToken;
use rpi_ai::{
    AssistantContent, Client, Context, Message, Model, RequestControl, RequestOptions, StopReason,
    UserContent, UserMessage,
};
use rpi_policy::{
    ClassifierError, ClassifierFuture, ClassifierInput, ClassifierVerdict, SafetyClassifier,
    build_guardian_prompt, parse_guardian_verdict,
};
use std::time::{Duration, Instant};

/// Decoupled LLM-backed [`SafetyClassifier`] evaluating candidate tool actions using a dedicated
/// lightweight judge [`Model`] via [`rpi_ai::Client`].
///
/// Uses [`build_guardian_prompt`] for strict trusted-goal / untrusted-action XML isolation and
/// [`parse_guardian_verdict`] for strict JSON schema enforcement.
#[derive(Debug, Clone)]
pub struct ModelSafetyClassifier {
    client: Client,
    model: Model,
    timeout: Duration,
    max_tokens: u32,
}

impl ModelSafetyClassifier {
    /// Creates a new [`ModelSafetyClassifier`] backed by `client` and a lightweight judge `model`.
    #[must_use]
    pub fn new(client: Client, model: Model) -> Self {
        let max_tokens = model.max_output_tokens.unwrap_or(512).min(512);
        Self {
            client,
            model,
            timeout: Duration::from_secs(rpi_policy::DEFAULT_GUARDIAN_TIMEOUT_SECS),
            max_tokens,
        }
    }

    /// Overrides the per-request timeout applied to the judge model completion call.
    #[must_use]
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Overrides the maximum output tokens requested from the judge model.
    #[must_use]
    pub const fn with_max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = max_tokens;
        self
    }

    /// Returns a reference to the configured judge [`Model`].
    #[must_use]
    pub const fn model(&self) -> &Model {
        &self.model
    }
}

impl SafetyClassifier for ModelSafetyClassifier {
    fn classify<'a>(
        &'a self,
        input: &'a ClassifierInput,
    ) -> ClassifierFuture<'a, Result<ClassifierVerdict, ClassifierError>> {
        Box::pin(async move {
            let started = Instant::now();
            let prompt = build_guardian_prompt(input);

            let response = self
                .client
                .complete(
                    &self.model,
                    Context {
                        system_prompt: Some(prompt.system_prompt),
                        messages: vec![Message::User(UserMessage {
                            content: vec![UserContent::Text(prompt.user_prompt)],
                        })],
                        tools: Vec::new(),
                    },
                    RequestOptions {
                        temperature: Some(0.0),
                        max_tokens: Some(self.max_tokens),
                        ..RequestOptions::default()
                    },
                    RequestControl {
                        cancellation: CancellationToken::new(),
                        timeout: Some(self.timeout),
                    },
                )
                .await
                .map_err(|err| ClassifierError::Backend(err.to_string()))?;

            if response.stop_reason != StopReason::Stop
                || response
                    .content
                    .iter()
                    .any(|block| matches!(block, AssistantContent::ToolCall(_)))
            {
                return Err(ClassifierError::InvalidResponse(format!(
                    "guardian model did not complete with clean JSON text (stop_reason={:?})",
                    response.stop_reason
                )));
            }

            let latency_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
            parse_guardian_verdict(&response.text(), latency_ms)
        })
    }
}
