//! Tool permission policy, separate from approval transport and OS isolation.
mod policy;
mod registry;
mod resource;
pub(crate) use policy::evaluate;
pub(crate) use registry::Registry;
pub(crate) use resource::Resource;
use rpi_protocol::ToolOrigin;
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, time::Duration};

/// Policy applied to calls left unresolved by explicit rules and session grants.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ApprovalMode {
    /// Ask a configured host channel, otherwise reject.
    #[default]
    Ask,
    /// Reject unresolved calls without asking.
    Never,
    /// Explicitly allow defaults; mandatory ask and deny rules still apply.
    AutoApprove,
}
/// How a session exposes unresolved calls.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ApprovalChannel {
    /// No client is available; reject instead of waiting.
    #[default]
    Disabled,
    /// A trusted client responds through SessionHandle.
    Handle,
}
/// Per-session approval transport and optional deadline.
#[derive(Debug, Clone, Default)]
pub struct ApprovalOptions {
    /// Explicit host capability, independent of whether stdin is a terminal.
    pub channel: ApprovalChannel,
    /// Maximum approval wait; None waits until response or cancellation.
    pub timeout: Option<Duration>,
}
/// Result of a matching permission rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionEffect {
    /// Authorize the call.
    Allow,
    /// Require confirmation on every call, without reusable grants.
    Ask,
    /// Reject the call.
    Deny,
}
/// Exact tool selector. No wildcards or model-declared capability inference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ToolSelector {
    /// All registrations, including unknown tools.
    Any,
    /// One builtin.
    Builtin {
        /// Exact tool name.
        name: String,
    },
    /// One compiled extension tool.
    Extension {
        /// Exact extension name.
        extension: String,
        /// Exact registered name.
        name: String,
    },
    /// One server's remote tool, matched against trusted metadata.
    Mcp {
        /// Configured server name.
        server: String,
        /// Original remote tool name.
        tool: String,
    },
    /// One otherwise unknown registration name.
    Dynamic {
        /// Exact registered name.
        name: String,
    },
}
impl ToolSelector {
    pub(crate) fn matches(&self, name: &str, origin: &ToolOrigin) -> bool {
        match (self, origin) {
            (Self::Any, _) => true,
            (Self::Builtin { name: expected }, ToolOrigin::Builtin) => expected == name,
            (
                Self::Extension {
                    extension,
                    name: expected,
                },
                ToolOrigin::Extension { name: source },
            ) => extension == source && expected == name,
            (
                Self::Mcp { server, tool },
                ToolOrigin::Mcp {
                    server: source,
                    tool: remote,
                    ..
                },
            ) => server == source && tool == remote,
            (Self::Dynamic { name: expected }, ToolOrigin::Dynamic) => expected == name,
            _ => false,
        }
    }
}
/// Resource condition supported by a known builtin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ResourceMatcher {
    /// A resolved file/search target inside the session cwd.
    Workspace,
    /// A resolved target outside the session cwd.
    External,
    /// One exact path; relative configuration paths are resolved against cwd.
    Path {
        /// File or search root, without prefix/glob matching.
        path: PathBuf,
    },
    /// One complete builtin shell command.
    Command {
        /// Exact source string.
        command: String,
    },
}
/// One explicit rule; matching denies outrank asks, which outrank allows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PermissionRule {
    /// Unique nonempty diagnostic identity.
    pub id: String,
    /// Registration selector.
    pub tool: ToolSelector,
    /// Optional additional known-resource condition.
    pub resource: Option<ResourceMatcher>,
    /// Permission outcome.
    pub effect: PermissionEffect,
}
/// Immutable policy for a live session.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PermissionOptions {
    /// Default handling of unresolved calls.
    pub mode: ApprovalMode,
    /// Explicit rules, evaluated independent of order.
    pub rules: Vec<PermissionRule>,
}
