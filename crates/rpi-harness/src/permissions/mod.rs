//! Tool permission policy, separate from approval transport and OS isolation.
mod policy;
mod registry;
mod resource;
pub(crate) use policy::evaluate;
pub(crate) use registry::Registry;
pub(crate) use resource::Resource;
use rpi_protocol::{
    PermissionEffectDto, PermissionModeDto, PermissionRuleDto, PermissionsConfigDto,
    ResourceMatcherDto, ToolOrigin, ToolSelectorDto,
};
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

impl ApprovalMode {
    /// Converts a wire [`PermissionModeDto`] to an [`ApprovalMode`].
    #[must_use]
    pub const fn from_dto(dto: PermissionModeDto) -> Self {
        match dto {
            PermissionModeDto::Ask => Self::Ask,
            PermissionModeDto::Never => Self::Never,
            PermissionModeDto::AutoApprove => Self::AutoApprove,
        }
    }

    /// Converts this mode to a wire [`PermissionModeDto`].
    #[must_use]
    pub const fn to_dto(self) -> PermissionModeDto {
        match self {
            Self::Ask => PermissionModeDto::Ask,
            Self::Never => PermissionModeDto::Never,
            Self::AutoApprove => PermissionModeDto::AutoApprove,
        }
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

impl PermissionEffect {
    /// Converts a wire [`PermissionEffectDto`] to a [`PermissionEffect`].
    #[must_use]
    pub const fn from_dto(dto: PermissionEffectDto) -> Self {
        match dto {
            PermissionEffectDto::Allow => Self::Allow,
            PermissionEffectDto::Ask => Self::Ask,
            PermissionEffectDto::Deny => Self::Deny,
        }
    }

    /// Converts this effect to a wire [`PermissionEffectDto`].
    #[must_use]
    pub const fn to_dto(self) -> PermissionEffectDto {
        match self {
            Self::Allow => PermissionEffectDto::Allow,
            Self::Ask => PermissionEffectDto::Ask,
            Self::Deny => PermissionEffectDto::Deny,
        }
    }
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
    /// Converts a wire [`ToolSelectorDto`] to a [`ToolSelector`].
    #[must_use]
    pub fn from_dto(dto: &ToolSelectorDto) -> Self {
        match dto {
            ToolSelectorDto::Any => Self::Any,
            ToolSelectorDto::Builtin { name } => Self::Builtin { name: name.clone() },
            ToolSelectorDto::Extension { extension, name } => Self::Extension {
                extension: extension.clone(),
                name: name.clone(),
            },
            ToolSelectorDto::Mcp { server, tool } => Self::Mcp {
                server: server.clone(),
                tool: tool.clone(),
            },
            ToolSelectorDto::Dynamic { name } => Self::Dynamic { name: name.clone() },
            _ => Self::Any,
        }
    }

    /// Converts this selector to a wire [`ToolSelectorDto`].
    #[must_use]
    pub fn to_dto(&self) -> ToolSelectorDto {
        match self {
            Self::Any => ToolSelectorDto::Any,
            Self::Builtin { name } => ToolSelectorDto::Builtin { name: name.clone() },
            Self::Extension { extension, name } => ToolSelectorDto::Extension {
                extension: extension.clone(),
                name: name.clone(),
            },
            Self::Mcp { server, tool } => ToolSelectorDto::Mcp {
                server: server.clone(),
                tool: tool.clone(),
            },
            Self::Dynamic { name } => ToolSelectorDto::Dynamic { name: name.clone() },
        }
    }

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

impl ResourceMatcher {
    /// Converts a wire [`ResourceMatcherDto`] to a [`ResourceMatcher`].
    #[must_use]
    pub fn from_dto(dto: &ResourceMatcherDto) -> Self {
        match dto {
            ResourceMatcherDto::Workspace => Self::Workspace,
            ResourceMatcherDto::External => Self::External,
            ResourceMatcherDto::Path { path } => Self::Path { path: path.into() },
            ResourceMatcherDto::Command { command } => Self::Command {
                command: command.clone(),
            },
            _ => Self::External,
        }
    }

    /// Converts this matcher to a wire [`ResourceMatcherDto`].
    #[must_use]
    pub fn to_dto(&self) -> ResourceMatcherDto {
        match self {
            Self::Workspace => ResourceMatcherDto::Workspace,
            Self::External => ResourceMatcherDto::External,
            Self::Path { path } => ResourceMatcherDto::Path {
                path: path.display().to_string(),
            },
            Self::Command { command } => ResourceMatcherDto::Command {
                command: command.clone(),
            },
        }
    }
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

impl PermissionRule {
    /// Converts a wire [`PermissionRuleDto`] to a [`PermissionRule`].
    #[must_use]
    pub fn from_dto(dto: &PermissionRuleDto) -> Self {
        Self {
            id: dto.id.clone(),
            tool: ToolSelector::from_dto(&dto.tool),
            resource: dto.resource.as_ref().map(ResourceMatcher::from_dto),
            effect: PermissionEffect::from_dto(dto.effect),
        }
    }

    /// Converts this rule to a wire [`PermissionRuleDto`].
    #[must_use]
    pub fn to_dto(&self) -> PermissionRuleDto {
        PermissionRuleDto {
            id: self.id.clone(),
            tool: self.tool.to_dto(),
            resource: self.resource.as_ref().map(ResourceMatcher::to_dto),
            effect: self.effect.to_dto(),
        }
    }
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

impl PermissionOptions {
    /// Converts a wire [`PermissionsConfigDto`] to a [`PermissionOptions`].
    #[must_use]
    pub fn from_dto(dto: &PermissionsConfigDto) -> Self {
        Self {
            mode: ApprovalMode::from_dto(dto.mode),
            rules: dto.rules.iter().map(PermissionRule::from_dto).collect(),
        }
    }

    /// Converts these options to a wire [`PermissionsConfigDto`].
    #[must_use]
    pub fn to_dto(&self) -> PermissionsConfigDto {
        PermissionsConfigDto {
            mode: self.mode.to_dto(),
            rules: self.rules.iter().map(PermissionRule::to_dto).collect(),
        }
    }
}
