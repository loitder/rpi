//! In-memory policy schema types shared by `rpi-config` and `rpi-policy`.

use crate::{
    error::PolicyConfigError,
    model::{PermissionMode, PolicyDecision, RuleDraft, ServerTrust, WorkspaceWriteConfig},
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};
use uuid::Uuid;

/// Policy schema version supported by this crate.
pub const SUPPORTED_POLICY_VERSION: u32 = 1;

const fn default_policy_version() -> u32 {
    SUPPORTED_POLICY_VERSION
}

/// Helper deserializing either a single string or an array of strings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StringOrVec {
    /// A single string value.
    Single(String),
    /// A list of string values.
    Many(Vec<String>),
}

impl StringOrVec {
    /// Consumes this value and returns a normalized `Vec<String>`.
    #[must_use]
    pub fn into_vec(self) -> Vec<String> {
        match self {
            Self::Single(s) => vec![s],
            Self::Many(v) => v,
        }
    }

    /// Returns an iterator over string slices contained in this value.
    pub fn iter(&self) -> impl Iterator<Item = &str> {
        let slice: &[String] = match self {
            Self::Single(s) => std::slice::from_ref(s),
            Self::Many(v) => v.as_slice(),
        };
        slice.iter().map(String::as_str)
    }
}

/// In-memory policy projection of one configuration layer (`permissions`, `sandbox`, `mcp_servers`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyFile {
    /// Schema version (defaults to [`SUPPORTED_POLICY_VERSION`]).
    #[serde(default = "default_policy_version")]
    pub version: u32,
    /// Optional `[permissions]` mode and declarative rules.
    #[serde(default)]
    pub permissions: PermissionsSection,
    /// Optional `[sandbox]` mode and workspace-write parameters.
    #[serde(default)]
    pub sandbox: SandboxConfig,
    /// Per-server MCP trust and tool allow/deny configuration from `[mcp_servers.<name>]`.
    #[serde(default)]
    pub mcp_servers: BTreeMap<String, McpServerConfig>,
}

impl Default for PolicyFile {
    fn default() -> Self {
        Self {
            version: SUPPORTED_POLICY_VERSION,
            permissions: PermissionsSection::default(),
            sandbox: SandboxConfig::default(),
            mcp_servers: BTreeMap::new(),
        }
    }
}

/// Named sandbox mode selector in `[sandbox]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SandboxModeName {
    /// Entire filesystem read-only.
    ReadOnly,
    /// Workspace writable with protected read-only paths.
    WorkspaceWrite,
    /// Unrestricted (no OS sandbox).
    Unrestricted,
}

/// `[permissions]` section of a configuration layer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PermissionsSection {
    /// Optional default [`PermissionMode`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<PermissionMode>,
    /// Declarative `[[permissions.rules]]` entries.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<RuleConfig>,
}

/// `[sandbox]` section of a configuration layer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxConfig {
    /// Optional default sandbox mode name (omitted follows `permissions.mode`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<SandboxModeName>,
    /// Optional `[sandbox.workspace_write]` settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_write: Option<WorkspaceWriteConfig>,
}

/// Single `[[permissions.rules]]` entry in a configuration layer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleConfig {
    /// Unique identifier within the declaring tier.
    pub id: String,
    /// Rule verdict (`allow`, `ask`, or `deny`).
    pub effect: PolicyDecision,
    /// Priority within the declaring tier (higher wins; defaults to `0`).
    #[serde(default)]
    pub priority: i32,
    /// Optional tool selector(s) (e.g. `"file_read"`, `["file_read", "file_write"]`, or `"*"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<StringOrVec>,
    /// Optional path glob matcher(s) for file actions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_glob: Option<StringOrVec>,
    /// Optional token-level command prefix matchers (each inner `Vec<String>` is an `argv` prefix).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command_prefix: Vec<Vec<String>>,
    /// Optional linear-time regex matched against shell subcommands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_regex: Option<String>,
    /// Optional predicate matching paths outside (`true`) or inside (`false`) the workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_directory: Option<bool>,
    /// Optional host glob matcher(s) for network fetch actions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_glob: Option<StringOrVec>,
    /// Optional MCP server name or glob matcher.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_server: Option<String>,
    /// Optional MCP tool name or glob matcher(s).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_tool: Option<StringOrVec>,
    /// Optional list of [`PermissionMode`] values where this rule applies (empty means all modes).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modes: Vec<PermissionMode>,
    /// Optional human-readable rationale surfaced in diagnostics and UI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Policy projection of `[mcp_servers.<name>]` configuring MCP server trust and tool lists.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerConfig {
    /// Optional enable toggle (`Some(false)` disables an inherited MCP server).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Configured trust level for this MCP server (defaults to [`ServerTrust::Untrusted`]).
    #[serde(default)]
    pub trust: ServerTrust,
    /// Optional list of explicitly allowed tool patterns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_tools: Vec<String>,
    /// Optional list of explicitly denied tool patterns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub denied_tools: Vec<String>,
}

/// Converts a [`RuleDraft`] into a validated [`RuleConfig`] ready for compilation or persistence.
///
/// # Errors
/// Returns [`PolicyConfigError::InvalidRule`] if the draft lacks a tool/MCP selector or contains
/// empty command prefix tokens.
pub fn rule_config_from_draft(draft: &RuleDraft) -> Result<RuleConfig, PolicyConfigError> {
    let trimmed_id = draft.id.trim();
    let id = if trimmed_id.is_empty() {
        format!("rule-{}", Uuid::new_v4().simple())
    } else {
        trimmed_id.to_owned()
    };

    let has_tool = draft
        .tool
        .as_deref()
        .is_some_and(|tool| !tool.trim().is_empty());
    let has_mcp = draft.mcp_server.is_some() || draft.mcp_tool.is_some();
    if !has_tool && !has_mcp {
        return Err(PolicyConfigError::InvalidRule {
            path: PathBuf::from("<draft>"),
            rule_id: id,
            message: "rule draft must specify `tool` or `mcp_server`/`mcp_tool`".to_owned(),
        });
    }

    for prefix in &draft.command_prefix {
        if prefix.is_empty() || prefix.iter().any(|tok| tok.is_empty()) {
            return Err(PolicyConfigError::InvalidRule {
                path: PathBuf::from("<draft>"),
                rule_id: id,
                message: "command_prefix entries must be non-empty token arrays".to_owned(),
            });
        }
    }

    let path_glob = if draft.path_glob.is_empty() {
        None
    } else if draft.path_glob.len() == 1 {
        Some(StringOrVec::Single(draft.path_glob[0].clone()))
    } else {
        Some(StringOrVec::Many(draft.path_glob.clone()))
    };

    Ok(RuleConfig {
        id,
        effect: draft.effect,
        priority: 100,
        tool: draft.tool.clone().map(StringOrVec::Single),
        path_glob,
        command_prefix: draft.command_prefix.clone(),
        command_regex: None,
        external_directory: None,
        host_glob: None,
        mcp_server: draft.mcp_server.clone(),
        mcp_tool: draft.mcp_tool.clone().map(StringOrVec::Single),
        modes: Vec::new(),
        reason: draft.reason.clone(),
    })
}
