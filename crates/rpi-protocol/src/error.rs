//! Protocol validation errors and canonical HTTP/RPC API error envelopes.

use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

/// Failure to parse a prefixed protocol identifier (`ses_*`, `run_*`, `itm_*`, `apr_*`, `art_*`).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseIdError {
    /// Identifier did not start with the required entity prefix.
    #[error("invalid {entity} id: expected prefix `{expected_prefix}`")]
    InvalidPrefix {
        /// Entity name (for example `"session"` or `"run"`).
        entity: &'static str,
        /// Required prefix (for example `"ses_"`).
        expected_prefix: &'static str,
    },
    /// Identifier had an empty suffix after its prefix.
    #[error("invalid {entity} id: suffix after `{expected_prefix}` must be non-empty")]
    EmptySuffix {
        /// Entity name.
        entity: &'static str,
        /// Required prefix.
        expected_prefix: &'static str,
    },
    /// Identifier suffix contained a character outside `[A-Za-z0-9_-]`.
    #[error("invalid {entity} id: suffix must contain only ASCII letters, digits, `_`, or `-`")]
    InvalidCharacters {
        /// Entity name.
        entity: &'static str,
    },
}

/// Failure to parse a decimal-encoded [`Sequence`](crate::Sequence).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseSequenceError {
    /// Input string was empty.
    #[error("sequence must be a non-empty base-10 integer string")]
    Empty,
    /// Input string contained non-digit characters.
    #[error("sequence must contain only ASCII digits")]
    InvalidDigits,
    /// Input integer overflowed `u64`.
    #[error("sequence overflows u64")]
    Overflow,
}

/// Failure to parse an ISO-8601 UTC [`Timestamp`](crate::Timestamp).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseTimestampError {
    /// Input string did not match `YYYY-MM-DDTHH:MM:SS(.fff...)?Z`.
    #[error("timestamp must be an ISO-8601 UTC string ending in `Z`")]
    InvalidFormat,
    /// Input date or clock component was outside valid calendar bounds.
    #[error("timestamp contains an out-of-range calendar or clock component")]
    OutOfRange,
}

/// Failure to parse a known [`ErrorCode`] from a string.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown error code `{0}`")]
pub struct ParseErrorCodeError(pub String);

/// High-level error category shared by HTTP REST and future RPC transports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ErrorType {
    /// Request syntax, parameter, or semantic validation failed.
    InvalidRequestError,
    /// Caller credentials were missing or invalid.
    AuthenticationError,
    /// Caller was not permitted to access the requested resource or policy ceiling.
    PermissionError,
    /// Target resource was not found.
    NotFoundError,
    /// Operation exceeded its caller-specified wait timeout.
    TimeoutError,
    /// Request conflicted with the current session, run, approval, or idempotency state.
    ConflictError,
    /// Server is temporarily overloaded and clients should back off.
    RateLimitError,
    /// Internal, storage corruption, faulted session, or shutdown failure.
    ServerError,
}

impl ErrorType {
    /// Returns the wire-format `snake_case` representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidRequestError => "invalid_request_error",
            Self::AuthenticationError => "authentication_error",
            Self::PermissionError => "permission_error",
            Self::NotFoundError => "not_found_error",
            Self::TimeoutError => "timeout_error",
            Self::ConflictError => "conflict_error",
            Self::RateLimitError => "rate_limit_error",
            Self::ServerError => "server_error",
        }
    }
}

