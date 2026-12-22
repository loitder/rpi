//! Centralized error types for `rpi-server` and their canonical protocol/HTTP mappings.

use rpi_harness::{RuntimeError, SessionError};
use rpi_protocol::{
    ApiErrorBody, ApiErrorEnvelope, ApprovalId, ArtifactId, ErrorCode, ErrorType, ItemId, RunId,
    SessionId,
};
use rpi_session::StoreError;
use std::path::PathBuf;

/// Error parsing a [`crate::ListenAddr`] from a CLI flag or configuration string.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ParseListenAddrError {
    /// Input was empty or whitespace-only.
    #[error("listen address must not be empty")]
    Empty,
    /// `unix://` URI did not include a filesystem path.
    #[error("unix listen address must include a non-empty socket path")]
    EmptyUnixPath,
    /// Input was neither a `unix://` URI nor a valid `host:port` socket address.
    #[error("invalid listen address `{value}`: {reason}")]
    InvalidAddress {
        /// Original raw address string.
        value: String,
        /// Underlying parse diagnostic.
        reason: String,
    },
}

/// Configuration validation or startup failure before serving requests.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StartupError {
    /// Non-loopback TCP listener was configured without a non-empty bearer token.
    #[error("non-loopback TCP listen address `{0}` requires a non-empty bearer token")]
    AuthRequiredForNonLoopback(std::net::SocketAddr),
    /// Server configuration contained an invalid value.
    #[error("invalid server configuration: {0}")]
    InvalidConfig(String),
    /// Configuration loading, validation, or `${ENV_VAR}` expansion failed in `rpi-config`.
    #[error(transparent)]
    Config(#[from] rpi_config::ConfigError),
    /// Failed to connect to or discover tools from a configured MCP server.
    #[error("failed to initialize MCP server `{name}`: {source}")]
    McpConnect {
        /// Configured MCP server name.
        name: String,
        /// Underlying MCP transport or protocol error.
        #[source]
        source: rpi_harness::mcp::McpError,
    },
    /// Unix domain socket path is currently in use by another live listener.
    #[error("unix socket path `{0}` is already in use by an active listener")]
    UnixSocketInUse(PathBuf),
    /// Failed to bind or configure a network/Unix listener or filesystem resource.
    #[error("failed to bind `{target}`: {source}")]
    Bind {
        /// Human-readable bind target.
        target: String,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
}

/// Transport-independent operational error returned by [`crate::ServerCore`] and HTTP adapters.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ServerError {
    /// Request body could not be parsed as valid JSON.
    #[error("malformed JSON payload: {0}")]
    MalformedJson(String),
    /// Query, path, header, or body parameter failed validation.
    #[error("{message}")]
    InvalidParameter {
        /// Offending parameter or field name, if known.
        param: Option<String>,
        /// Human-readable diagnostic.
        message: String,
    },
    /// Submitted user input contained no non-whitespace text or multimodal content.
    #[error("input must not be blank")]
    BlankInput,
    /// Authentication was required but no bearer credentials were supplied.
    #[error("authentication required")]
    Unauthenticated,
    /// Supplied bearer token did not match the configured server token.
    #[error("invalid bearer token")]
    InvalidToken,
    /// Caller or browser origin is not permitted to access this server.
    #[error("{0}")]
    Forbidden(String),
    /// Requested session working directory lies outside configured `allowed_roots`.
    #[error("workspace directory is outside server allowed roots: {0}")]
    WorkspaceNotAllowed(String),
    /// Requested permission policy exceeds the server's configured ceiling.
    #[error("{0}")]
    PolicyCeilingExceeded(String),
    /// Target session does not exist.
    #[error("session not found: {0}")]
    SessionNotFound(SessionId),
    /// Target run does not exist in the session.
    #[error("run not found: {0}")]
    RunNotFound(RunId),
    /// Target item does not exist in the session.
    #[error("item not found: {0}")]
    ItemNotFound(ItemId),
    /// Target approval request does not exist.
    #[error("approval not found: {0}")]
    ApprovalNotFound(ApprovalId),
    /// Requested model profile is not registered on this server.
    #[error("model not found: {0}")]
    ModelNotFound(String),
    /// Requested skill is not available in the session workspace.
    #[error("skill not found: {0}")]
    SkillNotFound(String),
    /// Requested session artifact does not exist.
    #[error("artifact not found: {0}")]
    ArtifactNotFound(ArtifactId),
    /// Requested line-based reading on a non-text artifact (such as an image).
    #[error("artifact is not a UTF-8 text artifact: {0}")]
    NonTextArtifact(ArtifactId),
    /// Supplied media type is not in the supported whitelist.
    #[error("unsupported media type: {0}")]
    UnsupportedMediaType(String),
    /// Session ID prefix matched more than one candidate session.
    #[error("ambiguous session prefix `{prefix}` matched {} candidates", candidates.len())]
    AmbiguousPrefix {
        /// Caller-supplied session ID prefix.
        prefix: String,
        /// Matching candidate session IDs.
        candidates: Vec<SessionId>,
    },
    /// Requested HTTP route does not exist.
    #[error("endpoint not found: {0}")]
    RouteNotFound(String),
    /// Long-polling `/wait` call timed out before the run reached a terminal state.
    #[error("run did not reach a terminal state within {timeout_ms}ms")]
    WaitTimeout {
        /// Caller-specified timeout duration in milliseconds.
        timeout_ms: u64,
    },
    /// Session already has an active run and cannot accept another `/runs` request.
    #[error("session is busy")]
    SessionBusy {
        /// Active run currently blocking the session, if known.
        active_run_id: Option<RunId>,
    },
    /// A session with the requested identity already exists.
    #[error("session already exists: {0}")]
    SessionAlreadyExists(SessionId),
    /// Target run is no longer the active run of the session.
    #[error("stale run {actual}; active run is {expected:?}")]
    StaleRun {
        /// Currently active run identity, if any.
        expected: Option<RunId>,
        /// Caller-supplied target run identity.
        actual: RunId,
    },
    /// Approval request was already resolved with a conflicting decision.
    #[error("conflicting approval response: {0}")]
    ApprovalConflict(ApprovalId),
    /// `Idempotency-Key` was reused with a different request payload.
    #[error("idempotency key was already used with a different request payload")]
    IdempotencyConflict,
    /// Submitted approval decision is not permitted for this approval request.
    #[error("{0}")]
    InvalidApprovalDecision(String),
    /// Pagination cursor is malformed or incompatible with the query.
    #[error("{0}")]
    InvalidCursor(String),
    /// Compaction boundary item does not lie on a valid retention boundary.
    #[error("{0}")]
    InvalidCompactionBoundary(String),
    /// Prompt context exceeded model window limits after bounded Layer 4 overflow recovery.
    #[error("{message}")]
    ContextOverflow {
        /// Human-readable overflow diagnostic message.
        message: String,
        /// Structured diagnostic metadata (`modelId`, `tokensBefore`, `tokensAfter`, `breakdown`, `hint`).
        details: serde_json::Map<String, serde_json::Value>,
    },
    /// Session JSONL log is exclusively locked by another active owner.
    #[error("session log is locked by another active owner: {0}")]
    SessionLocked(String),
    /// Server capacity limits were exceeded; callers may retry after backoff.
    #[error("{message}")]
    ServerOverloaded {
        /// Suggested retry delay in seconds (surfaced in HTTP `Retry-After`).
        retry_after_secs: u64,
        /// Human-readable diagnostic.
        message: String,
    },
    /// Session entered an unrecoverable faulted state.
    #[error("session faulted: {0}")]
    SessionFaulted(String),
    /// Session JSONL log failed structural or schema integrity checks.
    #[error("session log is corrupt: {0}")]
    SessionCorrupt(String),
    /// Unexpected internal error.
    #[error("internal server error: {0}")]
    Internal(String),
    /// Server is shutting down and not accepting new work.
    #[error("server is shutting down")]
    ServerShuttingDown,
}

