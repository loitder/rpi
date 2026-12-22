//! Long-lived session snapshots, provenance/workspace metadata, conversation tree views, and resources.

use crate::{ApiErrorBody, ItemId, RunId, Sequence, SessionId, Timestamp, ToolOrigin, Usage};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Lifecycle state of a [`Session`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SessionStatus {
    /// No active run; ready to accept `POST /runs`.
    Idle,
    /// A run is actively executing.
    Busy,
    /// Active run is paused waiting for an external approval decision.
    RequiresAction,
    /// Active run is undergoing cooperative cancellation.
    Cancelling,
    /// Session encountered an unrecoverable persistence or runtime fault.
    Faulted,
    /// Session has been closed and unloaded.
    Closed,
}

/// Project affiliation orthogonal to the session's top-level `cwd`.
///
/// Aggregates sessions created across subdirectories and Git worktrees of the same repository.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceIdentity {
    /// Stable project fingerprint (`git:<root_commit_12>` for Git repos, or `dir:<sha256_12>`).
    pub project_id: String,
    /// Canonical Git repository root path, or `None` outside a Git repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_root: Option<String>,
    /// Most recently observed Git branch name (display and filtering hint).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
}

/// Derived display/filter classification of a session (never stored separately from [`SessionOrigin`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum SessionKind {
    /// Top-level user or forked conversation shown in default session listings.
    #[default]
    Primary,
    /// Child session spawned by a parent session's subagent tool call (hidden by default).
    Subagent,
}

/// Single authoritative provenance of how a [`Session`] was created.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionOrigin {
    /// Primary session created directly by a user or client.
    #[default]
    User,
    /// Independent primary session forked from an existing session at an optional node boundary.
    Fork {
        /// Source session from which history was forked.
        #[serde(rename = "sourceSessionId")]
        source_session_id: SessionId,
        /// Inclusive source history node boundary, if non-empty.
        #[serde(
            rename = "sourceItemId",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        source_item_id: Option<ItemId>,
    },
    /// Child subagent session spawned by a parent run and tool call.
    Subagent {
        /// Owning parent session identity.
        #[serde(rename = "parentSessionId")]
        parent_session_id: SessionId,
        /// Parent run that spawned this subagent.
        #[serde(rename = "parentRunId")]
        parent_run_id: RunId,
        /// Tool call identifier in the parent run that spawned this subagent.
        #[serde(rename = "parentCallId")]
        parent_call_id: String,
        /// Optional subagent role label.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<String>,
    },
}

impl SessionOrigin {
    /// Derives the [`SessionKind`] strictly from this origin, preventing illegal combinations.
    #[must_use]
    pub const fn kind(&self) -> SessionKind {
        match self {
            Self::User | Self::Fork { .. } => SessionKind::Primary,
            Self::Subagent { .. } => SessionKind::Subagent,
        }
    }

    /// Returns the source/parent session identifier if this session originated from another session.
    #[must_use]
    pub const fn parent_session_id(&self) -> Option<&SessionId> {
        match self {
            Self::User => None,
            Self::Fork {
                source_session_id, ..
            } => Some(source_session_id),
            Self::Subagent {
                parent_session_id, ..
            } => Some(parent_session_id),
        }
    }
}

/// Provenance of a session's display title so automatic titles never overwrite user titles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum TitleSource {
    /// Deterministically truncated from the first user prompt (zero latency).
    Fallback,
    /// Generated asynchronously by an optional lightweight title summarizer.
    Auto,
    /// Explicitly supplied or renamed by the user; never overwritten automatically.
    User,
}

/// Three-state mutually exclusive storage representation of a session.
///
/// Orthogonal to `Session::loaded`:
/// - `loaded: true,  storage: Memory`    — ephemeral in-memory session (never touches disk).
/// - `loaded: true,  storage: Draft`     — lazy-materialized draft in memory (zero disk residue if closed unused).
/// - `loaded: true,  storage: Persisted` — live owner holding exclusive lock on `ses_*/events.jsonl`.
/// - `loaded: false, storage: Persisted` — dormant on-disk session (lock-free read-only until opened).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum SessionStorage {
    /// Purely in-memory ephemeral session (for example `rpi run --ephemeral`); never persisted.
    Memory,
    /// Lazily materialized draft held in memory until the first run, rename, or explicit materialization.
    #[default]
    Draft,
    /// Durably materialized in `$RPI_HOME/sessions/<id>/`.
    Persisted,
}

/// Trigger source for context governance actions (pruning and compaction).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ContextTrigger {
    /// Triggered automatically by budget thresholds.
    Auto,
    /// Triggered explicitly by a user or client command.
    Manual,
    /// Triggered as emergency recovery after a provider context overflow error.
    OverflowRecovery,
}

/// Kind of immutable node stored in a session's conversation tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum TreeNodeKind {
    /// User prompt, steer, or follow-up node.
    User,
    /// Assistant response node (may expand into reasoning, message, and tool-call items).
    Assistant,
    /// Tool execution result node.
    ToolResult,
    /// Non-destructive context compaction checkpoint node.
    Compaction,
}

