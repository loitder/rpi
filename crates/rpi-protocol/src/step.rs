//! Per-step execution status, finish reasons, and durable step summaries.

use crate::{ItemId, RunId, SessionId, Timestamp, Usage};
use serde::{Deserialize, Serialize};

/// Lifecycle state of a single model-inference + tool-batch step inside a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum StepStatus {
    /// Step is currently running model inference or executing its tool batch.
    InProgress,
    /// Step completed and committed its items.
    Completed,
    /// Step failed with a non-retryable or exhausted error.
    Failed,
    /// Step was cooperatively cancelled.
    Cancelled,
}

/// Reason a step concluded its model inference + tool phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum StepFinishReason {
    /// Model requested tool calls, which ran in this step.
    ToolCalls,
    /// Model stopped naturally without further tool calls.
    Stop,
    /// Model hit its configured output token limit.
    MaxTokens,
    /// Step stopped due to cancellation.
    Cancelled,
    /// Step ended because of a model or execution error.
    Error,
}

/// Durable summary for one 1-based step inside a [`Run`](crate::Run).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct StepSummary {
    /// One-based step index within the owning run.
    pub step_index: usize,
    /// Owning run identity (`run_*`).
    pub run_id: RunId,
    /// Owning session identity (`ses_*`).
    pub session_id: SessionId,
    /// Step lifecycle status.
    pub status: StepStatus,
    /// Model identifier used for this step's inference request.
    pub model_id: String,
    /// Token usage accounted to this step.
    pub usage: Usage,
    /// Reason this step finished, once settled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<StepFinishReason>,
    /// Ordered identifiers of items produced during this step.
    #[serde(default)]
    pub item_ids: Vec<ItemId>,
    /// Number of transient model retries performed during this step.
    pub retry_count: usize,
    /// UTC timestamp when this step began.
    pub started_at: Timestamp,
    /// UTC timestamp when this step finished, if settled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<Timestamp>,
}
