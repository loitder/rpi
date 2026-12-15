//! Long-lived session snapshots, conversation tree views, and loaded workspace resources.

use crate::{ApiErrorBody, Item, ItemId, RunId, Sequence, SessionId, Timestamp, ToolOrigin, Usage};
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
    /// Canonical working directory path bound to this session.
    pub cwd: String,
    /// Whether an active in-memory session owner currently holds this session open.
    pub loaded: bool,
    /// Current session lifecycle status.
    pub status: SessionStatus,
    /// Model reference configured for this session.
    pub model: SessionModelRef,
    /// Source session identity if this session was created via `/fork`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<SessionId>,
    /// Active run identity when the session is not idle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_run_id: Option<RunId>,
    /// Durable commit log sequence number (monotonic across restarts).
    pub record_seq: Sequence,
    /// Ephemeral display event sequence number for the current loaded lifecycle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_seq: Option<Sequence>,
    /// Cumulative token usage across all runs in this session.
    pub usage: Usage,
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

/// Single node in a session's immutable conversation tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionTreeNode {
    /// Node item identity (`itm_*`).
    pub item_id: ItemId,
    /// Parent node item identity, or `None` for root nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_item_id: Option<ItemId>,
    /// Wire-format item `type` discriminator (for example `"user_message"`).
    pub item_type: String,
    /// Associated run identity, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    /// Associated one-based step index, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_index: Option<usize>,
    /// Whether this node lies on the currently checked-out active branch.
    pub on_active_path: bool,
    /// UTC timestamp when this node was created.
    pub created_at: Timestamp,
    /// Full item payload, populated when `includeItems=true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<Item>,
}

/// Immutable conversation tree and active branch head pointer for a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionTreeView {
    /// Owning session identity (`ses_*`).
    pub session_id: SessionId,
    /// Current active branch head item, or `None` for an empty context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_item_id: Option<ItemId>,
    /// Durable commit sequence at which this tree snapshot was read.
    pub record_seq: Sequence,
    /// All immutable nodes in topological/creation order.
    pub nodes: Vec<SessionTreeNode>,
}

/// Metadata for a loaded workspace skill or Markdown prompt template.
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

/// Loaded workspace instructions, skills, prompt templates, and tool declarations for a session.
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
    /// Discovered Markdown prompt templates.
    #[serde(default)]
    pub prompt_templates: Vec<ResourceEntry>,
    /// Registered tools available to the session.
    #[serde(default)]
    pub tools: Vec<ToolDeclaration>,
}