impl fmt::Display for ErrorType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Canonical machine-readable error codes defined by the `rpi-server` contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ErrorCode {
    /// Request body was not valid JSON.
    MalformedJson,
    /// Query, path, header, or body parameter failed validation.
    InvalidParameter,
    /// Submitted user input contained no non-whitespace text or multimodal content.
    BlankInput,
    /// Authentication was required but no credentials were provided.
    Unauthenticated,
    /// Provided bearer token was rejected.
    InvalidToken,
    /// Authenticated caller lacks permission for the operation.
    Forbidden,
    /// Requested working directory is outside the server's allowed roots.
    WorkspaceNotAllowed,
    /// Requested permission policy exceeds the server's configured ceiling.
    PolicyCeilingExceeded,
    /// Target session does not exist.
    SessionNotFound,
    /// Target run does not exist in the session.
    RunNotFound,
    /// Target item does not exist in the session.
    ItemNotFound,
    /// Target approval request does not exist.
    ApprovalNotFound,
    /// Requested model profile is not configured on the server.
    ModelNotFound,
    /// Requested skill is not available in the session workspace.
    SkillNotFound,
    /// Target session artifact does not exist.
    ArtifactNotFound,
    /// Requested artifact is binary and cannot be read as UTF-8 text lines.
    NonTextArtifact,
    /// Uploaded or stored artifact media type is not in the supported allowlist.
    UnsupportedMediaType,
    /// Session identifier prefix matched multiple sessions.
    AmbiguousPrefix,
    /// Long-polling `/wait` call timed out before the run reached a terminal state.
    WaitTimeout,
    /// Session already has an active run and cannot accept another `/runs` request.
    SessionBusy,
    /// A session with the requested identity already exists.
    SessionAlreadyExists,
    /// Target run is no longer the active run of the session.
    StaleRun,
    /// Approval was already resolved with a conflicting decision.
    ApprovalConflict,
    /// `Idempotency-Key` was reused with a different request payload.
    IdempotencyConflict,
    /// Submitted approval decision is not allowed for this request.
    InvalidApprovalDecision,
    /// Pagination cursor is malformed or incompatible with the query.
    InvalidCursor,
    /// Compaction boundary item does not lie on a valid retention boundary.
    InvalidCompactionBoundary,
    /// Prompt context exceeded model window limits after bounded overflow recovery.
    ContextOverflow,
    /// Session JSONL log is exclusively locked by another active owner.
    SessionLocked,
    /// Server capacity limits were exceeded; retry after backoff.
    ServerOverloaded,
    /// Session entered a faulted state after an unrecoverable persistence or runtime error.
    SessionFaulted,
    /// Session JSONL log failed structural or schema integrity checks.
    SessionCorrupt,
    /// Unexpected internal server error.
    InternalError,
    /// Server is shutting down and not accepting new work.
    ServerShuttingDown,
}

