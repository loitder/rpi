//! Conversation history items and live streaming item deltas.

use crate::{
    ApprovalId, ApprovalOutcome, ArtifactId, ContentPart, InputDelivery, ItemId, RunId, SessionId,
    Timestamp, ToolOrigin,
};
use serde::{Deserialize, Serialize};

/// Lifecycle state of an [`Item`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ItemStatus {
    /// Item is currently streaming or executing.
    InProgress,
    /// Tool call is paused waiting for an external approval decision.
    AwaitingApproval,
    /// Item completed normally.
    Completed,
    /// Tool call was denied by policy or an operator.
    Denied,
    /// Item failed with an error.
    Failed,
    /// Item was cancelled before completion.
    Cancelled,
}

/// Role of an assistant message within a multi-step run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum MessagePhase {
    /// Intermediate assistant text emitted alongside tool calls before the run finishes.
    Commentary,
    /// Final assistant response concluding the run.
    Final,
}

/// Atomic display and persistence unit shared by session history and live SSE events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
#[expect(
    clippy::large_enum_variant,
    reason = "keep all Item wire struct variants uniform without exposing Box in public fields"
)]
pub enum Item {
    /// User-submitted prompt, steering message, or follow-up message.
    #[serde(rename_all = "camelCase")]
    UserMessage {
        /// Unique item identity (`itm_*`).
        id: ItemId,
        /// Owning session (`ses_*`).
        session_id: SessionId,
        /// Associated run (`run_*`), if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<RunId>,
        /// One-based step index within the run, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step_index: Option<usize>,
        /// Item lifecycle status (typically [`ItemStatus::Completed`]).
        status: ItemStatus,
        /// How this user message entered the run.
        delivery: InputDelivery,
        /// Multimodal content parts.
        content: Vec<ContentPart>,
        /// UTC creation timestamp.
        created_at: Timestamp,
    },
    /// Assistant response message (either intermediate commentary or final output).
    #[serde(rename_all = "camelCase")]
    AssistantMessage {
        /// Unique item identity (`itm_*`).
        id: ItemId,
        /// Owning session (`ses_*`).
        session_id: SessionId,
        /// Associated run (`run_*`), if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<RunId>,
        /// One-based step index within the run, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step_index: Option<usize>,
        /// Item lifecycle status.
        status: ItemStatus,
        /// Whether this message is intermediate commentary or final output.
        phase: MessagePhase,
        /// Multimodal assistant output parts.
        content: Vec<ContentPart>,
        /// UTC creation timestamp.
        created_at: Timestamp,
    },
    /// Model reasoning / thinking block associated with a step.
    #[serde(rename_all = "camelCase")]
    Reasoning {
        /// Unique item identity (`itm_*`).
        id: ItemId,
        /// Owning session (`ses_*`).
        session_id: SessionId,
        /// Associated run (`run_*`), if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<RunId>,
        /// One-based step index within the run, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step_index: Option<usize>,
        /// Item lifecycle status.
        status: ItemStatus,
        /// Optional provider-supplied reasoning summary.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
        /// Plain reasoning text, when available and not redacted.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        /// Whether provider reasoning content was redacted.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        redacted: Option<bool>,
        /// UTC creation timestamp.
        created_at: Timestamp,
    },
    /// Tool invocation and its settled output, approval reference, and diagnostic metadata.
    #[serde(rename_all = "camelCase")]
    ToolCall {
        /// Unique item identity (`itm_*`).
        id: ItemId,
        /// Owning session (`ses_*`).
        session_id: SessionId,
        /// Associated run (`run_*`), if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<RunId>,
        /// One-based step index within the run, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step_index: Option<usize>,
        /// Item lifecycle status.
        status: ItemStatus,
        /// Model-provided tool call correlation identifier.
        call_id: String,
        /// Model-facing tool name.
        tool_name: String,
        /// Trusted registration provenance.
        origin: ToolOrigin,
        /// Structured JSON tool arguments.
        #[serde(default)]
        arguments: serde_json::Map<String, serde_json::Value>,
        /// Model-visible tool output content parts once completed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<Vec<ContentPart>>,
        /// Externalized full tool output artifact identifier when truncated or pruned.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        artifact_id: Option<ArtifactId>,
        /// Application-only tool metadata (such as exit codes or artifact paths).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        metadata: Option<serde_json::Map<String, serde_json::Value>>,
        /// Whether the tool returned an error result.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        is_error: Option<bool>,
        /// Approval request identity, when this tool call required confirmation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approval_id: Option<ApprovalId>,
        /// Final approval outcome, when applicable.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approval_outcome: Option<ApprovalOutcome>,
        /// UTC creation timestamp.
        created_at: Timestamp,
    },
    /// Context compaction boundary summarizing prior history while preserving raw log records.
    #[serde(rename_all = "camelCase")]
    Compaction {
        /// Unique item identity (`itm_*`).
        id: ItemId,
        /// Owning session (`ses_*`).
        session_id: SessionId,
        /// Item lifecycle status (typically [`ItemStatus::Completed`]).
        status: ItemStatus,
        /// Summary replacing earlier items in the model context window.
        summary: String,
        /// First verbatim item retained after this compaction boundary.
        retained_from_item_id: ItemId,
        /// UTC creation timestamp.
        created_at: Timestamp,
    },
    /// Extensible application-defined item persisted in the conversation history.
    #[serde(rename_all = "camelCase")]
    Custom {
        /// Unique item identity (`itm_*`).
        id: ItemId,
        /// Owning session (`ses_*`).
        session_id: SessionId,
        /// Associated run (`run_*`), if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<RunId>,
        /// One-based step index within the run, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step_index: Option<usize>,
        /// Item lifecycle status.
        status: ItemStatus,
        /// Stable extension item kind identifier.
        kind: String,
        /// Arbitrary JSON payload.
        data: serde_json::Value,
        /// UTC creation timestamp.
        created_at: Timestamp,
    },
}