impl ServerError {
    /// Constructs an [`Self::InvalidParameter`] error with an optional offending parameter name.
    #[must_use]
    pub fn invalid_param(param: Option<&str>, message: impl Into<String>) -> Self {
        Self::InvalidParameter {
            param: param.map(str::to_owned),
            message: message.into(),
        }
    }

    /// Returns the canonical HTTP status code for this error per `docs/api.md`.
    #[must_use]
    pub const fn http_status_code(&self) -> u16 {
        match self {
            Self::MalformedJson(_) | Self::InvalidParameter { .. } | Self::BlankInput => 400,
            Self::Unauthenticated | Self::InvalidToken => 401,
            Self::Forbidden(_) | Self::WorkspaceNotAllowed(_) | Self::PolicyCeilingExceeded(_) => {
                403
            }
            Self::SessionNotFound(_)
            | Self::RunNotFound(_)
            | Self::ItemNotFound(_)
            | Self::ApprovalNotFound(_)
            | Self::ModelNotFound(_)
            | Self::SkillNotFound(_)
            | Self::ArtifactNotFound(_)
            | Self::RouteNotFound(_) => 404,
            Self::WaitTimeout { .. } => 408,
            Self::SessionBusy { .. }
            | Self::SessionAlreadyExists(_)
            | Self::StaleRun { .. }
            | Self::ApprovalConflict(_)
            | Self::IdempotencyConflict
            | Self::AmbiguousPrefix { .. } => 409,
            Self::UnsupportedMediaType(_) => 415,
            Self::InvalidApprovalDecision(_)
            | Self::InvalidCursor(_)
            | Self::InvalidCompactionBoundary(_)
            | Self::ContextOverflow { .. }
            | Self::NonTextArtifact(_) => 422,
            Self::SessionLocked(_) => 423,
            Self::ServerOverloaded { .. } => 429,
            Self::SessionFaulted(_) | Self::SessionCorrupt(_) | Self::Internal(_) => 500,
            Self::ServerShuttingDown => 503,
        }
    }