impl ErrorCode {
    /// Returns the wire-format `snake_case` code string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MalformedJson => "malformed_json",
            Self::InvalidParameter => "invalid_parameter",
            Self::BlankInput => "blank_input",
            Self::Unauthenticated => "unauthenticated",
            Self::InvalidToken => "invalid_token",
            Self::Forbidden => "forbidden",
            Self::WorkspaceNotAllowed => "workspace_not_allowed",
            Self::PolicyCeilingExceeded => "policy_ceiling_exceeded",
            Self::SessionNotFound => "session_not_found",
            Self::RunNotFound => "run_not_found",
            Self::ItemNotFound => "item_not_found",
            Self::ApprovalNotFound => "approval_not_found",
            Self::ModelNotFound => "model_not_found",
            Self::SkillNotFound => "skill_not_found",
            Self::ArtifactNotFound => "artifact_not_found",
            Self::NonTextArtifact => "non_text_artifact",
            Self::UnsupportedMediaType => "unsupported_media_type",
            Self::AmbiguousPrefix => "ambiguous_prefix",
            Self::WaitTimeout => "wait_timeout",
            Self::SessionBusy => "session_busy",
            Self::SessionAlreadyExists => "session_already_exists",
            Self::StaleRun => "stale_run",
            Self::ApprovalConflict => "approval_conflict",
            Self::IdempotencyConflict => "idempotency_conflict",
            Self::InvalidApprovalDecision => "invalid_approval_decision",
            Self::InvalidCursor => "invalid_cursor",
            Self::InvalidCompactionBoundary => "invalid_compaction_boundary",
            Self::ContextOverflow => "context_overflow",
            Self::SessionLocked => "session_locked",
            Self::ServerOverloaded => "server_overloaded",
            Self::SessionFaulted => "session_faulted",
            Self::SessionCorrupt => "session_corrupt",
            Self::InternalError => "internal_error",
            Self::ServerShuttingDown => "server_shutting_down",
        }
    }

    /// Returns the canonical [`ErrorType`] associated with this code.
    #[must_use]
    pub const fn error_type(self) -> ErrorType {
        match self {
            Self::MalformedJson
            | Self::InvalidParameter
            | Self::BlankInput
            | Self::InvalidApprovalDecision
            | Self::InvalidCursor
            | Self::InvalidCompactionBoundary
            | Self::ContextOverflow
            | Self::NonTextArtifact
            | Self::UnsupportedMediaType => ErrorType::InvalidRequestError,
            Self::Unauthenticated | Self::InvalidToken => ErrorType::AuthenticationError,
            Self::Forbidden | Self::WorkspaceNotAllowed | Self::PolicyCeilingExceeded => {
                ErrorType::PermissionError
            }
            Self::SessionNotFound
            | Self::RunNotFound
            | Self::ItemNotFound
            | Self::ApprovalNotFound
            | Self::ModelNotFound
            | Self::SkillNotFound
            | Self::ArtifactNotFound => ErrorType::NotFoundError,
            Self::WaitTimeout => ErrorType::TimeoutError,
            Self::SessionBusy
            | Self::SessionAlreadyExists
            | Self::StaleRun
            | Self::ApprovalConflict
            | Self::IdempotencyConflict
            | Self::AmbiguousPrefix
            | Self::SessionLocked => ErrorType::ConflictError,
            Self::ServerOverloaded => ErrorType::RateLimitError,
            Self::SessionFaulted
            | Self::SessionCorrupt
            | Self::InternalError
            | Self::ServerShuttingDown => ErrorType::ServerError,
        }
    }

    /// Returns whether callers should generally treat this code as retryable.
    #[must_use]
    pub const fn default_retryable(self) -> bool {
        matches!(
            self,
            Self::WaitTimeout | Self::ServerOverloaded | Self::ServerShuttingDown
        )
    }

    /// Returns the default HTTP status code mapped by the `rpi-server` specification.
    #[must_use]
    pub const fn default_http_status(self) -> u16 {
        match self {
            Self::MalformedJson | Self::InvalidParameter | Self::BlankInput => 400,
            Self::Unauthenticated | Self::InvalidToken => 401,
            Self::Forbidden | Self::WorkspaceNotAllowed | Self::PolicyCeilingExceeded => 403,
            Self::SessionNotFound
            | Self::RunNotFound
            | Self::ItemNotFound
            | Self::ApprovalNotFound
            | Self::ModelNotFound
            | Self::SkillNotFound
            | Self::ArtifactNotFound => 404,
            Self::WaitTimeout => 408,
            Self::SessionBusy
            | Self::SessionAlreadyExists
            | Self::StaleRun
            | Self::ApprovalConflict
            | Self::IdempotencyConflict
            | Self::AmbiguousPrefix => 409,
            Self::UnsupportedMediaType => 415,
            Self::InvalidApprovalDecision
            | Self::InvalidCursor
            | Self::InvalidCompactionBoundary
            | Self::ContextOverflow
            | Self::NonTextArtifact => 422,
            Self::SessionLocked => 423,
            Self::ServerOverloaded => 429,
            Self::SessionFaulted | Self::SessionCorrupt | Self::InternalError => 500,
            Self::ServerShuttingDown => 503,
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<ErrorCode> for String {
    fn from(code: ErrorCode) -> Self {
        code.as_str().to_owned()
    }
}

impl FromStr for ErrorCode {
    type Err = ParseErrorCodeError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "malformed_json" => Ok(Self::MalformedJson),
            "invalid_parameter" => Ok(Self::InvalidParameter),
            "blank_input" => Ok(Self::BlankInput),
            "unauthenticated" => Ok(Self::Unauthenticated),
            "invalid_token" => Ok(Self::InvalidToken),
            "forbidden" => Ok(Self::Forbidden),
            "workspace_not_allowed" => Ok(Self::WorkspaceNotAllowed),
            "policy_ceiling_exceeded" => Ok(Self::PolicyCeilingExceeded),
            "session_not_found" => Ok(Self::SessionNotFound),
            "run_not_found" => Ok(Self::RunNotFound),
            "item_not_found" => Ok(Self::ItemNotFound),
            "approval_not_found" => Ok(Self::ApprovalNotFound),
            "model_not_found" => Ok(Self::ModelNotFound),
            "skill_not_found" => Ok(Self::SkillNotFound),
            "artifact_not_found" => Ok(Self::ArtifactNotFound),
            "non_text_artifact" => Ok(Self::NonTextArtifact),
            "unsupported_media_type" => Ok(Self::UnsupportedMediaType),
            "ambiguous_prefix" => Ok(Self::AmbiguousPrefix),
            "wait_timeout" => Ok(Self::WaitTimeout),
            "session_busy" => Ok(Self::SessionBusy),
            "session_already_exists" => Ok(Self::SessionAlreadyExists),
            "stale_run" => Ok(Self::StaleRun),
            "approval_conflict" => Ok(Self::ApprovalConflict),
            "idempotency_conflict" => Ok(Self::IdempotencyConflict),
            "invalid_approval_decision" => Ok(Self::InvalidApprovalDecision),
            "invalid_cursor" => Ok(Self::InvalidCursor),
            "invalid_compaction_boundary" => Ok(Self::InvalidCompactionBoundary),
            "context_overflow" => Ok(Self::ContextOverflow),
            "session_locked" => Ok(Self::SessionLocked),
            "server_overloaded" => Ok(Self::ServerOverloaded),
            "session_faulted" => Ok(Self::SessionFaulted),
            "session_corrupt" => Ok(Self::SessionCorrupt),
            "internal_error" => Ok(Self::InternalError),
            "server_shutting_down" => Ok(Self::ServerShuttingDown),
            other => Err(ParseErrorCodeError(other.to_owned())),
        }
    }
}

