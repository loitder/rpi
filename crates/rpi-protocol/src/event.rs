//! Real-time Server-Sent Events (SSE) envelope and discriminated event payloads.

use crate::{
    ApiErrorBody, ApprovalRequest, Item, ItemDelta, ItemId, Run, RunId, Sequence, Session,
    SessionId, StepSummary, Timestamp,
};
use serde::{Deserialize, Serialize};

/// Reason a client must re-synchronize from authoritative REST snapshots and paginated history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ResyncReason {
    /// Slow consumer fell behind the server's bounded broadcast queue.
    Lagged,
    /// Supplied `Last-Event-ID` fell outside the server's replay ring buffer window.
    CursorExpired,
}

/// Reason a live session owner was closed and unloaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SessionCloseReason {
    /// Closed explicitly via `POST /v1/sessions/{sessionId}/close`.
    ClientClosed,
    /// Automatically unloaded after remaining idle with zero active subscribers.
    IdleTimeout,
    /// Evicted by the daemon LRU cache to stay within `max_loaded_sessions`.
    Evicted,
    /// Closed as part of graceful server shutdown.
    ServerShutdown,
    /// Closed because the session entered an unrecoverable faulted state.
    Faulted,
}

/// Alias for [`ServerEvent`], representing the self-contained SSE event envelope.
pub type EventEnvelope = ServerEvent;

/// Self-contained SSE event frame flattening common envelope metadata with [`ServerEventPayload`].
///
/// Serializes with flat top-level fields: `type`, `eventId`, `timestamp`, `sessionId`, `eventSeq`,
/// `recordSeq`, and the variant-specific `camelCase` payload fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ServerEvent {
    /// Globally unique event identifier echoed in SSE `id:` frames for `Last-Event-ID` replay.
    pub event_id: String,
    /// UTC timestamp when the event was emitted.
    pub timestamp: Timestamp,
    /// Session scope of this event (`ses_*`).
    pub session_id: SessionId,
    /// Monotonic in-memory event cursor within the current loaded session lifecycle.
    pub event_seq: Sequence,
    /// Authoritative durable commit sequence at the time of this event.
    pub record_seq: Sequence,
    /// Discriminated event variant flattened at the top level under `type`.
    #[serde(flatten)]
    pub payload: ServerEventPayload,
}

impl ServerEvent {
    /// Constructs a new [`ServerEvent`] envelope wrapping `payload`.
    #[must_use]
    pub fn new(
        event_id: impl Into<String>,
        timestamp: Timestamp,
        session_id: SessionId,
        event_seq: Sequence,
        record_seq: Sequence,
        payload: ServerEventPayload,
    ) -> Self {
        Self {
            event_id: event_id.into(),
            timestamp,
            session_id,
            event_seq,
            record_seq,
            payload,
        }
    }

    /// Returns the exact SSE `event:` / JSON `type` discriminator string.
    #[must_use]
    pub const fn event_type(&self) -> &'static str {
        self.payload.event_type()
    }
}

