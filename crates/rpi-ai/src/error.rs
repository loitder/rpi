//! Stage-specific errors with bounded diagnostics and recoverable partial responses.

use crate::message::PartialAssistantMessage;
use serde_json::Value;
use std::{error::Error, sync::Arc};

pub(crate) const DIAGNOSTIC_MAX_BYTES: usize = 4096;

/// Client configuration or registry lookup failure.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ConfigError {
    /// Invalid declarative configuration.
    #[error("invalid configuration: {0}")]
    Invalid(String),
    /// Registry identity registered twice.
    #[error("duplicate registration: {0}")]
    Duplicate(String),
    /// Unknown provider or model.
    #[error("configuration not found: {0}")]
    NotFound(String),
    /// HTTP client initialization failure.
    #[error("could not initialize HTTP client")]
    Http(#[source] reqwest::Error),
}

/// Request validation failure, before a lazy stream is returned.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum RequestError {
    /// Unsupported declared ability or option.
    #[error("unsupported request capability: {0}")]
    Unsupported(String),
    /// Invalid option or message structure.
    #[error("invalid request: {0}")]
    Invalid(String),
    /// The model does not resolve against this client's configuration.
    #[error("model configuration mismatch: {0}")]
    Model(String),
    /// Broken tool call/result relationships.
    #[error("invalid tool history: {0}")]
    ToolHistory(String),
}

/// Machine-matchable generation failure category.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamErrorKind {
    /// Explicit application cancellation.
    Cancelled,
    /// Total deadline expired.
    Timeout,
    /// HTTP or network failure.
    Http,
    /// Invalid SSE framing or encoding.
    Sse,
    /// Invalid vendor or normalized event lifecycle.
    Protocol,
    /// Invalid tool argument JSON object.
    InvalidJson,
    /// Server reported generation failure.
    Provider,
    /// Prompt or compiled context exceeded the upstream model's context window.
    ContextOverflow,
    /// EOF before a protocol terminal marker.
    Truncated,
    /// Hard memory limit exceeded.
    ResourceLimit,
}

/// Classifies a non-2xx HTTP error response (`status = Some(code)`) or an in-stream SSE `"error"`
/// frame (`status = None`) into [`StreamErrorKind::ContextOverflow`] vs [`StreamErrorKind::Http`]
/// / [`StreamErrorKind::Provider`].
#[must_use]
pub fn classify_provider_error(status: Option<u16>, body: &str) -> StreamErrorKind {
    const OVERFLOW_CODES: &[&str] = &["context_length_exceeded", "prompt_too_long"];
    const OVERFLOW_PHRASES: &[&str] = &[
        "prompt is too long",
        "maximum context length",
        "context_window_exceeded",
        "context length exceeded",
        "input tokens exceed",
        "too many tokens",
    ];
    const RATE_LIMIT_MARKERS: &[&str] = &["rate_limit", "rate limit", "tpm"];

    let fallback = if status.is_some() {
        StreamErrorKind::Http
    } else {
        StreamErrorKind::Provider
    };

    if status == Some(413) {
        return StreamErrorKind::ContextOverflow;
    }

    if let Ok(val) = serde_json::from_str::<Value>(body) {
        let err_obj = val.get("error").unwrap_or(&val);
        let code_or_type_fields = [
            err_obj.get("code").and_then(Value::as_str),
            err_obj.get("type").and_then(Value::as_str),
            val.get("code").and_then(Value::as_str),
            val.get("type").and_then(Value::as_str),
        ];

        for field in code_or_type_fields.into_iter().flatten() {
            let normalized = field.trim().to_ascii_lowercase();
            if OVERFLOW_CODES.contains(&normalized.as_str()) {
                return StreamErrorKind::ContextOverflow;
            }
        }

        if matches!(status, Some(400) | None) {
            // Guard against TPM / token rate-limit messages masquerading as context overflow.
            let has_rate_limit_tag = code_or_type_fields.into_iter().flatten().any(|f| {
                let lower = f.to_ascii_lowercase();
                RATE_LIMIT_MARKERS.iter().any(|m| lower.contains(m))
            });
            if has_rate_limit_tag {
                return fallback;
            }

            let message = err_obj
                .get("message")
                .and_then(Value::as_str)
                .or_else(|| err_obj.as_str())
                .or_else(|| val.get("message").and_then(Value::as_str))
                .or_else(|| val.get("detail").and_then(Value::as_str));

            if let Some(msg) = message {
                let lower = msg.to_ascii_lowercase();
                if !RATE_LIMIT_MARKERS.iter().any(|m| lower.contains(m))
                    && OVERFLOW_PHRASES.iter().any(|p| lower.contains(p))
                {
                    return StreamErrorKind::ContextOverflow;
                }
            }
        }
        return fallback;
    }

    if matches!(status, Some(400) | None) {
        let lower = body.to_ascii_lowercase();
        if !RATE_LIMIT_MARKERS.iter().any(|m| lower.contains(m))
            && OVERFLOW_PHRASES.iter().any(|p| lower.contains(p))
        {
            return StreamErrorKind::ContextOverflow;
        }
    }

    fallback
}

