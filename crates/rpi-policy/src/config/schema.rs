//! TOML `version = 1` schema definitions for `rpi` policy files.

use crate::{
    error::PolicyConfigError,
    model::{PermissionMode, PolicyDecision, ServerTrust, WorkspaceWriteConfig},
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, str::FromStr};

/// Policy file schema version supported by this crate.
pub const SUPPORTED_POLICY_VERSION: u32 = 1;

/// Helper deserializing either a single TOML string or an array of strings.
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

/// Top-level deserialized representation of a `policy.toml` file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyFile {
    /// Required schema version (must equal [`SUPPORTED_POLICY_VERSION`]).
    pub version: u32,
    /// Optional default permission and sandbox modes.
    #[serde(default)]
    pub defaults: DefaultsConfig,
    /// Optional sandbox configuration parameters.
    #[serde(default)]
    pub sandbox: SandboxConfig,
    /// Declarative policy rules.
    #[serde(default)]
    pub rules: Vec<RuleConfig>,
    /// Per-server MCP trust and tool allow/deny configuration.
    #[serde(default)]
    pub mcp_servers: BTreeMap<String, McpServerConfig>,
}

/// Named sandbox mode selector in TOML `[defaults]`.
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

impl FromStr for SandboxModeName {
    type Err = PolicyConfigError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "read-only" | "read_only" => Ok(Self::ReadOnly),
            "workspace-write" | "workspace_write" => Ok(Self::WorkspaceWrite),
            "unrestricted" => Ok(Self::Unrestricted),
            _ => Err(PolicyConfigError::InvalidSandboxMode {
                input: s.to_owned(),
            }),
        }
    }
}

/// `[defaults]` section of a policy TOML file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefaultsConfig {
    /// Default [`PermissionMode`].
    pub permission_mode: Option<PermissionMode>,
    /// Default sandbox mode name.
    pub sandbox_mode: Option<SandboxModeName>,
}

/// `[sandbox]` section of a policy TOML file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxConfig {
    /// Optional `[sandbox.workspace_write]` settings.
    pub workspace_write: Option<WorkspaceWriteConfig>,
}

/// Single `[[rules]]` entry in a policy TOML file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleConfig {
    /// Unique identifier within the declaring file/tier.
    pub id: String,
    /// Rule verdict (`allow`, `ask`, or `deny`).
    pub effect: PolicyDecision,
    /// Priority within the declaring tier (higher wins; defaults to `0`).
    #[serde(default)]
    pub priority: i32,
    /// Optional tool selector(s) (e.g. `"file_read"`, `["file_read", "file_write"]`, or `"*"`).
    pub tool: Option<StringOrVec>,
    /// Optional path glob matcher(s) for file actions.
    pub path_glob: Option<StringOrVec>,
    /// Optional token-level command prefix matchers (each inner `Vec<String>` is an `argv` prefix).
    #[serde(default)]
    pub command_prefix: Vec<Vec<String>>,
    /// Optional linear-time regex matched against shell subcommands.
    pub command_regex: Option<String>,
    /// Optional predicate matching paths outside (`true`) or inside (`false`) the workspace.
    pub external_directory: Option<bool>,
    /// Optional host glob matcher(s) for network fetch actions.
    pub host_glob: Option<StringOrVec>,
    /// Optional MCP server name or glob matcher.
    pub mcp_server: Option<String>,
    /// Optional MCP tool name or glob matcher(s).
    pub mcp_tool: Option<StringOrVec>,
    /// Optional list of [`PermissionMode`] values where this rule applies (empty means all modes).
    #[serde(default)]
    pub modes: Vec<PermissionMode>,
    /// Optional human-readable rationale surfaced in diagnostics and UI.
    pub reason: Option<String>,
}

/// `[mcp_servers.<name>]` entry configuring MCP server trust and tool lists.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerConfig {
    /// Configured trust level for this MCP server (defaults to [`ServerTrust::Untrusted`]).
    #[serde(default)]
    pub trust: ServerTrust,
    /// Optional list of explicitly allowed tool patterns.
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    /// Optional list of explicitly denied tool patterns.
    #[serde(default)]
    pub denied_tools: Vec<String>,
}
