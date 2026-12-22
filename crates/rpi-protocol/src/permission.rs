//! Permission modes, OS sandbox states, policy rules, workspace trust, and introspection views.

use crate::{ApprovalScope, SessionId, Timestamp};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Permission operating mode governing both approval policy and OS sandbox boundary.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    /// Read-only exploration (`read-only` OS sandbox); denies file writes, mutating shell, and non-read-only MCP calls.
    ReadOnly,
    /// Sandboxed auto mode (`workspace-write` OS sandbox, default): workspace edits, safe read-only shell,
    /// and sandboxed shell commands run without prompts; external/sensitive/unsandboxed/untrusted actions ask.
    #[default]
    Auto,
    /// Full access (`unrestricted`, no OS sandbox); skips approval prompts while honoring explicit `deny` rules.
    FullAccess,
}

impl PermissionMode {
    /// Returns the wire-format `snake_case` representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::Auto => "auto",
            Self::FullAccess => "full_access",
        }
    }
}

impl fmt::Display for PermissionMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Effect of an explicit permission rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum PermissionEffect {
    /// Explicitly authorize matching tool calls.
    Allow,
    /// Require per-call confirmation (disallowing reusable session grants).
    Ask,
    /// Explicitly reject matching tool calls.
    Deny,
}

/// OS-level sandbox enforcement mode linked to [`PermissionMode`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum SandboxMode {
    /// Read-only filesystem sandbox (`read-only`).
    ReadOnly,
    /// Workspace-scoped read/write sandbox (`workspace-write`, default).
    #[default]
    WorkspaceWrite,
    /// No OS sandbox restriction (`unrestricted`).
    Unrestricted,
}

impl SandboxMode {
    /// Returns the wire-format `kebab-case` representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::WorkspaceWrite => "workspace-write",
            Self::Unrestricted => "unrestricted",
        }
    }
}

impl fmt::Display for SandboxMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Active workspace trust classification controlling repository-shared policy rules.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceTrust {
    /// Repository-shared rules and relaxations are honored.
    Trusted,
    /// Repository-shared allow rules and relaxations are ignored (default).
    #[default]
    Untrusted,
}

impl WorkspaceTrust {
    /// Returns the wire-format `snake_case` representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Trusted => "trusted",
            Self::Untrusted => "untrusted",
        }
    }
}

impl fmt::Display for WorkspaceTrust {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Configuration precedence tier owning an effective permission rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum PolicyTier {
    /// Organization/host-enforced ceiling rules.
    Managed,
    /// Runtime CLI flags or per-session API overrides.
    RuntimeCli,
    /// Local untracked project policy (`.rpi/policy.local.toml`).
    ProjectLocal,
    /// Ephemeral live session-memory grants.
    SessionMemory,
    /// Repository-shared project policy (`.rpi/policy.toml`).
    ProjectShared,
    /// User-global policy under `$RPI_HOME`.
    UserGlobal,
    /// Built-in default rules.
    BuiltInDefault,
}

impl PolicyTier {
    /// Returns the wire-format `snake_case` representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Managed => "managed",
            Self::RuntimeCli => "runtime_cli",
            Self::ProjectLocal => "project_local",
            Self::SessionMemory => "session_memory",
            Self::ProjectShared => "project_shared",
            Self::UserGlobal => "user_global",
            Self::BuiltInDefault => "built_in_default",
        }
    }
}

impl fmt::Display for PolicyTier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One explicit policy rule aligned with `rpi-policy`'s unified `[[permissions.rules]]` model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PolicyRule {
    /// Unique non-empty rule identifier within its declaring tier.
    pub id: String,
    /// Policy decision applied when matched (`allow`, `ask`, or `deny`).
    pub effect: PermissionEffect,
    /// Priority within its declaring tier (higher wins; defaults to `0`).
    #[serde(default)]
    pub priority: i32,
    /// Optional tool selector(s) (for example `["file_read"]`, `["shell_exec"]`, or `["*"]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool: Vec<String>,
    /// Optional path glob matcher(s) for file actions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path_glob: Vec<String>,
    /// Optional token-level `argv` command prefixes for shell subcommands.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command_prefix: Vec<Vec<String>>,
    /// Optional linear-time regex matched against shell subcommands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_regex: Option<String>,
    /// Optional external-directory predicate (`true` = outside workspace, `false` = inside workspace).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_directory: Option<bool>,
    /// Optional host glob matcher(s) for network fetch actions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub host_glob: Vec<String>,
    /// Optional MCP server name or glob matcher.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_server: Option<String>,
    /// Optional MCP tool name or glob matcher(s).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_tool: Vec<String>,
    /// Optional permission modes where this rule applies (empty means all modes).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modes: Vec<PermissionMode>,
    /// Optional human-readable rationale.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl PolicyRule {
    /// Creates a minimal rule with the given `id` and `effect` and empty matchers.
    #[must_use]
    pub fn new(id: impl Into<String>, effect: PermissionEffect) -> Self {
        Self {
            id: id.into(),
            effect,
            priority: 0,
            tool: Vec::new(),
            path_glob: Vec::new(),
            command_prefix: Vec::new(),
            command_regex: None,
            external_directory: None,
            host_glob: Vec::new(),
            mcp_server: None,
            mcp_tool: Vec::new(),
            modes: Vec::new(),
            reason: None,
        }
    }
}