pub(crate) fn bounded_diagnostic(raw: &str, max_bytes: usize) -> String {
    let cap = DIAGNOSTIC_MAX_BYTES.min(max_bytes);
    let end = raw.floor_char_boundary(raw.len().min(cap));
    raw[..end].to_owned()
}

/// Low-level adapter failure, without a competing partial-message accumulator.
#[derive(Debug, Clone, thiserror::Error)]
#[error("generation failed ({kind:?})")]
pub struct GenerationError {
    /// Stable failure classification.
    pub kind: StreamErrorKind,
    /// Optional HTTP response status.
    pub status: Option<u16>,
    /// Optional server request identity.
    pub request_id: Option<String>,
    /// Bounded diagnostic text; never included in Display.
    pub diagnostic: Option<String>,
    #[source]
    source: Option<Arc<dyn Error + Send + Sync>>,
}

impl GenerationError {
    /// Creates a classified failure without sensitive diagnostics.
    #[must_use]
    pub fn new(kind: StreamErrorKind) -> Self {
        Self {
            kind,
            status: None,
            request_id: None,
            diagnostic: None,
            source: None,
        }
    }

    pub(crate) fn caused(
        kind: StreamErrorKind,
        source: impl Error + Send + Sync + 'static,
    ) -> Self {
        Self {
            source: Some(Arc::new(source)),
            ..Self::new(kind)
        }
    }
}

/// A terminal stream failure retaining all accepted partial content.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{error}")]
pub struct StreamError {
    #[source]
    error: GenerationError,
    partial: Box<PartialAssistantMessage>,
}

impl StreamError {
    pub(crate) fn new(error: GenerationError, partial: PartialAssistantMessage) -> Self {
        Self {
            error,
            partial: Box::new(partial),
        }
    }

    /// Machine-matchable category.
    #[must_use]
    pub fn kind(&self) -> StreamErrorKind {
        self.error.kind
    }

    /// Optional HTTP status code.
    #[must_use]
    pub fn status(&self) -> Option<u16> {
        self.error.status
    }

    /// Optional server request identifier.
    #[must_use]
    pub fn request_id(&self) -> Option<&str> {
        self.error.request_id.as_deref()
    }

    /// Bounded diagnostic fragment; applications decide whether to log it.
    #[must_use]
    pub fn diagnostic(&self) -> Option<&str> {
        self.error.diagnostic.as_deref()
    }

    /// Borrows the partial response, including incomplete tool fragments.
    #[must_use]
    pub fn partial(&self) -> &PartialAssistantMessage {
        &self.partial
    }

    /// Takes the partial response for explicit recovery or persistence.
    #[must_use]
    pub fn into_partial(self) -> PartialAssistantMessage {
        *self.partial
    }
}

