//! Centralized error types for `rpi-harness`.

use rpi_protocol::{ApiErrorBody, ErrorCode, ErrorType, RunId, SessionId};
use rpi_session::StoreError;
use serde_json::{Map, Value};
use std::{error::Error as _, path::PathBuf, sync::Arc};

pub(crate) fn tool_failure(
    context: &str,
    error: impl std::error::Error + Send + Sync + 'static,
) -> rpi_agent::ToolError {
    rpi_agent::ToolError::new(format!("{context}: {error}")).with_source(error)
}

/// Session setup, persistence, query, or execution failure; history remains inspectable.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SessionError {
    /// Persistence, state-machine, artifact, or store query error from `rpi-session`.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// A local workspace resource could not be loaded or accessed.
    #[error("cannot access {path}: {source}")]
    Io {
        /// Resource path.
        path: PathBuf,
        /// Original filesystem error.
        #[source]
        source: std::io::Error,
    },
    /// Submitted user input contained no non-whitespace text or multimodal content.
    #[error("input must not be blank")]
    BlankInput,
    /// Submitted user input contained unsupported or malformed content parts.
    #[error("invalid input: {0}")]
    InvalidInput(String),
    /// Invalid execution settings or operation parameters, before starting any work.
    #[error("invalid session parameter: {0}")]
    Invalid(String),
    /// Requested approval decision is not permitted for the target request.
    #[error("invalid approval decision: {0}")]
    InvalidApprovalDecision(String),
    /// Requested skill is not available in this session's workspace.
    #[error("unknown skill: {0}")]
    UnknownSkill(String),
    /// Prompt context exceeded model window limits after bounded Layer 4 overflow recovery.
    #[error("{message}")]
    ContextOverflow {
        /// Human-readable overflow diagnostic message.
        message: String,
        /// Structured diagnostic metadata (`modelId`, `tokensBefore`, `tokensAfter`, `breakdown`, `hint`).
        details: Map<String, Value>,
    },
    /// A previous uncertain commit prevents further work until the log is reopened.
    #[error("session storage faulted: {0}")]
    Faulted(String),
    /// Session owner has closed and stopped accepting commands.
    #[error("session is closed")]
    Closed,
    /// Runtime shutdown has started and new work cannot be accepted.
    #[error("runtime is shutting down")]
    ShuttingDown,
    /// Built-in or extension tools failed core registration.
    #[error(transparent)]
    Tools(#[from] rpi_agent::ToolRegistrationError),
    /// Core settled but the model did not provide a complete final answer.
    #[error("run {run_id} has no complete answer: {reason}")]
    Incomplete {
        /// Settled run identity.
        run_id: RunId,
        /// Model termination or missing output diagnostic.
        reason: String,
    },
    /// The run failed after acceptance; inspect the session's history and run details.
    #[error("run {run_id} failed: {source}")]
    Run {
        /// Failed run identity.
        run_id: RunId,
        /// Core failure including any uncommitted model draft.
        #[source]
        source: Box<rpi_agent::AgentError>,
    },
    /// Reusable failure shared across multiple waiters or concurrent closers.
    #[error("run failed: {0}")]
    RunFailed(#[source] Arc<SessionError>),
}

impl SessionError {
    /// Converts this error into a sanitized protocol [`ApiErrorBody`].
    #[must_use]
    pub fn to_api_error(&self) -> ApiErrorBody {
        match self {
            Self::Store(err) => err.to_api_error(),
            Self::BlankInput => ApiErrorBody::new(ErrorCode::BlankInput, self.to_string()),
            Self::InvalidInput(msg) => {
                ApiErrorBody::new(ErrorCode::InvalidParameter, msg.clone()).with_param("input")
            }
            Self::Invalid(msg) => ApiErrorBody::new(ErrorCode::InvalidParameter, msg.clone()),
            Self::InvalidApprovalDecision(msg) => {
                ApiErrorBody::new(ErrorCode::InvalidApprovalDecision, msg.clone())
                    .with_param("decision")
            }
            Self::UnknownSkill(_) => ApiErrorBody::new(ErrorCode::SkillNotFound, self.to_string()),
            Self::ContextOverflow { message, details } => {
                let body = ApiErrorBody::new(ErrorCode::ContextOverflow, message.clone());
                if details.is_empty() {
                    body
                } else {
                    body.with_details(details.clone())
                }
            }
            Self::Faulted(_) | Self::Closed => {
                ApiErrorBody::new(ErrorCode::SessionFaulted, self.to_string())
            }
            Self::ShuttingDown => {
                ApiErrorBody::new(ErrorCode::ServerShuttingDown, self.to_string())
            }
            Self::Tools(err) => ApiErrorBody::new(ErrorCode::InvalidParameter, err.to_string()),
            Self::Incomplete { reason, .. } => ApiErrorBody::custom(
                ErrorType::ServerError,
                "run_incomplete",
                reason.clone(),
                false,
            ),
            Self::Run { source, .. } => sanitize_agent_error(source),
            Self::RunFailed(inner) => inner.to_api_error(),
            Self::Io { .. } => ApiErrorBody::new(ErrorCode::InternalError, self.to_string()),
        }
    }
}

pub(crate) fn sanitize_stream_error(error: &rpi_ai::StreamError) -> ApiErrorBody {
    if error.kind() == rpi_ai::StreamErrorKind::ContextOverflow {
        return ApiErrorBody::new(ErrorCode::ContextOverflow, error.to_string());
    }
    let retryable_status = error
        .status()
        .is_some_and(|status| status == 408 || status == 429 || (500..600).contains(&status));
    let retryable = match error.kind() {
        rpi_ai::StreamErrorKind::Http => error.status().is_none() || retryable_status,
        rpi_ai::StreamErrorKind::Timeout
        | rpi_ai::StreamErrorKind::Truncated
        | rpi_ai::StreamErrorKind::Sse => true,
        rpi_ai::StreamErrorKind::Provider => retryable_status,
        _ => false,
    };
    let error_type = match error.status() {
        Some(401) => ErrorType::AuthenticationError,
        Some(403) => ErrorType::PermissionError,
        Some(408) => ErrorType::TimeoutError,
        Some(429) => ErrorType::RateLimitError,
        _ => match error.kind() {
            rpi_ai::StreamErrorKind::Timeout => ErrorType::TimeoutError,
            _ => ErrorType::ServerError,
        },
    };
    let code = match error.kind() {
        rpi_ai::StreamErrorKind::Http => "upstream_http_error",
        rpi_ai::StreamErrorKind::Timeout => "upstream_timeout",
        rpi_ai::StreamErrorKind::Truncated => "upstream_stream_truncated",
        rpi_ai::StreamErrorKind::Sse => "upstream_sse_error",
        rpi_ai::StreamErrorKind::Provider => "upstream_provider_error",
        rpi_ai::StreamErrorKind::Cancelled => "cancelled",
        _ => "model_stream_error",
    };
    ApiErrorBody::custom(error_type, code, error.to_string(), retryable)
}

pub(crate) fn sanitize_agent_error(error: &rpi_agent::AgentError) -> ApiErrorBody {
    match error.kind() {
        rpi_agent::AgentErrorKind::Stream(stream) => sanitize_stream_error(stream),
        rpi_agent::AgentErrorKind::Request(req) => ApiErrorBody::custom(
            ErrorType::InvalidRequestError,
            "model_request_error",
            req.to_string(),
            false,
        ),
        rpi_agent::AgentErrorKind::Hook(hook) => {
            let mut cursor: Option<&(dyn std::error::Error + 'static)> = hook.source();
            while let Some(err) = cursor {
                if let Some(session_err) = err.downcast_ref::<SessionError>() {
                    return session_err.to_api_error();
                }
                cursor = err.source();
            }
            ApiErrorBody::custom(
                ErrorType::ServerError,
                "hook_error",
                hook.to_string(),
                false,
            )
        }
        rpi_agent::AgentErrorKind::Commit(commit) => ApiErrorBody::custom(
            ErrorType::ServerError,
            "session_faulted",
            commit.to_string(),
            false,
        ),
        rpi_agent::AgentErrorKind::Tools(tools) => {
            ApiErrorBody::new(ErrorCode::InvalidParameter, tools.to_string())
        }
        _ => ApiErrorBody::new(ErrorCode::InternalError, error.to_string()),
    }
}

pub(crate) fn io(path: impl Into<PathBuf>, source: std::io::Error) -> SessionError {
    SessionError::Io {
        path: path.into(),
        source,
    }
}

/// Runtime routing, lifecycle, or session ownership failure.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RuntimeError {
    /// The background runtime stopped accepting commands.
    #[error("runtime is closed")]
    Closed,
    /// Shutdown has started and new work cannot be accepted.
    #[error("runtime is shutting down")]
    ShuttingDown,
    /// The requested session is not registered.
    #[error("unknown session: {0}")]
    UnknownSession(SessionId),
    /// This session already has an active owner in the runtime.
    #[error("duplicate session: {0}")]
    DuplicateSession(SessionId),
    /// Setup, persistence, or control operation failed in a session.
    #[error(transparent)]
    Session(#[from] SessionError),
}
