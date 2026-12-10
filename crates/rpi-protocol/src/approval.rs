//! Transport-independent tool approval requests and decisions.
use crate::{EntryId, RunId, SessionId};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Globally unique approval identity; never supplied by a model.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ApprovalId(pub String);
impl std::fmt::Display for ApprovalId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}
/// Trusted registration provenance, independent of model-facing names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ToolOrigin {
    /// A harness-installed builtin.
    Builtin,
    /// A compiled extension.
    Extension {
        /// Extension name.
        name: String,
    },
    /// A concrete MCP connection and remote tool.
    Mcp {
        /// Configured server name.
        server: String,
        /// Original remote name.
        tool: String,
        /// Identity of this connection, not reusable across reconnects.
        connection: String,
    },
    /// A registration introduced by a hook.
    Dynamic,
}
/// Exact scope proposed by the host for a reusable session grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ApprovalScope {
    /// One exact file or search root for this tool.
    Path {
        /// Resolved absolute target.
        path: PathBuf,
    },
    /// One complete shell command, without prefix interpretation.
    Command {
        /// Exact shell source.
        command: String,
    },
    /// Exact arguments for an otherwise unknown tool.
    Arguments {
        /// Object equality ignores key ordering.
        arguments: serde_json::Map<String, serde_json::Value>,
    },
}
/// An immutable call awaiting a trusted host decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    /// Unique request identity.
    pub request_id: ApprovalId,
    /// Owning session.
    pub session_id: SessionId,
    /// Owning run.
    pub run_id: RunId,
    /// Committed assistant entry.
    pub entry_id: EntryId,
    /// Model-provided call identity within that entry.
    pub call_id: String,
    /// Model-facing tool name.
    pub name: String,
    /// Trusted provenance.
    pub origin: ToolOrigin,
    /// Final arguments that will execute.
    #[serde(default)]
    pub arguments: serde_json::Map<String, serde_json::Value>,
    /// Canonical session working directory.
    pub cwd: PathBuf,
    /// Resolved file/search target when known.
    pub target: Option<PathBuf>,
    /// Human-readable explanation of the policy decision.
    pub reason: String,
    /// Matching explicit rule, if any.
    pub rule_id: Option<String>,
    /// Reusable scope; absent for mandatory per-call confirmation.
    pub session_scope: Option<ApprovalScope>,
    /// Absolute deadline in Unix milliseconds, if configured.
    pub expires_at_ms: Option<u128>,
}
/// Human/host choices. Cancellation stops the whole run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    /// Approve this immutable call only.
    Once,
    /// Approve the host-proposed scope for this live session.
    Session,
    /// Reject this call and let the model adjust.
    Deny,
    /// Cancel the owning run.
    Cancel,
}
/// Response from a trusted client; cannot modify arguments or scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalResponse {
    /// Target request.
    pub request_id: ApprovalId,
    /// Selected decision.
    pub decision: ApprovalDecision,
    /// Optional feedback for a rejected call.
    pub reason: Option<String>,
}
/// Final approval lifecycle outcome, including host cleanup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalOutcome {
    /// Execution is authorized.
    Allowed,
    /// This call was rejected.
    Denied,
    /// The owning run was cancelled.
    Cancelled,
    /// Deadline elapsed or the previous process stopped.
    Expired,
}
