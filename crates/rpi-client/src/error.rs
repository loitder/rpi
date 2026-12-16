//! Centralized error types for `rpi-client`.

use rpi_protocol::{ApiErrorBody, ErrorCode, ErrorType};

/// Unified client error returned by all [`crate::RpiClient`] implementations.
///
/// Both [`crate::HttpClient`] and `LocalClient` map control-plane failures into
/// [`ClientError::Api`] carrying the canonical [`ApiErrorBody`], ensuring transport-independent
/// error handling across embedded, TCP, and Unix domain socket connections.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ClientError {
    /// Structured control-plane error returned by `rpi-server` (or `ServerCore` in embedded mode).
    #[error("api error ({}): {}", .0.code, .0.message)]
    Api(Box<ApiErrorBody>),
    /// Network, socket, TLS, or connection-level failure.
    #[error("transport error: {0}")]
    Transport(String),
    /// Unexpected HTTP status, malformed JSON envelope, or invalid SSE frame.
    #[error("protocol error: {0}")]
    Protocol(String),
    /// Malformed or unsupported server endpoint URI.
    #[error("invalid endpoint: {0}")]
    InvalidEndpoint(String),
}

impl ClientError {
    /// Returns the structured [`ApiErrorBody`] when this error originated from the control plane.
    #[must_use]
    pub fn api_error(&self) -> Option<&ApiErrorBody> {
        match self {
            Self::Api(body) => Some(body.as_ref()),
            _ => None,
        }
    }

    /// Returns the machine-readable error code string when this is [`ClientError::Api`].
    #[must_use]
    pub fn api_code(&self) -> Option<&str> {
        self.api_error().map(|body| body.code.as_str())
    }

    /// Attempts to resolve [`Self::api_code`] to a known [`ErrorCode`] variant.
    #[must_use]
    pub fn known_code(&self) -> Option<ErrorCode> {
        self.api_error().and_then(ApiErrorBody::known_code)
    }

    /// Returns `true` when this error represents a control-plane "not found" failure.
    #[must_use]
    pub fn is_not_found(&self) -> bool {
        self.api_error()
            .is_some_and(|body| body.error_type == ErrorType::NotFoundError)
    }

    /// Returns `true` when the target session rejected the operation with `session_busy`.
    #[must_use]
    pub fn is_busy(&self) -> bool {
        self.known_code() == Some(ErrorCode::SessionBusy)
    }

    /// Returns `true` when the server rejected the request due to missing or invalid credentials.
    #[must_use]
    pub fn is_unauthenticated(&self) -> bool {
        matches!(
            self.known_code(),
            Some(ErrorCode::Unauthenticated | ErrorCode::InvalidToken)
        )
    }

    /// Returns `true` when retrying the operation may succeed without modifying the request.
    #[must_use]
    pub const fn is_retryable(&self) -> bool {
        match self {
            Self::Api(body) => body.retryable,
            Self::Transport(_) => true,
            Self::Protocol(_) | Self::InvalidEndpoint(_) => false,
        }
    }
}

impl From<ApiErrorBody> for ClientError {
    fn from(body: ApiErrorBody) -> Self {
        Self::Api(Box::new(body))
    }
}