    /// Returns the `Retry-After` delay in seconds when applicable (`429 server_overloaded`).
    #[must_use]
    pub const fn retry_after_secs(&self) -> Option<u64> {
        match self {
            Self::ServerOverloaded {
                retry_after_secs, ..
            } => Some(*retry_after_secs),
            _ => None,
        }
    }

    /// Converts this error into a canonical [`ApiErrorBody`].
    #[must_use]
    pub fn to_api_error_body(&self) -> ApiErrorBody {
        match self {
            Self::MalformedJson(msg) => ApiErrorBody::new(ErrorCode::MalformedJson, msg.clone()),
            Self::InvalidParameter { param, message } => {
                let mut body = ApiErrorBody::new(ErrorCode::InvalidParameter, message.clone());
                if let Some(param) = param {
                    body = body.with_param(param.clone());
                }
                body
            }
            Self::BlankInput => ApiErrorBody::new(ErrorCode::BlankInput, self.to_string()),
            Self::Unauthenticated => {
                ApiErrorBody::new(ErrorCode::Unauthenticated, self.to_string())
            }
            Self::InvalidToken => ApiErrorBody::new(ErrorCode::InvalidToken, self.to_string()),
            Self::Forbidden(msg) => ApiErrorBody::new(ErrorCode::Forbidden, msg.clone()),
            Self::WorkspaceNotAllowed(_) => {
                ApiErrorBody::new(ErrorCode::WorkspaceNotAllowed, self.to_string())
                    .with_param("cwd")
            }
            Self::PolicyCeilingExceeded(msg) => {
                ApiErrorBody::new(ErrorCode::PolicyCeilingExceeded, msg.clone())
                    .with_param("permissions")
            }
            Self::SessionNotFound(_) => {
                ApiErrorBody::new(ErrorCode::SessionNotFound, self.to_string())
            }
            Self::RunNotFound(_) => ApiErrorBody::new(ErrorCode::RunNotFound, self.to_string()),
            Self::ItemNotFound(_) => ApiErrorBody::new(ErrorCode::ItemNotFound, self.to_string()),
            Self::ApprovalNotFound(_) => {
                ApiErrorBody::new(ErrorCode::ApprovalNotFound, self.to_string())
            }
            Self::ModelNotFound(_) => {
                ApiErrorBody::new(ErrorCode::ModelNotFound, self.to_string()).with_param("modelId")
            }
            Self::SkillNotFound(_) => {
                ApiErrorBody::new(ErrorCode::SkillNotFound, self.to_string()).with_param("name")
            }
            Self::ArtifactNotFound(_) => {
                ApiErrorBody::new(ErrorCode::ArtifactNotFound, self.to_string())
            }
            Self::NonTextArtifact(_) => {
                ApiErrorBody::new(ErrorCode::NonTextArtifact, self.to_string())
            }
            Self::UnsupportedMediaType(_) => {
                ApiErrorBody::new(ErrorCode::UnsupportedMediaType, self.to_string())
            }
            Self::AmbiguousPrefix { prefix, candidates } => {
                let mut details = serde_json::Map::new();
                details.insert("prefix".into(), serde_json::Value::String(prefix.clone()));
                details.insert(
                    "candidates".into(),
                    serde_json::Value::Array(
                        candidates
                            .iter()
                            .map(|id| serde_json::Value::String(id.to_string()))
                            .collect(),
                    ),
                );
                ApiErrorBody::new(ErrorCode::AmbiguousPrefix, self.to_string())
                    .with_param("prefix")
                    .with_details(details)
            }
            Self::RouteNotFound(msg) => {
                ApiErrorBody::custom(ErrorType::NotFoundError, "not_found", msg.clone(), false)
            }
            Self::WaitTimeout { timeout_ms } => {
                let mut details = serde_json::Map::new();
                details.insert(
                    "timeoutMs".into(),
                    serde_json::Value::Number((*timeout_ms).into()),
                );
                ApiErrorBody::new(ErrorCode::WaitTimeout, self.to_string()).with_details(details)
            }
            Self::SessionBusy { active_run_id } => {
                let mut body = ApiErrorBody::new(ErrorCode::SessionBusy, self.to_string());
                if let Some(run_id) = active_run_id {
                    let mut details = serde_json::Map::new();
                    details.insert(
                        "activeRunId".into(),
                        serde_json::Value::String(run_id.to_string()),
                    );
                    body = body.with_details(details);
                }
                body
            }
            Self::SessionAlreadyExists(_) => {
                ApiErrorBody::new(ErrorCode::SessionAlreadyExists, self.to_string())
            }
            Self::StaleRun { expected, actual } => {
                let mut details = serde_json::Map::new();
                details.insert(
                    "actualRunId".into(),
                    serde_json::Value::String(actual.to_string()),
                );
                if let Some(expected) = expected {
                    details.insert(
                        "activeRunId".into(),
                        serde_json::Value::String(expected.to_string()),
                    );
                }
                ApiErrorBody::new(ErrorCode::StaleRun, self.to_string()).with_details(details)
            }
            Self::ApprovalConflict(_) => {
                ApiErrorBody::new(ErrorCode::ApprovalConflict, self.to_string())
            }
            Self::IdempotencyConflict => {
                ApiErrorBody::new(ErrorCode::IdempotencyConflict, self.to_string())
            }
            Self::InvalidApprovalDecision(msg) => {
                ApiErrorBody::new(ErrorCode::InvalidApprovalDecision, msg.clone())
                    .with_param("decision")
            }
            Self::InvalidCursor(msg) => {
                ApiErrorBody::new(ErrorCode::InvalidCursor, msg.clone()).with_param("cursor")
            }
            Self::InvalidCompactionBoundary(msg) => {
                ApiErrorBody::new(ErrorCode::InvalidCompactionBoundary, msg.clone())
            }
            Self::ContextOverflow { message, details } => {
                let body = ApiErrorBody::new(ErrorCode::ContextOverflow, message.clone());
                if details.is_empty() {
                    body
                } else {
                    body.with_details(details.clone())
                }
            }
            Self::SessionLocked(_) => ApiErrorBody::new(ErrorCode::SessionLocked, self.to_string()),
            Self::ServerOverloaded { message, .. } => {
                ApiErrorBody::new(ErrorCode::ServerOverloaded, message.clone())
            }
            Self::SessionFaulted(_) => {
                ApiErrorBody::new(ErrorCode::SessionFaulted, self.to_string())
            }
            Self::SessionCorrupt(_) => {
                ApiErrorBody::new(ErrorCode::SessionCorrupt, self.to_string())
            }
            Self::Internal(_) => ApiErrorBody::new(ErrorCode::InternalError, self.to_string()),
            Self::ServerShuttingDown => {
                ApiErrorBody::new(ErrorCode::ServerShuttingDown, self.to_string())
            }
        }
    }

