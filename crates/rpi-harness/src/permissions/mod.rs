//! Tool permission policy, separate from approval transport and OS isolation.
mod policy;
mod registry;
mod resource;
pub(crate) use policy::evaluate;
pub(crate) use registry::Registry;
pub(crate) use resource::Resource;
use rpi_policy::{
    PermissionMode, PersistScope, PolicyDecision, PolicySnapshot, RuleConfig, RuleDraft,
    SandboxMode, StringOrVec,
};
use rpi_protocol::{PermissionEffect, PermissionsConfig, PolicyRule};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// Host-injected callback persisting approved [`RuleDraft`] entries to configuration storage.
///
/// `rpi-harness` never writes configuration files directly; callers that support persistent
/// approval rules (such as `rpi-server` backed by `rpi-config`) inject an implementation via
/// [`crate::WorkspaceOptions::rule_persister`].
pub trait RulePersister: Send + Sync {
    /// Atomically persists `draft` for `cwd` under `scope`, returning the written config path.
    ///
    /// # Errors
    /// Returns a human-readable diagnostic string when validation or persistence fails.
    fn persist_rule(
        &self,
        cwd: &Path,
        scope: PersistScope,
        draft: &RuleDraft,
    ) -> Result<PathBuf, String>;
}

/// Permission operating mode governing default fallback policy and linked OS sandbox boundary.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalMode {
    /// Read-only exploration (`read-only` OS sandbox); denies writes, mutating shell, and non-read-only MCP calls.
    ReadOnly,
    /// Sandboxed auto mode (`workspace-write` OS sandbox, default): workspace edits, safe read-only shell,
    /// and sandboxed shell commands run without prompts; external/sensitive/unsandboxed/untrusted actions ask.
    #[default]
    Auto,
    /// Full access (`unrestricted`, no OS sandbox); skips approval prompts while honoring explicit `deny` rules.
    FullAccess,
}

impl ApprovalMode {
    /// Converts a wire [`rpi_protocol::PermissionMode`] to an [`ApprovalMode`].
    #[must_use]
    pub const fn from_dto(dto: rpi_protocol::PermissionMode) -> Self {
        match dto {
            rpi_protocol::PermissionMode::ReadOnly => Self::ReadOnly,
            rpi_protocol::PermissionMode::Auto => Self::Auto,
            rpi_protocol::PermissionMode::FullAccess => Self::FullAccess,
        }
    }

    /// Converts this mode to a wire [`rpi_protocol::PermissionMode`].
    #[must_use]
    pub const fn to_dto(self) -> rpi_protocol::PermissionMode {
        match self {
            Self::ReadOnly => rpi_protocol::PermissionMode::ReadOnly,
            Self::Auto => rpi_protocol::PermissionMode::Auto,
            Self::FullAccess => rpi_protocol::PermissionMode::FullAccess,
        }
    }

    /// Converts this mode into the canonical [`rpi_policy::PermissionMode`].
    #[must_use]
    pub const fn to_policy_mode(self) -> PermissionMode {
        match self {
            Self::ReadOnly => PermissionMode::ReadOnly,
            Self::Auto => PermissionMode::Auto,
            Self::FullAccess => PermissionMode::FullAccess,
        }
    }

    /// Converts a canonical [`rpi_policy::PermissionMode`] into an [`ApprovalMode`].
    #[must_use]
    pub const fn from_policy_mode(mode: PermissionMode) -> Self {
        match mode {
            PermissionMode::ReadOnly => Self::ReadOnly,
            PermissionMode::Auto => Self::Auto,
            PermissionMode::FullAccess => Self::FullAccess,
        }
    }

    /// Returns the default OS [`SandboxMode`] paired with this operating mode.
    #[must_use]
    pub fn sandbox_mode(self) -> SandboxMode {
        self.to_policy_mode().sandbox_mode()
    }

    /// Returns the monotonic strictness rank (higher is stricter).
    #[must_use]
    pub const fn strictness_rank(self) -> u8 {
        self.to_policy_mode().strictness_rank()
    }

    /// Returns `true` if this mode grants unrestricted full-access privileges.
    #[must_use]
    pub const fn is_full_access(self) -> bool {
        matches!(self, Self::FullAccess)
    }
}