/// Complete-call boundary preserving the underlying stage-specific error.
#[derive(Debug, thiserror::Error)]
pub enum CompleteError {
    /// Validation failed before streaming.
    #[error(transparent)]
    Request(#[from] RequestError),
    /// Streaming failed after lazy execution began.
    #[error(transparent)]
    Stream(#[from] StreamError),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_provider_error_distinguishes_context_overflow_from_rate_limits_and_generic_errors()
    {
        // HTTP 413 always maps to ContextOverflow
        assert_eq!(
            classify_provider_error(Some(413), ""),
            StreamErrorKind::ContextOverflow
        );

        // Explicit overflow error codes / types
        for body in [
            r#"{"error":{"code":"context_length_exceeded","message":"too long"}}"#,
            r#"{"error":{"type":"prompt_too_long","message":"exceeded"}}"#,
            r#"{"code":"context_length_exceeded"}"#,
        ] {
            assert_eq!(
                classify_provider_error(Some(400), body),
                StreamErrorKind::ContextOverflow,
                "HTTP 400 overflow code: {body}"
            );
            assert_eq!(
                classify_provider_error(Some(422), body),
                StreamErrorKind::ContextOverflow,
                "HTTP 422 overflow code: {body}"
            );
            assert_eq!(
                classify_provider_error(None, body),
                StreamErrorKind::ContextOverflow,
                "SSE overflow code: {body}"
            );
        }

        // Message phrase matching on HTTP 400 and SSE error frames (case-insensitive)
        for phrase in [
            "Prompt is too long: 210000 tokens > 200000 maximum",
            "This model's MAXIMUM CONTEXT LENGTH is 128000 tokens",
            "Error: context_window_exceeded for model",
            "Request failed: Context Length Exceeded",
            "Input tokens exceed the configured model limit",
            "Request contains too many tokens for this context",
        ] {
            let json_body =
                serde_json::json!({"type":"error","error":{"type":"invalid_request_error","message":phrase}})
                    .to_string();
            assert_eq!(
                classify_provider_error(Some(400), &json_body),
                StreamErrorKind::ContextOverflow,
                "HTTP 400 JSON phrase: {phrase}"
            );
            assert_eq!(
                classify_provider_error(None, &json_body),
                StreamErrorKind::ContextOverflow,
                "SSE JSON phrase: {phrase}"
            );
            assert_eq!(
                classify_provider_error(Some(400), phrase),
                StreamErrorKind::ContextOverflow,
                "HTTP 400 plain phrase: {phrase}"
            );
        }

        // Rate-limit / TPM messages MUST NOT be misclassified as ContextOverflow
        for rate_limited in [
            r#"{"error":{"type":"rate_limit_error","message":"Too many tokens per minute"}}"#,
            r#"{"error":{"type":"invalid_request_error","message":"Rate limit reached: too many tokens"}}"#,
            r#"{"error":{"type":"invalid_request_error","message":"Too many tokens: exceeded 100000 TPM"}}"#,
            r#"{"error":{"type":"invalid_request_error","message":"rate_limit exceeded: too many tokens"}}"#,
        ] {
            assert_eq!(
                classify_provider_error(Some(400), rate_limited),
                StreamErrorKind::Http,
                "HTTP 400 rate limit must stay Http: {rate_limited}"
            );
            assert_eq!(
                classify_provider_error(Some(429), rate_limited),
                StreamErrorKind::Http,
                "HTTP 429 rate limit must stay Http: {rate_limited}"
            );
            assert_eq!(
                classify_provider_error(None, rate_limited),
                StreamErrorKind::Provider,
                "SSE rate limit must stay Provider: {rate_limited}"
            );
        }

        // Non-400 HTTP status without overflow code stays Http; generic SSE error stays Provider
        assert_eq!(
            classify_provider_error(
                Some(500),
                r#"{"error":{"message":"internal server failure"}}"#
            ),
            StreamErrorKind::Http
        );
        assert_eq!(
            classify_provider_error(None, r#"{"error":{"message":"overloaded"}}"#),
            StreamErrorKind::Provider
        );
    }
}
