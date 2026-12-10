use rpi_protocol::{RunId, SessionId};
use std::path::PathBuf;

pub(crate) fn tool_failure(
    context: &str,
    error: impl std::error::Error + Send + Sync + 'static,
) -> rpi_agent::ToolError {
    rpi_agent::ToolError::new(format!("{context}: {error}")).with_source(error)
}

/// Session setup, input, or execution failure; history remains inspectable.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SessionError {
    /// A local resource could not be loaded or created.
    #[error("cannot access {path}: {source}")]
    Io {
        /// Resource path.
        path: PathBuf,
        /// Original filesystem error.
        #[source]
        source: std::io::Error,
    },
    /// Invalid settings or blank input, before starting any work.
    #[error("invalid session input: {0}")]
    Invalid(String),
    /// The session log is invalid or unsafe to recover.
    #[error("invalid session log at record {record_seq}: {reason}")]
    Corrupt {
        /// One-based record being read.
        record_seq: u64,
        /// Structural or semantic validation failure.
        reason: String,
    },
    /// Another owner already holds the writable session log.
    #[error("session log is already open: {0}")]
    Locked(PathBuf),
    /// A previous uncertain commit prevents further work until the log is reopened.
    #[error("session storage faulted: {0}")]
    Faulted(String),
    /// Built-in tools failed core registration.
    #[error(transparent)]
    Tools(#[from] rpi_agent::ToolRegistrationError),
    /// Core settled but the model did not provide a complete final answer.
    #[error("run {run_id:?} has no complete answer: {reason}")]
    Incomplete {
        /// Settled run identity.
        run_id: RunId,
        /// Model termination or missing output diagnostic.
        reason: String,
    },
    /// The run failed after acceptance; inspect the session's history and last result.
    #[error("run {run_id:?} failed: {source}")]
    Run {
        /// Failed run identity.
        run_id: RunId,
        /// Core failure including any uncommitted model draft.
        #[source]
        source: rpi_agent::AgentError,
    },
}

pub(crate) fn io(path: impl Into<PathBuf>, source: std::io::Error) -> SessionError {
    SessionError::Io {
        path: path.into(),
        source,
    }
}

/// Runtime routing, lifecycle, or session execution failure.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RuntimeError {
    /// No pending request with this identity belongs to the session.
    #[error("unknown or expired approval: {0}")]
    UnknownApproval(rpi_protocol::ApprovalId),
    /// A request already received a different response.
    #[error("conflicting approval response: {0}")]
    ApprovalConflict(rpi_protocol::ApprovalId),
    /// The requested decision was not offered by the host.
    #[error("invalid approval response: {0}")]
    InvalidApproval(String),
    /// The background owner stopped accepting commands.
    #[error("runtime is closed")]
    Closed,
    /// A structural operation requires an idle session.
    #[error("session is busy")]
    Busy,
    /// The requested session is not registered.
    #[error("unknown session: {0}")]
    UnknownSession(SessionId),
    /// This session already has an owner in the runtime.
    #[error("duplicate session: {0}")]
    DuplicateSession(SessionId),
    /// The target execution does not match the current execution.
    #[error("stale run {actual:?}; active run is {expected:?}")]
    StaleRun {
        /// Current execution, if any.
        expected: Option<RunId>,
        /// Execution targeted by the caller.
        actual: RunId,
    },
    /// The execution is absent from retained runtime results.
    #[error("unknown run: {0:?}")]
    UnknownRun(RunId),
    /// Setup or control operation failed in a session.
    #[error(transparent)]
    Session(#[from] SessionError),
    /// Reusable result of an execution failure for multiple waiters.
    #[error("run failed: {0}")]
    RunFailed(#[source] std::sync::Arc<SessionError>),
    /// Shutdown has started and new work cannot be accepted.
    #[error("runtime is shutting down")]
    ShuttingDown,
}