/// Discriminated union of all 17 `ServerEvent` payloads defined by the `rpi-server` specification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(tag = "type")]
#[non_exhaustive]
pub enum ServerEventPayload {
    /// Initial anchor frame emitted immediately upon establishing an SSE subscription.
    #[serde(rename = "stream.connected", rename_all = "camelCase")]
    StreamConnected {
        /// Authoritative session snapshot at the subscription anchor point.
        session: Box<Session>,
        /// All pending approval requests active at the subscription anchor point.
        #[serde(default)]
        pending_approvals: Vec<ApprovalRequest>,
    },
    /// Signals that frames were dropped or the requested replay cursor expired.
    #[serde(rename = "stream.resync_required", rename_all = "camelCase")]
    StreamResyncRequired {
        /// Why re-synchronization is required.
        reason: ResyncReason,
        /// Current head event sequence on the server.
        current_event_seq: Sequence,
        /// Current durable record sequence on the server.
        current_record_seq: Sequence,
    },
    /// Session status, title, metadata, usage, or archive state changed.
    #[serde(rename = "session.updated", rename_all = "camelCase")]
    SessionUpdated {
        /// Updated session snapshot.
        session: Box<Session>,
    },
    /// Session owner was closed and unloaded.
    #[serde(rename = "session.closed", rename_all = "camelCase")]
    SessionClosed {
        /// Reason the session closed.
        reason: SessionCloseReason,
    },
    /// A new run was durably accepted.
    #[serde(rename = "run.created", rename_all = "camelCase")]
    RunCreated {
        /// Newly created run snapshot.
        run: Box<Run>,
    },
    /// A run began active execution.
    #[serde(rename = "run.started", rename_all = "camelCase")]
    RunStarted {
        /// Active run snapshot.
        run: Box<Run>,
    },
    /// A run paused awaiting an external client action (such as tool approvals).
    #[serde(rename = "run.requires_action", rename_all = "camelCase")]
    RunRequiresAction {
        /// Run snapshot containing `requiredAction`.
        run: Box<Run>,
    },
    /// A run reached its authoritative terminal state (`completed`, `cancelled`, `failed`, or `incomplete`).
    #[serde(rename = "run.completed", rename_all = "camelCase")]
    RunCompleted {
        /// Settled run snapshot.
        run: Box<Run>,
    },
    /// A new one-based step began model inference.
    #[serde(rename = "step.started", rename_all = "camelCase")]
    StepStarted {
        /// Owning run identity (`run_*`).
        run_id: RunId,
        /// One-based step index.
        step_index: usize,
        /// Model identifier invoked for this step.
        model_id: String,
    },
    /// A transient model error occurred within a step and is being retried.
    #[serde(rename = "step.retrying", rename_all = "camelCase")]
    StepRetrying {
        /// Owning run identity (`run_*`).
        run_id: RunId,
        /// One-based step index.
        step_index: usize,
        /// One-based retry attempt counter within this step.
        attempt: usize,
        /// Sanitized error details explaining why the attempt is retried.
        error: ApiErrorBody,
    },
    /// A step finished and committed its exact per-step token usage.
    #[serde(rename = "step.completed", rename_all = "camelCase")]
    StepCompleted {
        /// Authoritative step summary.
        step: Box<StepSummary>,
    },
    /// A new display item began streaming or executing.
    #[serde(rename = "item.started", rename_all = "camelCase")]
    ItemStarted {
        /// Owning run identity (`run_*`).
        run_id: RunId,
        /// One-based step index.
        step_index: usize,
        /// Initial item snapshot.
        item: Box<Item>,
    },
    /// Ephemeral incremental delta for an in-progress item.
    #[serde(rename = "item.delta", rename_all = "camelCase")]
    ItemDelta {
        /// Owning run identity (`run_*`).
        run_id: RunId,
        /// One-based step index.
        step_index: usize,
        /// Target item identity (`itm_*`).
        item_id: ItemId,
        /// Incremental update payload.
        delta: ItemDelta,
    },
    /// Authoritative completed item superseding all preceding `item.delta` frames for the same item.
    #[serde(rename = "item.completed", rename_all = "camelCase")]
    ItemCompleted {
        /// Owning run identity (`run_*`).
        run_id: RunId,
        /// One-based step index.
        step_index: usize,
        /// Completed item snapshot.
        item: Box<Item>,
    },
    /// A pending tool approval request was durably recorded.
    #[serde(rename = "approval.requested", rename_all = "camelCase")]
    ApprovalRequested {
        /// Pending approval request.
        approval: Box<ApprovalRequest>,
    },
    /// An approval request reached a terminal outcome (human decision, policy, timeout, or cancellation).
    #[serde(rename = "approval.resolved", rename_all = "camelCase")]
    ApprovalResolved {
        /// Resolved approval request.
        approval: Box<ApprovalRequest>,
    },
    /// Historical tool outputs were folded by context pruning to reclaim input token budget.
    #[serde(rename = "context.pruned", rename_all = "camelCase")]
    ContextPruned {
        /// Active branch head item when pruning ran (`itm_*`).
        anchor_item_id: ItemId,
        /// What triggered pruning (`auto`, `manual`, or `overflow_recovery`).
        trigger: crate::ContextTrigger,
        /// Number of historical tool result nodes pruned in this batch.
        pruned_count: usize,
        /// Estimated input tokens reclaimed by this batch.
        saved_tokens: u64,
    },
}

impl ServerEventPayload {
    /// Returns the exact SSE `event:` / JSON `type` discriminator string.
    #[must_use]
    pub const fn event_type(&self) -> &'static str {
        match self {
            Self::StreamConnected { .. } => "stream.connected",
            Self::StreamResyncRequired { .. } => "stream.resync_required",
            Self::SessionUpdated { .. } => "session.updated",
            Self::SessionClosed { .. } => "session.closed",
            Self::RunCreated { .. } => "run.created",
            Self::RunStarted { .. } => "run.started",
            Self::RunRequiresAction { .. } => "run.requires_action",
            Self::RunCompleted { .. } => "run.completed",
            Self::StepStarted { .. } => "step.started",
            Self::StepRetrying { .. } => "step.retrying",
            Self::StepCompleted { .. } => "step.completed",
            Self::ItemStarted { .. } => "item.started",
            Self::ItemDelta { .. } => "item.delta",
            Self::ItemCompleted { .. } => "item.completed",
            Self::ApprovalRequested { .. } => "approval.requested",
            Self::ApprovalResolved { .. } => "approval.resolved",
            Self::ContextPruned { .. } => "context.pruned",
        }
    }
}