impl Item {
    /// Returns the item's unique identifier.
    #[must_use]
    pub const fn id(&self) -> &ItemId {
        match self {
            Self::UserMessage { id, .. }
            | Self::AssistantMessage { id, .. }
            | Self::Reasoning { id, .. }
            | Self::ToolCall { id, .. }
            | Self::Compaction { id, .. }
            | Self::Custom { id, .. } => id,
        }
    }

    /// Returns the owning session identifier.
    #[must_use]
    pub const fn session_id(&self) -> &SessionId {
        match self {
            Self::UserMessage { session_id, .. }
            | Self::AssistantMessage { session_id, .. }
            | Self::Reasoning { session_id, .. }
            | Self::ToolCall { session_id, .. }
            | Self::Compaction { session_id, .. }
            | Self::Custom { session_id, .. } => session_id,
        }
    }

    /// Returns the associated run identifier, if this item belongs to a run.
    #[must_use]
    pub const fn run_id(&self) -> Option<&RunId> {
        match self {
            Self::UserMessage { run_id, .. }
            | Self::AssistantMessage { run_id, .. }
            | Self::Reasoning { run_id, .. }
            | Self::ToolCall { run_id, .. }
            | Self::Custom { run_id, .. } => run_id.as_ref(),
            Self::Compaction { .. } => None,
        }
    }

    /// Returns the one-based step index within the owning run, if present.
    #[must_use]
    pub const fn step_index(&self) -> Option<usize> {
        match self {
            Self::UserMessage { step_index, .. }
            | Self::AssistantMessage { step_index, .. }
            | Self::Reasoning { step_index, .. }
            | Self::ToolCall { step_index, .. }
            | Self::Custom { step_index, .. } => *step_index,
            Self::Compaction { .. } => None,
        }
    }

    /// Returns the item's lifecycle status.
    #[must_use]
    pub const fn status(&self) -> ItemStatus {
        match self {
            Self::UserMessage { status, .. }
            | Self::AssistantMessage { status, .. }
            | Self::Reasoning { status, .. }
            | Self::ToolCall { status, .. }
            | Self::Compaction { status, .. }
            | Self::Custom { status, .. } => *status,
        }
    }

    /// Returns the item's creation timestamp.
    #[must_use]
    pub const fn created_at(&self) -> &Timestamp {
        match self {
            Self::UserMessage { created_at, .. }
            | Self::AssistantMessage { created_at, .. }
            | Self::Reasoning { created_at, .. }
            | Self::ToolCall { created_at, .. }
            | Self::Compaction { created_at, .. }
            | Self::Custom { created_at, .. } => created_at,
        }
    }

    /// Returns the wire-format `type` tag string for this item variant.
    #[must_use]
    pub const fn item_type(&self) -> &'static str {
        match self {
            Self::UserMessage { .. } => "user_message",
            Self::AssistantMessage { .. } => "assistant_message",
            Self::Reasoning { .. } => "reasoning",
            Self::ToolCall { .. } => "tool_call",
            Self::Compaction { .. } => "compaction",
            Self::Custom { .. } => "custom",
        }
    }
}

/// Ephemeral streaming incremental update for an in-progress [`Item`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ItemDelta {
    /// Incremental assistant text token chunk.
    #[serde(rename_all = "camelCase")]
    TextDelta {
        /// Newly streamed text fragment.
        text: String,
    },
    /// Incremental model reasoning / thinking text chunk.
    #[serde(rename_all = "camelCase")]
    ReasoningDelta {
        /// Newly streamed reasoning fragment.
        text: String,
    },
    /// Incremental JSON argument text chunk for a tool call.
    #[serde(rename_all = "camelCase")]
    ToolArgumentsDelta {
        /// Newly streamed raw JSON argument fragment.
        text: String,
    },
    /// Structured incremental progress or output emitted while a tool executes.
    #[serde(rename_all = "camelCase")]
    ToolOutputDelta {
        /// Tool-defined progress or partial output payload.
        update: serde_json::Value,
    },
}