    /// Converts this error into a canonical [`ApiErrorEnvelope`].
    #[must_use]
    pub fn to_api_error_envelope(&self) -> ApiErrorEnvelope {
        self.to_api_error_body().into_envelope()
    }
}

impl From<StoreError> for ServerError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::NotFound(id) => Self::SessionNotFound(id),
            StoreError::Locked(path) => Self::SessionLocked(path.display().to_string()),
            StoreError::Corrupt { record_seq, reason } => {
                Self::SessionCorrupt(format!("record {record_seq}: {reason}"))
            }
            StoreError::UnsupportedSchemaVersion { found, expected } => Self::SessionCorrupt(
                format!("unsupported session schema version {found} (expected {expected})"),
            ),
            StoreError::Invalid(msg) => Self::InvalidParameter {
                param: None,
                message: msg,
            },
            StoreError::InvalidCursor(msg) => Self::InvalidCursor(msg),
            StoreError::InvalidCompactionBoundary(msg) => Self::InvalidCompactionBoundary(msg),
            StoreError::UnknownRun(id) => Self::RunNotFound(id),
            StoreError::UnknownItem(id) => Self::ItemNotFound(id),
            StoreError::UnknownApproval(id) => Self::ApprovalNotFound(id),
            StoreError::ApprovalConflict(id) => Self::ApprovalConflict(id),
            StoreError::Busy { active_run_id } => Self::SessionBusy { active_run_id },
            StoreError::StaleRun { expected, actual } => Self::StaleRun { expected, actual },
            StoreError::ArtifactNotFound(id) => Self::ArtifactNotFound(id),
            StoreError::NonTextArtifact(id) => Self::NonTextArtifact(id),
            StoreError::UnsupportedMediaType(mt) => Self::UnsupportedMediaType(mt),
            StoreError::ArtifactLimitExceeded { limit_bytes } => Self::InvalidParameter {
                param: None,
                message: format!("memory artifact quota exceeded ({limit_bytes} bytes)"),
            },
            StoreError::AmbiguousPrefix { prefix, candidates } => {
                Self::AmbiguousPrefix { prefix, candidates }
            }
            StoreError::Io { path, source } => {
                Self::Internal(format!("I/O error accessing {}: {source}", path.display()))
            }
            other => Self::Internal(other.to_string()),
        }
    }
}