/// Session-level or server-ceiling permission policy configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PermissionsConfig {
    /// Default mode for unresolved tool calls.
    #[serde(default)]
    pub mode: PermissionMode,
    /// Explicit rules (deny outranks ask, which outranks allow).
    #[serde(default)]
    pub rules: Vec<PolicyRule>,
}

/// Summary of a single live session-scoped approval grant returned by `/permissions` introspection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionGrant {
    /// Stable grant identifier (for example `"grt_1"` or a session rule ID) usable for revocation.
    pub id: String,
    /// Human-readable description of the granted tool and scope.
    pub summary: String,
    /// Exact reusable approval scope granted for the live session.
    pub scope: ApprovalScope,
    /// Optional UTC timestamp when the grant was installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<Timestamp>,
}

/// Summary of one merged effective permission rule in exact evaluation precedence order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct EffectiveRule {
    /// Configuration tier owning this rule.
    pub tier: PolicyTier,
    /// Rule identifier within its tier.
    pub id: String,
    /// Verdict effect (`allow`, `ask`, or `deny`).
    pub effect: PermissionEffect,
    /// Numeric priority within its tier.
    pub priority: i32,
    /// Concise human-readable match selector summary.
    pub summary: String,
    /// Optional identifier of a higher-precedence rule shadowing this rule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadowed_by: Option<String>,
}

/// Summary of trust-gated declarations inside `<workspace>/.rpi/policy.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct RepoPolicySummary {
    /// Number of `allow` rules declared in repository-shared policy.
    #[serde(default)]
    pub allow_rule_count: usize,
    /// Mode, sandbox, or MCP trust relaxations declared in repository-shared policy.
    #[serde(default)]
    pub mode_relaxations: Vec<String>,
}

impl RepoPolicySummary {
    /// Returns `true` when the repository policy contains trust-gated grants or relaxations.
    #[must_use]
    pub fn has_trust_gated_entries(&self) -> bool {
        self.allow_rule_count > 0 || !self.mode_relaxations.is_empty()
    }
}

/// Live runtime `/permissions` introspection view for a session (`GET /v1/sessions/{sessionId}/permissions`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionPermissionsView {
    /// Owning session identity (`ses_*`).
    pub session_id: SessionId,
    /// Whether this view reflects a live in-memory session (`true`) or a lock-free offline resolution (`false`).
    #[serde(default)]
    pub live: bool,
    /// Active effective permission mode (`read_only`, `auto`, or `full_access`).
    pub mode: PermissionMode,
    /// Active OS sandbox mode derived from `mode` (`read-only`, `workspace-write`, or `unrestricted`).
    pub sandbox_mode: SandboxMode,
    /// Whether OS-level sandboxing is actively enforced by the host runtime for this session.
    #[serde(default)]
    pub sandbox_active: bool,
    /// Human-readable reason when OS sandboxing is configured but unavailable on the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_unavailable_reason: Option<String>,
    /// Whether the server permits switching this session to `full_access`.
    #[serde(default)]
    pub allow_full_access: bool,
    /// Active workspace trust state (`trusted` or `untrusted`).
    pub workspace_trust: WorkspaceTrust,
    /// Whether an explicit trust decision (trusted or untrusted) is recorded for this workspace.
    #[serde(default)]
    pub workspace_trust_known: bool,
    /// Number of repository-shared rules or relaxations currently ignored because the workspace is untrusted.
    #[serde(default)]
    pub ignored_untrusted_count: usize,
    /// Optional summary of trust-gated declarations found in `<workspace>/.rpi/policy.toml`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_policy_summary: Option<RepoPolicySummary>,
    /// Merged effective rules sorted in exact evaluation precedence order.
    #[serde(default)]
    pub effective_rules: Vec<EffectiveRule>,
    /// Human-readable conflict warnings for shadowed rules.
    #[serde(default)]
    pub shadowed_warnings: Vec<String>,
    /// Active live session-scoped approval grants.
    #[serde(default)]
    pub session_grants: Vec<SessionGrant>,
}

/// Requested workspace trust update for `PATCH /v1/sessions/{sessionId}/permissions`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceTrustAction {
    /// Persist trust for the session's workspace directory and reload policy.
    Trust,
    /// Persist trust for the workspace's parent directory (when not filesystem root) and reload policy.
    TrustParent,
    /// Persist explicit untrusted state for the session's workspace and reload policy.
    Untrust,
    /// Continue this session as untrusted without writing to the persistent trust store.
    SessionUntrusted,
}

/// Request body for `PATCH /v1/sessions/{sessionId}/permissions`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct UpdateSessionPermissionsRequest {
    /// Optional replacement permission mode (atomically updates linked OS sandbox mode).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<PermissionMode>,
    /// Optional workspace trust decision update (`trust`, `trust_parent`, `untrust`, or `session_untrusted`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_trust: Option<WorkspaceTrustAction>,
}

/// Response body for `DELETE /v1/sessions/{sessionId}/permissions/grants` and `DELETE /v1/sessions/{sessionId}/permissions/grants/{grantId}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct RevokeGrantResponse {
    /// Owning session identity (`ses_*`).
    pub session_id: SessionId,
    /// Number of live session grants revoked (`0` when grant ID was not present).
    pub revoked_count: usize,
}
