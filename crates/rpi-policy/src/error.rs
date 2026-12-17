//! Centralized error types for `rpi-policy`.

use std::path::PathBuf;
use thiserror::Error;

/// Errors raised while validating or compiling in-memory policy layers and rules.
#[derive(Debug, Error)]
pub enum PolicyConfigError {
    /// A rule failed structural validation.
    #[error("invalid rule `{rule_id}` in `{path}`: {message}")]
    InvalidRule {
        /// Source label or path of the policy layer.
        path: PathBuf,
        /// Rule identifier (or `<empty>` if missing).
        rule_id: String,
        /// Human-readable validation reason.
        message: String,
    },

    /// Two rules in the same configuration tier declared the same rule identifier.
    #[error("duplicate rule id `{rule_id}` in `{path}`")]
    DuplicateRuleId {
        /// Source label or path of the policy layer.
        path: PathBuf,
        /// Duplicated rule identifier.
        rule_id: String,
    },

    /// A `command_regex` expression failed to compile or exceeded regex complexity limits.
    #[error("invalid regex `{pattern}` in rule `{rule_id}` (`{path}`): {source}")]
    InvalidRegex {
        /// Source label or path of the policy layer.
        path: PathBuf,
        /// Rule identifier owning the regex.
        rule_id: String,
        /// Raw regex pattern string.
        pattern: String,
        /// Underlying regex compilation error.
        #[source]
        source: regex::Error,
    },

    /// A glob pattern failed to compile into a matcher.
    #[error("invalid glob `{pattern}` in rule `{rule_id}` (`{path}`): {message}")]
    InvalidGlob {
        /// Source label or path of the policy layer.
        path: PathBuf,
        /// Rule identifier owning the glob.
        rule_id: String,
        /// Raw glob pattern string.
        pattern: String,
        /// Compilation failure detail.
        message: String,
    },

    /// Invalid permission mode string encountered during parsing.
    #[error("invalid permission mode `{input}`")]
    InvalidPermissionMode {
        /// Raw input string.
        input: String,
    },
}

/// Errors raised while normalizing tool arguments into canonical [`crate::ToolAction`] values.
#[derive(Debug, Error)]
pub enum NormalizeError {
    /// Failed to parse a URL for a network fetch action.
    #[error("invalid URL `{input}`: {source}")]
    InvalidUrl {
        /// Raw URL string provided by the tool call.
        input: String,
        /// Underlying URL parser error.
        #[source]
        source: url::ParseError,
    },

    /// A path could not be canonically resolved safely.
    #[error("failed to resolve path `{path}`: {reason}")]
    PathResolution {
        /// Raw path string.
        path: String,
        /// Reason canonical resolution failed.
        reason: String,
    },

    /// Required tool argument was missing or had an unexpected JSON type.
    #[error("invalid arguments for tool `{tool}`: {message}")]
    InvalidArguments {
        /// Name of the tool being normalized.
        tool: String,
        /// Description of the argument mismatch.
        message: String,
    },
}

/// Errors raised while probing, preparing, or executing commands inside an OS sandbox.
#[derive(Debug, Error)]
pub enum SandboxError {
    /// No suitable OS sandbox backend is available on this host.
    #[error("OS sandbox unavailable: {0}")]
    Unavailable(String),

    /// Failed to render or validate a platform sandbox profile.
    #[error("invalid sandbox profile: {0}")]
    ProfileRender(String),

    /// Command specification was invalid (for example empty command string).
    #[error("invalid shell execution spec: {0}")]
    InvalidSpec(String),

    /// Failed to spawn the sandbox wrapper or target shell process.
    #[error("failed to spawn `{command}`: {source}")]
    Spawn {
        /// Executable name or path that failed to spawn.
        command: String,
        /// Underlying OS spawn error.
        #[source]
        source: std::io::Error,
    },

    /// I/O error while creating temporary sandbox files or reading child pipes.
    #[error("sandbox I/O error ({context}): {source}")]
    Io {
        /// Operation context describing what failed.
        context: String,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Sandbox execution was cancelled externally.
    #[error("sandbox execution cancelled")]
    Cancelled,
}