impl From<SessionError> for ServerError {
    fn from(error: SessionError) -> Self {
        match error {
            SessionError::Store(err) => Self::from(err),
            SessionError::BlankInput => Self::BlankInput,
            SessionError::InvalidInput(msg) => Self::InvalidParameter {
                param: Some("input".into()),
                message: msg,
            },
            SessionError::Invalid(msg) => Self::InvalidParameter {
                param: None,
                message: msg,
            },
            SessionError::InvalidApprovalDecision(msg) => Self::InvalidApprovalDecision(msg),
            SessionError::UnknownSkill(name) => Self::SkillNotFound(name),
            SessionError::ContextOverflow { message, details } => {
                Self::ContextOverflow { message, details }
            }
            SessionError::Faulted(msg) => Self::SessionFaulted(msg),
            SessionError::Closed => Self::SessionFaulted("session is closed".into()),
            SessionError::ShuttingDown => Self::ServerShuttingDown,
            SessionError::Tools(err) => Self::InvalidParameter {
                param: Some("builtinTools".into()),
                message: err.to_string(),
            },
            SessionError::Incomplete { reason, .. } => Self::Internal(reason),
            SessionError::Run { .. } => {
                let api = error.to_api_error();
                if api.known_code() == Some(ErrorCode::ContextOverflow) {
                    Self::ContextOverflow {
                        message: api.message,
                        details: api.details.unwrap_or_default(),
                    }
                } else {
                    Self::Internal(api.message)
                }
            }
            SessionError::RunFailed(inner) => match inner.as_ref() {
                SessionError::Store(err) => Self::from(match err {
                    StoreError::NotFound(id) => StoreError::NotFound(id.clone()),
                    StoreError::Locked(path) => StoreError::Locked(path.clone()),
                    StoreError::Corrupt { record_seq, reason } => StoreError::Corrupt {
                        record_seq: *record_seq,
                        reason: reason.clone(),
                    },
                    StoreError::UnknownRun(id) => StoreError::UnknownRun(id.clone()),
                    StoreError::UnknownItem(id) => StoreError::UnknownItem(id.clone()),
                    StoreError::UnknownApproval(id) => StoreError::UnknownApproval(id.clone()),
                    StoreError::ApprovalConflict(id) => StoreError::ApprovalConflict(id.clone()),
                    StoreError::Busy { active_run_id } => StoreError::Busy {
                        active_run_id: active_run_id.clone(),
                    },
                    StoreError::StaleRun { expected, actual } => StoreError::StaleRun {
                        expected: expected.clone(),
                        actual: actual.clone(),
                    },
                    StoreError::ArtifactNotFound(id) => StoreError::ArtifactNotFound(id.clone()),
                    StoreError::NonTextArtifact(id) => StoreError::NonTextArtifact(id.clone()),
                    StoreError::InvalidCompactionBoundary(msg) => {
                        StoreError::InvalidCompactionBoundary(msg.clone())
                    }
                    other => StoreError::Invalid(other.to_string()),
                }),
                SessionError::BlankInput => Self::BlankInput,
                SessionError::UnknownSkill(name) => Self::SkillNotFound(name.clone()),
                SessionError::ContextOverflow { message, details } => Self::ContextOverflow {
                    message: message.clone(),
                    details: details.clone(),
                },
                SessionError::ShuttingDown => Self::ServerShuttingDown,
                SessionError::Faulted(msg) => Self::SessionFaulted(msg.clone()),
                other => {
                    let api = other.to_api_error();
                    if api.known_code() == Some(ErrorCode::ContextOverflow) {
                        Self::ContextOverflow {
                            message: api.message,
                            details: api.details.unwrap_or_default(),
                        }
                    } else {
                        Self::Internal(other.to_string())
                    }
                }
            },
            SessionError::Io { path, source } => {
                Self::Internal(format!("I/O error accessing {}: {source}", path.display()))
            }
            other => Self::Internal(other.to_string()),
        }
    }
}

impl From<RuntimeError> for ServerError {
    fn from(error: RuntimeError) -> Self {
        match error {
            RuntimeError::Closed | RuntimeError::ShuttingDown => Self::ServerShuttingDown,
            RuntimeError::UnknownSession(id) => Self::SessionNotFound(id),
            RuntimeError::DuplicateSession(id) => Self::SessionAlreadyExists(id),
            RuntimeError::Session(err) => Self::from(err),
            other => Self::Internal(other.to_string()),
        }
    }
}
