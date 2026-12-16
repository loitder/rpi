//! Transport-independent tool provenance, approval requests, decisions, and outcomes.

use crate::{ApprovalId, ItemId, RunId, SessionId, Timestamp};
use serde::{Deserialize, Serialize};

/// Trusted tool registration provenance, independent of model-facing tool names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ToolOrigin {
    /// Built-in harness tool.
    Builtin,
    /// Compiled extension tool.
    #[serde(rename_all = "camelCase")]
    Extension {
        /// Registered extension name.
        name: String,
    },
    /// Remote Model Context Protocol (MCP) tool bound to one live connection.
    #[serde(rename_all = "camelCase")]
    Mcp {
        /// Configured MCP server name.
        server: String,
        /// Original remote tool name.
        tool: String,
        /// Connection identity; never reused across reconnects.
        connection: String,
    },
    /// Dynamically registered tool introduced at runtime.
    Dynamic,
}

/// Ascending risk severity level surfaced on an [`ApprovalRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum RiskLevelDto {
    /// Benign read-only or low-impact workspace operation.
    Low,
    /// Mutating workspace operation or bounded external inspection.
    Medium,
    /// Sensitive file access, external write, shell execution, or untrusted MCP call.
    High,
    /// Policy-denied red-line violation, credential risk, or unresolved symlink escape.
    Critical,
}

/// High-level approval category classifying the tool action awaiting authorization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ApprovalKind {
    /// Shell or subprocess command execution.
    CommandExecution,
    /// Creating, editing, or modifying files.
    FileChange,
    /// Reading or searching files outside default auto-allowed boundaries.
    FileRead,
    /// Invoking a remote MCP server tool.
    McpTool,
    /// Generic extension or dynamic tool execution.
    ToolExecution,
    /// Request to temporarily relax OS sandbox capability for a single re-execution.
    SandboxEscalation,
    /// First-time confirmation to trust repository-shared policy configuration and hooks.
    WorkspaceTrust,
}

/// Decision submitted by an authorized client in response to an [`ApprovalRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    /// Authorize this single immutable tool call only.
    AllowOnce,
    /// Authorize the host-proposed [`ApprovalScope`] for the remainder of the live session.
    AllowSession,
    /// Authorize and persist a safe allow rule to local policy configuration.
    AllowAlways,
    /// Reject this tool call and allow the model to continue.
    Deny,
    /// Reject this tool call and persist a deny rule to local policy configuration.
    DenyAlways,
    /// Reject this tool call and request cooperative cancellation of the owning run.
    CancelRun,
}

/// Terminal outcome of an approval request once settled by a client, policy, timeout, or cancellation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ApprovalOutcome {
    /// Tool execution was authorized.
    Allowed,
    /// Tool execution was rejected.
    Denied,
    /// Owning run was cancelled before execution.
    Cancelled,
    /// Approval timed out or the prior host process stopped before resolution.
    Expired,
}

/// Lifecycle status of an [`ApprovalRequest`], covering pending and terminal outcomes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStatus {
    /// Waiting for an authorized client decision.
    Pending,
    /// Resolved as allowed.
    Allowed,
    /// Resolved as denied.
    Denied,
    /// Resolved via run cancellation.
    Cancelled,
    /// Resolved via deadline expiration or crash recovery.
    Expired,
}

impl ApprovalStatus {
    /// Returns `true` if this approval has not yet been resolved.
    #[must_use]
    pub const fn is_pending(self) -> bool {
        matches!(self, Self::Pending)
    }

    /// Converts a resolved status into its terminal [`ApprovalOutcome`], or `None` if pending.
    #[must_use]
    pub const fn outcome(self) -> Option<ApprovalOutcome> {
        match self {
            Self::Pending => None,
            Self::Allowed => Some(ApprovalOutcome::Allowed),
            Self::Denied => Some(ApprovalOutcome::Denied),
            Self::Cancelled => Some(ApprovalOutcome::Cancelled),
            Self::Expired => Some(ApprovalOutcome::Expired),
        }
    }
}