/// Model profile identifier bound to a [`Session`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionModelRef {
    /// Configured model profile or remote model identifier.
    pub id: String,
    /// Optional provider name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
}

/// Authoritative snapshot of a long-lived conversation container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Session {
    /// Stable session identity (`ses_*`).
    pub id: SessionId,
    /// Optional human-readable session title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Provenance of [`Self::title`], when a title is present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_source: Option<TitleSource>,
    /// Provenance of how this session was created (`user`, `fork`, or `subagent`).
    #[serde(default)]
    pub origin: SessionOrigin,
    /// Canonical working directory path bound to this session.
    pub cwd: String,
    /// Stable project identity and Git workspace metadata orthogonal to `cwd`.
    #[serde(default)]
    pub workspace: WorkspaceIdentity,
    /// Whether an active in-memory session owner currently holds this session open.
    pub loaded: bool,
    /// Storage lifecycle representation (`memory`, `draft`, or `persisted`).
    #[serde(default)]
    pub storage: SessionStorage,
    /// Current session lifecycle status.
    pub status: SessionStatus,
    /// Model reference configured for this session.
    pub model: SessionModelRef,
    /// Active run identity when the session is not idle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_run_id: Option<RunId>,
    /// Durable commit log sequence number (monotonic across restarts).
    pub record_seq: Sequence,
    /// Ephemeral display event sequence number for the current loaded lifecycle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_seq: Option<Sequence>,
    /// Total number of runs accepted in this session.
    #[serde(default)]
    pub run_count: u64,
    /// Number of projected UI [`crate::Item`]s on the currently active branch.
    #[serde(default)]
    pub item_count: u64,
    /// Number of active live event subscribers (`0` when unloaded).
    #[serde(default)]
    pub active_subscribers: usize,
    /// Cumulative token usage across all runs in this session.
    pub usage: Usage,
    /// Single-line preview (up to 120 chars) of the most recent active-branch message for list UIs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message_preview: Option<String>,
    /// Arbitrary string key-value metadata attached by clients.
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    /// Most recent unrecovered error, when the session is faulted or a run failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<ApiErrorBody>,
    /// UTC timestamp when the session was created.
    pub created_at: Timestamp,
    /// UTC timestamp when the session was last updated.
    pub updated_at: Timestamp,
    /// UTC timestamp when the session was archived, if archived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<Timestamp>,
}

/// Single lightweight node in a session's immutable conversation tree skeleton.
///
/// Field names (`id`, `parentId`, `kind`) match [`crate::HistoryNode`] verbatim so list and
/// detail responses stay 100% consistent. Fetch full node contents on demand via
/// `GET /v1/sessions/{sessionId}/nodes/{nodeId}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionTreeNode {
    /// Tree node identity (`itm_*`), matching [`crate::HistoryNode::id`].
    pub id: ItemId,
    /// Parent node identity, or `None` for root nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<ItemId>,
    /// Strongly typed conversation tree node kind (`user`, `assistant`, `tool_result`, `compaction`).
    pub kind: TreeNodeKind,
    /// Associated run identity, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    /// Associated one-based step index, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_index: Option<usize>,
    /// Whether this node lies on the currently checked-out active branch.
    pub on_active_path: bool,
    /// Whether this node forms a complete tool boundary eligible for `POST /checkout` and `POST /fork`.
    pub checkoutable: bool,
    /// UTC timestamp when this node was created.
    pub created_at: Timestamp,
    /// Concise single-line preview (up to 120 chars) for tree UIs without fetching full node payloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

/// Immutable conversation tree skeleton and active branch head pointer for a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionTreeView {
    /// Owning session identity (`ses_*`).
    pub session_id: SessionId,
    /// Current active branch head node identity, or `None` for an empty context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_id: Option<ItemId>,
    /// Durable commit sequence at which this tree snapshot was read.
    pub record_seq: Sequence,
    /// All immutable nodes in topological/creation order.
    pub nodes: Vec<SessionTreeNode>,
}

/// Metadata for a loaded workspace skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ResourceEntry {
    /// Resource name exposed to users or the model.
    pub name: String,
    /// Source file path on disk.
    pub path: String,
    /// Optional short description extracted from resource metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Declaration of one tool registered in a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ToolDeclaration {
    /// Model-facing tool name.
    pub name: String,
    /// Trusted registration provenance.
    pub origin: ToolOrigin,
    /// Tool description shown to the model.
    pub description: String,
    /// Optional JSON Schema describing tool input parameters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameters: Option<serde_json::Value>,
}

/// Loaded workspace instructions, skills, and tool declarations for a session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionResources {
    /// Paths of loaded `AGENTS.md` / instruction files in precedence order.
    #[serde(default)]
    pub instructions: Vec<String>,
    /// Discovered workspace and configured skills.
    #[serde(default)]
    pub skills: Vec<ResourceEntry>,
    /// Registered tools available to the session.
    #[serde(default)]
    pub tools: Vec<ToolDeclaration>,
}