/// Structured error payload embedded in API responses, runs, sessions, and retry events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ApiErrorBody {
    /// High-level error category.
    #[serde(rename = "type")]
    pub error_type: ErrorType,
    /// Stable machine-readable error code (see [`ErrorCode`]); kept as `String` for forward compatibility.
    pub code: String,
    /// Human-readable diagnostic safe to surface to clients.
    pub message: String,
    /// Offending parameter or field path, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub param: Option<String>,
    /// Whether retrying the request may succeed without modifying it.
    pub retryable: bool,
    /// Server-assigned correlation identifier (`X-Request-Id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// Optional structured diagnostic metadata (for example `activeRunId`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Map<String, serde_json::Value>>,
}

impl ApiErrorBody {
    /// Creates an error body from a canonical [`ErrorCode`] using its default type and retryability.
    #[must_use]
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            error_type: code.error_type(),
            code: code.as_str().to_owned(),
            message: message.into(),
            param: None,
            retryable: code.default_retryable(),
            request_id: None,
            details: None,
        }
    }

    /// Creates an error body with an explicit custom code string.
    #[must_use]
    pub fn custom(
        error_type: ErrorType,
        code: impl Into<String>,
        message: impl Into<String>,
        retryable: bool,
    ) -> Self {
        Self {
            error_type,
            code: code.into(),
            message: message.into(),
            param: None,
            retryable,
            request_id: None,
            details: None,
        }
    }

    /// Attempts to resolve [`Self::code`] to a known [`ErrorCode`] variant.
    #[must_use]
    pub fn known_code(&self) -> Option<ErrorCode> {
        self.code.parse().ok()
    }

    /// Attaches the offending parameter name.
    #[must_use]
    pub fn with_param(mut self, param: impl Into<String>) -> Self {
        self.param = Some(param.into());
        self
    }

    /// Overrides the retryable flag.
    #[must_use]
    pub const fn with_retryable(mut self, retryable: bool) -> Self {
        self.retryable = retryable;
        self
    }

    /// Attaches the server request identifier.
    #[must_use]
    pub fn with_request_id(mut self, request_id: impl Into<String>) -> Self {
        self.request_id = Some(request_id.into());
        self
    }

    /// Attaches structured error metadata.
    #[must_use]
    pub fn with_details(mut self, details: serde_json::Map<String, serde_json::Value>) -> Self {
        self.details = Some(details);
        self
    }

    /// Wraps this error body into an [`ApiErrorEnvelope`].
    #[must_use]
    pub fn into_envelope(self) -> ApiErrorEnvelope {
        ApiErrorEnvelope { error: self }
    }
}

/// Top-level JSON error response returned by HTTP endpoints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ApiErrorEnvelope {
    /// Structured error details.
    pub error: ApiErrorBody,
}

impl ApiErrorEnvelope {
    /// Creates an error envelope from a canonical [`ErrorCode`] and message.
    #[must_use]
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            error: ApiErrorBody::new(code, message),
        }
    }
}

impl From<ApiErrorBody> for ApiErrorEnvelope {
    fn from(error: ApiErrorBody) -> Self {
        Self { error }
    }
}
