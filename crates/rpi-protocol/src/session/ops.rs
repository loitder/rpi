//! Session lifecycle, branching, skill expansion, artifact reading, and store maintenance DTOs.

use super::{Session, SessionOrigin, SessionStorage};
use crate::{ArtifactId, ItemId, ModelOptionsPatch, PermissionsConfig, Sequence, SessionId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Scope filter for `GET /v1/sessions`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum SessionScopeFilter {
    /// Include both loaded and persisted-only sessions.
    #[default]
    All,
    /// Include only sessions currently loaded in memory.
    Loaded,
    /// Include only persisted sessions discovered on disk.
    Persisted,
}

/// Archive visibility filter for `GET /v1/sessions`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ArchivedFilter {
    /// Exclude archived sessions (default).
    #[default]
    False,
    /// Return only archived sessions.
    True,
    /// Include both archived and non-archived sessions.
    All,
}

/// Request body for `POST /v1/sessions`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CreateSessionRequest {
    /// Optional human-readable session title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Optional working directory (must fall within server `allowedRoots` when configured).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Optional model profile identifier (defaults to server default model).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// Optional storage lifecycle mode (`memory`, `draft`, or `persisted`).
    /// Defaults to host `[sessions].lazy_materialize` policy when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persistence: Option<SessionStorage>,
    /// Optional explicit session provenance (defaults to [`SessionOrigin::User`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<SessionOrigin>,
    /// Optional initial model generation options.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<ModelOptionsPatch>,
    /// Optional permission policy (intersected with server ceiling).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<PermissionsConfig>,
    /// Optional approval timeout in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_timeout_ms: Option<u64>,
    /// Optional ordered list of enabled built-in tool names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub builtin_tools: Option<Vec<String>>,
    /// Optional default `maxSteps` limit for runs in this session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_steps: Option<usize>,
    /// Optional arbitrary key-value metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<BTreeMap<String, String>>,
}

/// Request body for `PATCH /v1/sessions/{sessionId}`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct UpdateSessionRequest {
    /// Updated session title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Replacement metadata key-value entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<BTreeMap<String, String>>,
    /// Archive or unarchive the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
    /// Updated model profile identifier (permitted only while the session is idle).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// Updated model generation options (permitted only while the session is idle).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<ModelOptionsPatch>,
}

/// Request body for `POST /v1/sessions/{sessionId}/open`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct OpenSessionRequest {
    /// Optional model profile identifier override when resuming the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// Optional model option overrides for the loaded owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<ModelOptionsPatch>,
    /// Optional permission policy override (intersected with server ceiling).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<PermissionsConfig>,
    /// Optional default `maxSteps` override for runs in this session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_steps: Option<usize>,
    /// Optional approval timeout override in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_timeout_ms: Option<u64>,
}

/// Diagnostics describing crash recovery actions performed while opening a persisted session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct RecoverySummary {
    /// Trailing partial bytes truncated from an incomplete last JSONL line.
    pub truncated_tail_bytes: u64,
    /// Number of previously in-flight runs settled as `incomplete` (`interrupted`).
    pub interrupted_runs: usize,
    /// Number of previously pending approvals marked `expired`.
    pub expired_approvals: usize,
}

/// Response body for `POST /v1/sessions/{sessionId}/open`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct OpenSessionResponse {
    /// Loaded session snapshot.
    pub session: Session,
    /// Recovery diagnostics, present when crash recovery repaired the log or settled interrupted work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovered: Option<RecoverySummary>,
}

/// Request body for `POST /v1/sessions/{sessionId}/close`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CloseSessionRequest {
    /// Whether to force cancellation and closure if a run is currently active (defaults to `false`).
    #[serde(default)]
    pub force: bool,
}

/// Response body for `POST /v1/sessions/{sessionId}/close`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CloseSessionResponse {
    /// Closed session identity (`ses_*`).
    pub id: SessionId,
    /// Always `true` once the session has been closed and unloaded.
    pub closed: bool,
}

/// Response body for `DELETE /v1/sessions/{sessionId}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct DeleteSessionResponse {
    /// Permanently deleted session identity (`ses_*`).
    pub id: SessionId,
    /// Always `true` once the persisted session log has been removed.
    pub deleted: bool,
}

/// Request body for `POST /v1/sessions/{sessionId}/fork`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ForkSessionRequest {
    /// Optional inclusive item boundary to fork from (defaults to the active branch head).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_item_id: Option<ItemId>,
    /// Optional title for the forked child session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Optional metadata for the forked child session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<BTreeMap<String, String>>,
}

/// Request body for `POST /v1/sessions/{sessionId}/checkout`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CheckoutRequest {
    /// Target branch head item, or `None` (`null`) to check out an empty context.
    #[serde(default)]
    pub item_id: Option<ItemId>,
}

/// Response body for `POST /v1/sessions/{sessionId}/checkout`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CheckoutResponse {
    /// Resulting active branch head item, or `None` (`null`) for an empty context.
    pub head_item_id: Option<ItemId>,
    /// Durable commit sequence after moving the branch pointer.
    pub record_seq: Sequence,
}

