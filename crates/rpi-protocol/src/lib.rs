//! Minimal public contracts shared by embedded sessions and their clients.
//!
//! These types contain no model credentials, core state, or storage records.
mod approval;
pub use approval::{
    ApprovalDecision, ApprovalId, ApprovalOutcome, ApprovalRequest, ApprovalResponse,
    ApprovalScope, ToolOrigin,
};
mod error;
pub use error::ParseSessionIdError;
use serde::{Deserialize, Serialize};

/// Stable identity of a conversation, independent of individual executions.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionId(pub String);

impl std::fmt::Display for SessionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::str::FromStr for SessionId {
    type Err = ParseSessionIdError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value.is_empty()
            || !value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        {
            return Err(ParseSessionIdError);
        }
        Ok(Self(value.into()))
    }
}

/// Identity of one immutable node in the conversation tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EntryId(pub u64);

impl std::fmt::Display for EntryId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::str::FromStr for EntryId {
    type Err = std::num::ParseIntError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value.parse().map(Self)
    }
}

/// A run sequence scoped to one session, starting at one and retained on recovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RunId(pub u64);

/// Text submitted as a new task in the current conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptInput {
    /// Nonblank user instruction.
    pub text: String,
}

/// Final status after all started work has settled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum RunOutcome {
    /// The model completed the task without further tool calls.
    Completed,
    /// Cooperative cancellation completed, including tool cleanup.
    Cancelled,
    /// Execution failed; the result includes a diagnostic.
    Failed,
    /// A previous process stopped before reliably settling the execution.
    Interrupted,
}

/// A settled task result, distinct from accepting or starting a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunResult {
    /// Session-local run identity.
    pub run_id: RunId,
    /// Final execution status.
    pub outcome: RunOutcome,
    /// Last complete assistant answer from this run, excluding tool requests.
    pub text: String,
    /// Failure diagnostic, if execution failed.
    pub error: Option<String>,
    /// Model request preparations, including bounded retries and summary requests.
    pub model_requests: usize,
}

/// Best-effort display notifications; lagging consumers must read the final result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum DisplayEvent {
    /// A committed approval now waits for a response; snapshots are authoritative.
    ApprovalRequested(Box<ApprovalRequest>),
    /// A committed final decision, including automatic policy decisions.
    PermissionDecided {
        /// Owning execution.
        run_id: RunId,
        /// Committed assistant entry.
        entry_id: EntryId,
        /// Model-provided call identity.
        call_id: String,
        /// Pending request, when this decision involved approval.
        request_id: Option<ApprovalId>,
        /// Final outcome.
        outcome: ApprovalOutcome,
        /// Explanation, safe to show to the local user.
        reason: String,
    },
    /// A temporary failed draft was discarded before another model attempt.
    ModelRetry {
        /// Owning run; retries remain part of the same user task.
        run_id: RunId,
        /// One-based retry count within this model turn.
        retry: usize,
        /// Safe classification diagnostic; no provider credentials or body content.
        reason: String,
    },
    /// A validated task has begun in memory.
    RunStarted {
        /// Session-local identity.
        run_id: RunId,
    },
    /// Temporary streamed text, not a committed conversation entry.
    TextDelta {
        /// Owning run.
        run_id: RunId,
        /// Newly received text.
        text: String,
    },
    /// Core began preparing a call; execution may still be rejected.
    ToolPreparing {
        /// Owning run.
        run_id: RunId,
        /// Model-provided invocation identity.
        call_id: String,
        /// Tool name.
        name: String,
    },
    /// Transient output or progress from an executing tool.
    ToolProgress {
        /// Owning run.
        run_id: RunId,
        /// Invocation identity.
        call_id: String,
        /// Tool-defined structured update.
        update: serde_json::Value,
    },
    /// A final tool result, including errors for calls that never executed.
    ToolSettled {
        /// Owning run.
        run_id: RunId,
        /// Invocation identity.
        call_id: String,
        /// Tool name.
        name: String,
        /// Model-visible output.
        content: String,
        /// Application-only metadata, such as artifact paths and exit codes.
        details: Option<serde_json::Value>,
        /// Whether the tool failed.
        is_error: bool,
    },
    /// The task has settled; also available directly from the session.
    RunSettled(RunResult),
}