/// Computes the effective OS [`SandboxMode`] for a live session by combining the active
/// [`ApprovalMode`] with any `[sandbox]` settings compiled into `snapshot`.
///
/// - `ReadOnly` always enforces [`SandboxMode::ReadOnly`].
/// - `FullAccess` always disables the OS sandbox ([`SandboxMode::Unrestricted`]).
/// - `Auto` honors `snapshot.default_sandbox` (preserving custom `[sandbox.workspace_write]`
///   parameters or explicit `[sandbox].mode` overrides from `config.toml`).
#[must_use]
pub(crate) fn effective_sandbox_mode(mode: ApprovalMode, snapshot: &PolicySnapshot) -> SandboxMode {
    match mode {
        ApprovalMode::ReadOnly => SandboxMode::ReadOnly,
        ApprovalMode::FullAccess => SandboxMode::Unrestricted,
        ApprovalMode::Auto => snapshot.default_sandbox.clone(),
    }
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

fn decision_from_dto(dto: PermissionEffect) -> PolicyDecision {
    match dto {
        PermissionEffect::Allow => PolicyDecision::Allow,
        PermissionEffect::Ask => PolicyDecision::Ask,
        PermissionEffect::Deny => PolicyDecision::Deny,
    }
}

fn decision_to_dto(decision: PolicyDecision) -> PermissionEffect {
    match decision {
        PolicyDecision::Allow => PermissionEffect::Allow,
        PolicyDecision::Ask => PermissionEffect::Ask,
        PolicyDecision::Deny => PermissionEffect::Deny,
    }
}

fn vec_to_string_or_vec(values: &[String]) -> Option<StringOrVec> {
    match values {
        [] => None,
        [single] => Some(StringOrVec::Single(single.clone())),
        many => Some(StringOrVec::Many(many.to_vec())),
    }
}

fn string_or_vec_to_vec(value: Option<&StringOrVec>) -> Vec<String> {
    value
        .map(|item| item.iter().map(str::to_owned).collect())
        .unwrap_or_default()
}

/// Converts a wire [`PolicyRule`] into a canonical [`RuleConfig`].
#[must_use]
pub fn rule_config_from_dto(dto: &PolicyRule) -> RuleConfig {
    RuleConfig {
        id: dto.id.clone(),
        effect: decision_from_dto(dto.effect),
        priority: dto.priority,
        tool: vec_to_string_or_vec(&dto.tool),
        path_glob: vec_to_string_or_vec(&dto.path_glob),
        command_prefix: dto.command_prefix.clone(),
        command_regex: dto.command_regex.clone(),
        external_directory: dto.external_directory,
        host_glob: vec_to_string_or_vec(&dto.host_glob),
        mcp_server: dto.mcp_server.clone(),
        mcp_tool: vec_to_string_or_vec(&dto.mcp_tool),
        modes: dto
            .modes
            .iter()
            .copied()
            .map(|m| ApprovalMode::from_dto(m).to_policy_mode())
            .collect(),
        reason: dto.reason.clone(),
    }
}

/// Converts a canonical [`RuleConfig`] into a wire [`PolicyRule`].
#[must_use]
pub fn rule_config_to_dto(rule: &RuleConfig) -> PolicyRule {
    PolicyRule {
        id: rule.id.clone(),
        effect: decision_to_dto(rule.effect),
        priority: rule.priority,
        tool: string_or_vec_to_vec(rule.tool.as_ref()),
        path_glob: string_or_vec_to_vec(rule.path_glob.as_ref()),
        command_prefix: rule.command_prefix.clone(),
        command_regex: rule.command_regex.clone(),
        external_directory: rule.external_directory,
        host_glob: string_or_vec_to_vec(rule.host_glob.as_ref()),
        mcp_server: rule.mcp_server.clone(),
        mcp_tool: string_or_vec_to_vec(rule.mcp_tool.as_ref()),
        modes: rule
            .modes
            .iter()
            .copied()
            .map(|m| ApprovalMode::from_policy_mode(m).to_dto())
            .collect(),
        reason: rule.reason.clone(),
    }
}

/// Immutable permission policy configuration for a live session.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PermissionOptions {
    /// Default operating mode governing fallback handling and linked OS sandbox boundary.
    pub mode: ApprovalMode,
    /// Explicit rules compiled into the session's unified [`PolicySnapshot`].
    pub rules: Vec<RuleConfig>,
}

impl PermissionOptions {
    /// Converts a wire [`PermissionsConfig`] to a [`PermissionOptions`].
    #[must_use]
    pub fn from_dto(dto: &PermissionsConfig) -> Self {
        Self {
            mode: ApprovalMode::from_dto(dto.mode),
            rules: dto.rules.iter().map(rule_config_from_dto).collect(),
        }
    }

    /// Converts these options to a wire [`PermissionsConfig`].
    #[must_use]
    pub fn to_dto(&self) -> PermissionsConfig {
        PermissionsConfig {
            mode: self.mode.to_dto(),
            rules: self.rules.iter().map(rule_config_to_dto).collect(),
        }
    }
}
