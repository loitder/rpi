//! Centralized error definitions for `rpi-session`.

use rpi_protocol::{ApiErrorBody, ApprovalId, ArtifactId, ErrorCode, ItemId, RunId, SessionId};
use std::path::PathBuf;

/// Persistence, state-machine, artifact, or store query failure in `rpi-session`.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StoreError {
    /// Underlying filesystem error at `path`.
    #[error("cannot access {path}: {source}")]
    Io {
        /// Filesystem path involved in the operation.
        path: PathBuf,
        /// Original OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Target session does not exist in the store.
    #[error("session not found: {0}")]
    NotFound(SessionId),
    /// Target artifact does not exist in the session's artifact store.
    #[error("artifact not found: {0}")]
    ArtifactNotFound(ArtifactId),
    /// Requested artifact is binary (for example an image) and cannot be paged as UTF-8 text lines.
    #[error("artifact {0} is not a UTF-8 text artifact")]
    NonTextArtifact(ArtifactId),
    /// Artifact media type is outside the supported allowlist.
    #[error("unsupported artifact media type: {0}")]
    UnsupportedMediaType(String),
    /// In-memory ephemeral session exceeded its configured artifact byte quota.
    #[error("in-memory artifact storage limit exceeded ({limit_bytes} bytes)")]
    ArtifactLimitExceeded {
        /// Configured quota in bytes.
        limit_bytes: u64,
    },
    /// Target run does not exist in this session.
    #[error("unknown run: {0}")]
    UnknownRun(RunId),
    /// Target item or tree node does not exist in this session.
    #[error("unknown item: {0}")]
    UnknownItem(ItemId),
    /// Target approval request does not exist in this session.
    #[error("unknown approval: {0}")]
    UnknownApproval(ApprovalId),
    /// Session ID prefix matched multiple candidate sessions.
    #[error("ambiguous session prefix `{prefix}` matched {} sessions", candidates.len())]
    AmbiguousPrefix {
        /// Supplied prefix string.
        prefix: String,
        /// Matching candidate session identifiers.
        candidates: Vec<SessionId>,
    },
    /// Another active owner currently holds the exclusive file lock on `events.jsonl`.
    #[error("session log is already locked: {0}")]
    Locked(PathBuf),
    /// Session log failed structural, sequence, or state-machine integrity validation.
    #[error("corrupt session log at record {record_seq}: {reason}")]
    Corrupt {
        /// One-based sequence number of the invalid record.
        record_seq: u64,
        /// Human-readable integrity violation reason.
        reason: String,
    },
    /// Session log uses an unsupported schema version (for example legacy v3).
    #[error("unsupported schema version {found} (expected {expected})")]
    UnsupportedSchemaVersion {
        /// Schema version found in the file.
        found: u32,
        /// Schema version required by this build.
        expected: u32,
    },
    /// Operation or state-transition invariant was violated.
    #[error("invalid session operation: {0}")]
    Invalid(String),
    /// Pagination cursor is malformed or does not match the result set.
    #[error("invalid pagination cursor: {0}")]
    InvalidCursor(String),
    /// Compaction boundary is invalid or splits an unsettled tool batch.
    #[error("invalid compaction boundary: {0}")]
    InvalidCompactionBoundary(String),
    /// Approval request was already resolved with a conflicting decision.
    #[error("conflicting approval resolution: {0}")]
    ApprovalConflict(ApprovalId),
    /// Session already has an active run blocking this operation.
    #[error("session is busy")]
    Busy {
        /// Currently active run blocking the operation, if any.
        active_run_id: Option<RunId>,
    },
    /// Target run is no longer the active run of the session.
    #[error("stale run {actual}; active run is {expected:?}")]
    StaleRun {
        /// Currently active run identity, if any.
        expected: Option<RunId>,
        /// Caller-supplied run identity.
        actual: RunId,
    },
}

impl StoreError {
    /// Converts this storage or state-machine error into a sanitized protocol [`ApiErrorBody`].
    #[must_use]
    pub fn to_api_error(&self) -> ApiErrorBody {
        match self {
            Self::Io { .. } => ApiErrorBody::new(ErrorCode::InternalError, self.to_string()),
            Self::NotFound(_) => ApiErrorBody::new(ErrorCode::SessionNotFound, self.to_string()),
            Self::ArtifactNotFound(_) => {
                ApiErrorBody::new(ErrorCode::ArtifactNotFound, self.to_string())
            }
            Self::NonTextArtifact(_) => {
                ApiErrorBody::new(ErrorCode::NonTextArtifact, self.to_string())
            }
            Self::UnsupportedMediaType(_) => {
                ApiErrorBody::new(ErrorCode::UnsupportedMediaType, self.to_string())
            }
            Self::ArtifactLimitExceeded { .. } => {
                ApiErrorBody::new(ErrorCode::InvalidParameter, self.to_string())
            }
            Self::UnknownRun(_) => ApiErrorBody::new(ErrorCode::RunNotFound, self.to_string()),
            Self::UnknownItem(_) => ApiErrorBody::new(ErrorCode::ItemNotFound, self.to_string()),
            Self::UnknownApproval(_) => {
                ApiErrorBody::new(ErrorCode::ApprovalNotFound, self.to_string())
            }
            Self::AmbiguousPrefix { candidates, .. } => {
                let mut details = serde_json::Map::new();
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
                    .with_details(details)
            }
            Self::Locked(_) => ApiErrorBody::new(ErrorCode::SessionLocked, self.to_string()),
            Self::Corrupt { .. } | Self::UnsupportedSchemaVersion { .. } => {
                ApiErrorBody::new(ErrorCode::SessionCorrupt, self.to_string())
            }
            Self::Invalid(msg) => ApiErrorBody::new(ErrorCode::InvalidParameter, msg.clone()),
            Self::InvalidCursor(msg) => {
                ApiErrorBody::new(ErrorCode::InvalidCursor, msg.clone()).with_param("cursor")
            }
            Self::InvalidCompactionBoundary(msg) => {
                ApiErrorBody::new(ErrorCode::InvalidCompactionBoundary, msg.clone())
            }
            Self::ApprovalConflict(_) => {
                ApiErrorBody::new(ErrorCode::ApprovalConflict, self.to_string())
            }
            Self::Busy { active_run_id } => {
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
        }
    }
}

pub(crate) fn io(path: impl Into<PathBuf>, source: std::io::Error) -> StoreError {
    StoreError::Io {
        path: path.into(),
        source,
    }
}