/// Request body for `POST /v1/sessions/{sessionId}/skills/{name}/expand`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ExpandSkillRequest {
    /// Optional argument string appended when expanding the skill instructions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<String>,
}

/// Response body for `POST /v1/sessions/{sessionId}/skills/{name}/expand`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ExpandSkillResponse {
    /// Resolved skill name.
    pub name: String,
    /// Path to the skill's `SKILL.md` file on disk.
    pub path: String,
    /// Server-expanded prompt text ready to submit as run input.
    pub expanded_text: String,
}

/// Paginated line slice returned by `GET /v1/sessions/{sessionId}/artifacts/{artifactId}/lines`.
///
/// `offset` is a 1-based starting line number; `lines` contains raw line strings without
/// pre-formatted line-number prefixes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ArtifactLinesPage {
    /// Artifact identifier (`art_*`).
    pub artifact_id: ArtifactId,
    /// Media type of the text artifact (for example `"text/plain; charset=utf-8"`).
    pub media_type: String,
    /// Total byte length of the full artifact on disk or in memory.
    pub total_bytes: u64,
    /// Total number of lines in the full artifact.
    pub total_lines: usize,
    /// 1-based starting line offset of this page.
    pub offset: usize,
    /// Maximum number of lines requested for this page.
    pub limit: usize,
    /// Whether additional lines exist beyond this page.
    pub has_more: bool,
    /// Raw UTF-8 lines in this page.
    pub lines: Vec<String>,
}

/// Response body for `GET /v1/sessions/resolve?prefix=...`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ResolveSessionPrefixResponse {
    /// Uniquely resolved session identity (`ses_*`).
    pub session_id: SessionId,
}

/// Output format for `GET /v1/sessions/{sessionId}/export`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    /// Human-readable Markdown transcript.
    #[default]
    Markdown,
    /// Machine-readable JSON export.
    Json,
}

/// Exported transcript payload returned by `GET /v1/sessions/{sessionId}/export`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ExportedSession {
    /// Exported session identity (`ses_*`).
    pub session_id: SessionId,
    /// Format of [`Self::content`].
    pub format: ExportFormat,
    /// Rendered export payload.
    pub content: String,
}

/// Request body for `POST /v1/sessions/gc`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct GcOptions {
    /// When `true`, report reclaimable targets without removing any files.
    #[serde(default)]
    pub dry_run: bool,
    /// Remove archived sessions whose `updatedAt` is older than this many days (never removes
    /// unarchived or currently locked sessions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub older_than_days: Option<u32>,
    /// Remove orphaned `.*.tmp` artifact/metadata temporary files in unlocked sessions.
    #[serde(default)]
    pub clean_orphan_tmp: bool,
    /// Remove crash tail backup files under `backups/` older than this many days.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clean_backups_older_than_days: Option<u32>,
}

/// Summary returned by `POST /v1/sessions/gc`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct GcReport {
    /// Whether this run was a dry run.
    pub dry_run: bool,
    /// Archived sessions removed (or eligible for removal during dry run).
    #[serde(default)]
    pub removed_sessions: Vec<SessionId>,
    /// Eligible archived sessions skipped because another owner holds their file lock.
    #[serde(default)]
    pub skipped_locked: Vec<SessionId>,
    /// Number of orphaned temporary files removed (or eligible during dry run).
    pub removed_orphan_tmp_files: usize,
    /// Number of stale tail backup files removed (or eligible during dry run).
    pub removed_backup_files: usize,
    /// Total bytes reclaimed (or reclaimable during dry run).
    pub reclaimed_bytes: u64,
}

/// Target scope for `POST /v1/sessions/repair`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(tag = "scope", rename_all = "snake_case")]
pub enum RepairTarget {
    /// Repair a single persisted session by ID.
    One {
        /// Target session identity (`ses_*`).
        #[serde(rename = "sessionId")]
        session_id: SessionId,
    },
    /// Scan and repair all unlocked persisted sessions in the store.
    All,
}

/// Record of incomplete trailing JSONL bytes backed up and truncated for one session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct TruncatedTailRecord {
    /// Repaired session identity (`ses_*`).
    pub session_id: SessionId,
    /// Number of incomplete trailing bytes truncated.
    pub truncated_bytes: u64,
}

/// Record of a session whose `events.jsonl` failed structural integrity validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CorruptSessionRecord {
    /// Corrupt session identity (`ses_*`).
    pub session_id: SessionId,
    /// Human-readable validation failure description.
    pub error: String,
}

/// Diagnostics returned by `POST /v1/sessions/repair`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct RepairReport {
    /// Total number of persisted session directories scanned.
    pub scanned: usize,
    /// Sessions whose `meta.json` sidecar was rebuilt or refreshed.
    #[serde(default)]
    pub rebuilt_meta: Vec<SessionId>,
    /// Sessions whose incomplete trailing JSONL bytes were backed up and truncated.
    #[serde(default)]
    pub truncated_tails: Vec<TruncatedTailRecord>,
    /// Sessions skipped because an active owner holds their exclusive write lock.
    #[serde(default)]
    pub skipped_locked: Vec<SessionId>,
    /// Sessions whose `events.jsonl` failed structural integrity validation.
    #[serde(default)]
    pub corrupt: Vec<CorruptSessionRecord>,
}