impl From<ApprovalOutcome> for ApprovalStatus {
    fn from(outcome: ApprovalOutcome) -> Self {
        match outcome {
            ApprovalOutcome::Allowed => Self::Allowed,
            ApprovalOutcome::Denied => Self::Denied,
            ApprovalOutcome::Cancelled => Self::Cancelled,
            ApprovalOutcome::Expired => Self::Expired,
        }
    }
}

/// Exact scope proposed by the host for a reusable [`ApprovalDecision::AllowSession`] grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ApprovalScope {
    /// One resolved filesystem path or search root for this tool.
    #[serde(rename_all = "camelCase")]
    Path {
        /// Resolved absolute path string.
        path: String,
    },
    /// One exact shell command string without prefix matching.
    #[serde(rename_all = "camelCase")]
    Command {
        /// Exact command source.
        command: String,
    },
    /// Exact argument object for a tool without a specialized resource scope.
    #[serde(rename_all = "camelCase")]
    Arguments {
        /// Exact JSON argument object.
        arguments: serde_json::Map<String, serde_json::Value>,
    },
    /// Safe static command token prefix (for example `["cargo", "test"]`).
    #[serde(rename_all = "camelCase")]
    CommandPrefix {
        /// Ordered static command prefix tokens.
        prefix: Vec<String>,
    },
    /// Directory subtree path scope (for example `src/**`).
    #[serde(rename_all = "camelCase")]
    Directory {
        /// Canonical directory or glob path.
        path: String,
    },
}

/// Durable approval request created by the session owner for a single immutable tool call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ApprovalRequest {
    /// Globally unique approval request identity (`apr_*`).
    pub id: ApprovalId,
    /// Owning session identity (`ses_*`).
    pub session_id: SessionId,
    /// Owning run identity (`run_*`).
    pub run_id: RunId,
    /// One-based step index within the owning run.
    pub step_index: usize,
    /// Associated tool-call item identity (`itm_*`).
    pub item_id: ItemId,
    /// Model-provided tool call correlation identifier.
    pub call_id: String,
    /// High-level approval category.
    pub kind: ApprovalKind,
    /// Model-facing tool name.
    pub tool_name: String,
    /// Trusted registration provenance.
    pub origin: ToolOrigin,
    /// Immutable final arguments that will execute if authorized.
    #[serde(default)]
    pub arguments: serde_json::Map<String, serde_json::Value>,
    /// Canonical working directory of the owning session.
    pub cwd: String,
    /// Resolved target path when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_path: Option<String>,
    /// Human-readable explanation of why approval is required.
    pub reason: String,
    /// Identifier of the explicit permission rule that triggered confirmation, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
    /// Host-proposed reusable scope; absent when mandatory per-call confirmation applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_scope: Option<ApprovalScope>,
    /// Exhaustive list of decisions accepted by the server for this request.
    pub allowed_decisions: Vec<ApprovalDecision>,
    /// Current approval lifecycle status.
    pub status: ApprovalStatus,
    /// UTC timestamp when the request was durably recorded.
    pub created_at: Timestamp,
    /// Optional UTC expiration deadline after which the request fails closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<Timestamp>,
    /// Assessed risk severity for UI badges and audit diagnostics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk_level: Option<RiskLevelDto>,
    /// Structured risk warning badges (for example `"sensitive_path"`, `"outside_workspace"`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub risk_badges: Vec<String>,
    /// Optional source agent label when triggered by a foreground subagent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_label: Option<String>,
}

/// Request body for `POST /v1/approvals/{approvalId}/reply`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ApprovalReply {
    /// Selected decision from [`ApprovalRequest::allowed_decisions`].
    pub decision: ApprovalDecision,
    /// Optional human-readable explanation (for example why a tool call was denied).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}
