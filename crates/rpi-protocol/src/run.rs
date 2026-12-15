//! Run lifecycle states, required actions, incomplete details, and run snapshots.

use crate::{ApiErrorBody, ApprovalRequest, RunId, SessionId, Timestamp, Usage};
use serde::{Deserialize, Serialize};

/// Lifecycle state of a user-submitted [`Run`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum RunStatus {
    /// Run was accepted and is queued to begin execution.
    Queued,
    /// Run is actively executing model steps or tools.
    InProgress,
    /// Run is paused awaiting an external client action (such as tool approvals).
    RequiresAction,
    /// Cooperative cancellation has been requested and cleanup is underway.
    Cancelling,
    /// Run finished naturally with a final assistant answer.
    Completed,
    /// Run settled after cooperative cancellation.
    Cancelled,
    /// Run terminated due to an error.
    Failed,
    /// Run stopped before natural completion due to a limit or prior crash interruption.
    Incomplete,
}

impl RunStatus {
    /// Returns `true` when the run has settled into a terminal state.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Cancelled | Self::Failed | Self::Incomplete
        )
    }
}

/// Specific reason a [`Run`] settled in [`RunStatus::Incomplete`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum IncompleteReason {
    /// Run reached its configured `maxSteps` iteration budget.
    MaxSteps,
    /// Model reached its output token budget without concluding the task.
    MaxTokens,
    /// A previous host process stopped before the run could be settled durably.
    Interrupted,
}

/// Structured explanation attached when [`Run::status`] is [`RunStatus::Incomplete`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct IncompleteDetails {
    /// Why the run stopped early.
    pub reason: IncompleteReason,
}

/// External client action required to resume a run in [`RunStatus::RequiresAction`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum RequiredAction {
    /// Pending tool approval requests that must be resolved before execution continues.
    #[serde(rename_all = "camelCase")]
    Approvals {
        /// Currently pending approval requests for this run.
        approvals: Vec<ApprovalRequest>,
    },
}

/// Authoritative snapshot of one user-submitted execution run within a [`Session`](crate::Session).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Run {
    /// Unique run identity (`run_*`).
    pub id: RunId,
    /// Owning session identity (`ses_*`).
    pub session_id: SessionId,
    /// Current run lifecycle status.
    pub status: RunStatus,
    /// Maximum number of steps permitted for this run.
    pub max_steps: usize,
    /// Number of steps started or completed so far in this run.
    pub step_count: usize,
    /// Currently executing one-based step index, when active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_step_index: Option<usize>,
    /// External action needed to continue when `status` is [`RunStatus::RequiresAction`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_action: Option<RequiredAction>,
    /// Final assistant output text produced by this run, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_text: Option<String>,
    /// Details explaining an [`RunStatus::Incomplete`] outcome.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incomplete_details: Option<IncompleteDetails>,
    /// Structured error body when `status` is [`RunStatus::Failed`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ApiErrorBody>,
    /// Aggregated token usage across all steps of this run.
    pub usage: Usage,
    /// UTC timestamp when the run was accepted.
    pub created_at: Timestamp,
    /// UTC timestamp when execution began, if started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<Timestamp>,
    /// UTC timestamp when the run reached a terminal status, if settled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<Timestamp>,
}
