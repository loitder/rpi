//! Stage-specific errors with bounded diagnostics and recoverable partial responses.
use crate::message::PartialAssistantMessage;
use std::{error::Error, sync::Arc};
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
    /// Missing environment variable referenced by TOML.
    #[error("missing environment variable: {0}")]
    MissingEnvironment(String),
    /// Malformed TOML; diagnostics omit the original input and secrets.
    #[error("invalid TOML configuration")]
    Toml(#[source] toml::de::Error),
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
    /// EOF before a protocol terminal marker.
    Truncated,
    /// Hard memory limit exceeded.
    ResourceLimit,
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
    pub fn kind(&self) -> StreamErrorKind {
        self.error.kind
    }
    /// Optional HTTP status code.
    pub fn status(&self) -> Option<u16> {
        self.error.status
    }
    /// Optional server request identifier.
    pub fn request_id(&self) -> Option<&str> {
        self.error.request_id.as_deref()
    }
    /// Bounded diagnostic fragment; applications decide whether to log it.
    pub fn diagnostic(&self) -> Option<&str> {
        self.error.diagnostic.as_deref()
    }
    /// Borrows the partial response, including incomplete tool fragments.
    pub fn partial(&self) -> &PartialAssistantMessage {
        &self.partial
    }
    /// Takes the partial response for explicit recovery or persistence.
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
