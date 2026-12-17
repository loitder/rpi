//! Typed tool development, selectable local tools and reusable output capture.
//!
//! Implement [`rpi_agent::Tool`] and call [`crate::Extension::add_tool`]. Schema
//! generation and runtime dispatch are handled during registration. Runtime JSON
//! tools use [`rpi_agent::DynamicTool`] through the same Core execution path.
mod bash;
mod edit;
mod files;
mod find;
mod grep;
mod ls;
mod output;
mod read;
mod search;
mod write;

pub use bash::{BashParams, BashTool};
pub use edit::{EditParams, EditTool};
pub use find::{FindParams, FindTool};
pub use grep::{GrepParams, GrepTool};
pub use ls::{LsParams, LsTool};
pub use output::{CapturedOutput, OutputCapture};
pub use read::{ReadParams, ReadTool};
pub use write::{WriteParams, WriteTool};

use crate::WorkspaceOptions;
use rpi_agent::RegisteredTool;

/// A local tool selected when a session opens; order determines declaration order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum BuiltinTool {
    /// Read a bounded range of UTF-8 file lines.
    Read,
    /// Replace one unambiguous text occurrence and return a diff.
    Edit,
    /// Create or overwrite a UTF-8 file.
    Write,
    /// Execute a bounded shell command and reap its process group.
    Bash,
    /// Search file contents with ripgrep, including contextual source lines.
    Grep,
    /// Find files and directories by glob using fd.
    Find,
    /// List directory entries including hidden names.
    Ls,
}

impl BuiltinTool {
    /// Minimal coding tools, matching the default session selection.
    pub fn coding() -> Vec<Self> {
        // Keep the default declaration set small: extra discovery tools are
        // available without making every coding request choose among overlaps.
        vec![Self::Read, Self::Edit, Self::Write, Self::Bash]
    }

    /// File inspection and discovery without shell execution or write tools.
    /// This selection does not constrain tools contributed by extensions or MCP.
    pub fn read_only() -> Vec<Self> {
        // Discovery must remain possible without a general-purpose shell. Pi's
        // read-only preset uses the same four capabilities for that reason.
        vec![Self::Read, Self::Grep, Self::Find, Self::Ls]
    }

    /// Returns the wire-format lowercase name for this built-in tool.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Edit => "edit",
            Self::Write => "write",
            Self::Bash => "bash",
            Self::Grep => "grep",
            Self::Find => "find",
            Self::Ls => "ls",
        }
    }

    /// Parses a wire-format lowercase built-in tool name.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "read" => Some(Self::Read),
            "edit" => Some(Self::Edit),
            "write" => Some(Self::Write),
            "bash" => Some(Self::Bash),
            "grep" => Some(Self::Grep),
            "find" => Some(Self::Find),
            "ls" => Some(Self::Ls),
            _ => None,
        }
    }
}

pub(crate) fn builtins(
    settings: &WorkspaceOptions,
    sandbox_mode: &rpi_policy::SandboxMode,
) -> Vec<RegisteredTool> {
    settings
        .builtin_tools
        .iter()
        .map(|tool| {
            let cwd = settings.cwd.clone();
            let limit = settings.max_output_bytes;
            match tool {
                BuiltinTool::Read => RegisteredTool::new(ReadTool::new(cwd, limit)),
                BuiltinTool::Edit => RegisteredTool::new(EditTool::new(cwd, limit)),
                BuiltinTool::Write => RegisteredTool::new(WriteTool::new(cwd, limit)),
                BuiltinTool::Bash => {
                    let runtime = settings
                        .sandbox_runtime
                        .clone()
                        .unwrap_or_else(rpi_policy::default_sandbox_runtime);
                    if *sandbox_mode != rpi_policy::SandboxMode::Unrestricted
                        && runtime
                            .probe_capabilities()
                            .is_enforced_with_network_isolation()
                    {
                        let profile =
                            rpi_policy::SandboxProfileBuilder::new(sandbox_mode.clone(), &cwd)
                                .with_default_secret_env_scrub()
                                .build();
                        RegisteredTool::new(BashTool::with_sandbox(
                            cwd,
                            limit,
                            settings.bash_timeout,
                            profile,
                            runtime,
                        ))
                    } else {
                        RegisteredTool::new(BashTool::new(cwd, limit, settings.bash_timeout))
                    }
                }
                BuiltinTool::Grep => RegisteredTool::new(GrepTool::new(cwd, limit)),
                BuiltinTool::Find => RegisteredTool::new(FindTool::new(cwd, limit)),
                BuiltinTool::Ls => RegisteredTool::new(LsTool::new(cwd, limit)),
            }
        })
        .collect()
}
