//! Centralized error types for `rpi-policy`.

use std::path::PathBuf;
use thiserror::Error;

/// Errors raised while discovering, parsing, validating, or compiling policy configurations.
#[derive(Debug, Error)]
pub enum PolicyConfigError {
    /// Failed to read a policy configuration file from disk.
    #[error("failed to read policy file `{path}`: {source}")]
    Io {
        /// Path of the policy file that could not be read.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Failed to parse TOML syntax in a policy configuration file.
    #[error("failed to parse TOML in policy file `{path}`: {source}")]
    TomlParse {
        /// Path of the policy file containing invalid TOML.
        path: PathBuf,
        /// Underlying TOML deserialization error.
        #[source]
        source: toml::de::Error,
    },

    /// Unsupported schema version in a policy configuration file.
    #[error("unsupported policy schema version {found} in `{path}` (expected version {expected})")]
    UnsupportedVersion {
        /// Path of the policy file.
        path: PathBuf,
        /// Schema version found in the file.
        found: u32,
        /// Schema version expected by this engine.
        expected: u32,
    },

    /// A rule in a policy file failed structural validation.
    #[error("invalid rule `{rule_id}` in `{path}`: {message}")]
    InvalidRule {
        /// Path of the policy file.
        path: PathBuf,
        /// Rule identifier (or `<empty>` if missing).
        rule_id: String,
        /// Human-readable validation reason.
        message: String,
    },

    /// Two rules in the same configuration tier declared the same rule identifier.
    #[error("duplicate rule id `{rule_id}` in `{path}`")]
    DuplicateRuleId {
        /// Path of the policy file.
        path: PathBuf,
        /// Duplicated rule identifier.
        rule_id: String,
    },

    /// A `command_regex` expression failed to compile or exceeded regex complexity limits.
    #[error("invalid regex `{pattern}` in rule `{rule_id}` (`{path}`): {source}")]
    InvalidRegex {
        /// Path of the policy file.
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
        /// Path of the policy file.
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

    /// Invalid sandbox mode string encountered during parsing.
    #[error("invalid sandbox mode `{input}`")]
    InvalidSandboxMode {
        /// Raw input string.
        input: String,
    },

    /// A managed governance lock rejected a requested mode override.
    #[error("permission mode `{requested}` is disabled by managed governance policy")]
    GovernanceLocked {
        /// Requested permission mode name.
        requested: String,
    },

    /// A hook entry in a policy file failed structural validation.
    #[error("invalid hook `{hook_id}` in `{path}`: {message}")]
    InvalidHook {
        /// Path of the policy file.
        path: PathBuf,
        /// Hook identifier (or fallback positional label).
        hook_id: String,
        /// Human-readable validation reason.
        message: String,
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

/// Errors raised while atomically persisting policy rules or Workspace Trust records to disk.
#[derive(Debug, Error)]
pub enum PersistError {
    /// Failed to perform filesystem I/O while reading, creating, syncing, or renaming a file.
    #[error("persistence I/O failed for `{path}`: {source}")]
    Io {
        /// Target file or directory path.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Failed to parse existing TOML contents before appending or updating entries.
    #[error("failed to parse existing TOML in `{path}`: {source}")]
    TomlParse {
        /// Path of the TOML file.
        path: PathBuf,
        /// Underlying TOML deserialization error.
        #[source]
        source: toml::de::Error,
    },

    /// Failed to serialize updated TOML contents.
    #[error("failed to serialize TOML for `{path}`: {source}")]
    TomlSerialize {
        /// Path of the TOML file.
        path: PathBuf,
        /// Underlying TOML serialization error.
        #[source]
        source: toml::ser::Error,
    },

    /// Existing policy file uses an unsupported schema version.
    #[error("unsupported policy schema version {found} in `{path}` (expected version {expected})")]
    UnsupportedVersion {
        /// Path of the policy file.
        path: PathBuf,
        /// Schema version found in the file.
        found: u32,
        /// Schema version expected by this crate.
        expected: u32,
    },

    /// User-global persistence was requested, but no home directory was supplied or discovered.
    #[error("cannot resolve user-global policy path: home directory is unavailable")]
    MissingHomeDir,

    /// Supplied rule draft failed validation prior to persistence.
    #[error("invalid rule draft `{rule_id}`: {message}")]
    InvalidRule {
        /// Rule identifier (or `<empty>`).
        rule_id: String,
        /// Human-readable validation reason.
        message: String,
    },
}

/// Errors raised by an [`crate::ApprovalTransport`] while collecting an approval decision.
#[derive(Debug, Error)]
pub enum TransportError {
    /// No interactive approval transport is available.
    #[error("approval transport unavailable: {0}")]
    Unavailable(String),

    /// Approval request was cancelled before a decision was received.
    #[error("approval request cancelled")]
    Cancelled,

    /// Approval request timed out before a decision was received.
    #[error("approval request timed out")]
    Timeout,

    /// Remote protocol (such as ACP) returned a malformed or disallowed payload.
    #[error("approval transport protocol error: {0}")]
    Protocol(String),

    /// Unexpected internal transport error.
    #[error("approval transport error: {0}")]
    Internal(String),
}

/// Errors raised by [`crate::ApprovalBroker`] during queue processing, transport, or persistence.
#[derive(Debug, Error)]
pub enum BrokerError {
    /// Approval wait was cancelled before reaching or completing the queue head.
    #[error("approval cancelled")]
    Cancelled,

    /// Underlying approval transport failed.
    #[error(transparent)]
    Transport(#[from] TransportError),

    /// Atomic persistence of an approved or denied rule failed.
    #[error(transparent)]
    Persist(#[from] PersistError),

    /// Rule validation or compilation failed while applying a decision.
    #[error(transparent)]
    Config(#[from] PolicyConfigError),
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

    /// Approval broker failed while requesting sandbox capability escalation.
    #[error(transparent)]
    Broker(#[from] BrokerError),
}

/// Errors raised while validating or executing programmable `PreToolUse` / `PermissionRequest` hooks.
#[derive(Debug, Error)]
pub enum HookError {
    /// Hook definition was structurally invalid (missing handler, invalid URL, unsupported event).
    #[error("invalid hook `{hook_id}`: {message}")]
    InvalidConfig {
        /// Identifier of the hook that failed validation.
        hook_id: String,
        /// Human-readable validation reason.
        message: String,
    },

    /// Failed to spawn the local hook command subprocess.
    #[error("hook `{hook_id}` failed to spawn `{command}`: {source}")]
    Spawn {
        /// Identifier of the hook.
        hook_id: String,
        /// Executable name or path.
        command: String,
        /// Underlying OS spawn error.
        #[source]
        source: std::io::Error,
    },

    /// I/O error while piping stdin or reading stdout/stderr from a command hook.
    #[error("hook `{hook_id}` I/O error ({context}): {source}")]
    Io {
        /// Identifier of the hook.
        hook_id: String,
        /// Short description of the I/O step.
        context: String,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Hook did not complete within its configured timeout and was terminated.
    #[error("hook `{hook_id}` timed out after {timeout_ms}ms")]
    Timeout {
        /// Identifier of the hook.
        hook_id: String,
        /// Effective timeout duration in milliseconds.
        timeout_ms: u64,
    },

    /// Command hook exited with a non-zero exit code or signal.
    #[error("hook `{hook_id}` exited unsuccessfully (code: {code:?}): {stderr}")]
    NonZeroExit {
        /// Identifier of the hook.
        hook_id: String,
        /// Process exit code, or `None` if terminated by signal.
        code: Option<i32>,
        /// Capped stderr snippet emitted by the hook process.
        stderr: String,
    },

    /// Hook stdout or HTTP response body exceeded the configured maximum byte cap.
    #[error("hook `{hook_id}` output exceeded limit of {limit_bytes} bytes")]
    OutputTooLarge {
        /// Identifier of the hook.
        hook_id: String,
        /// Configured hard byte limit.
        limit_bytes: usize,
    },

    /// Hook returned invalid JSON or an unrecognized decision schema.
    #[error("hook `{hook_id}` returned invalid response: {message}")]
    InvalidResponse {
        /// Identifier of the hook.
        hook_id: String,
        /// Description of the parse or schema failure.
        message: String,
    },

    /// HTTP webhook request failed at the transport/TLS/header layer.
    #[error("http hook `{hook_id}` transport error: {message}")]
    HttpTransport {
        /// Identifier of the hook.
        hook_id: String,
        /// Human-readable error message.
        message: String,
    },

    /// HTTP webhook returned a non-2xx HTTP status code.
    #[error("http hook `{hook_id}` returned HTTP {status}: {body}")]
    HttpStatus {
        /// Identifier of the hook.
        hook_id: String,
        /// HTTP status code.
        status: u16,
        /// Capped response body snippet.
        body: String,
    },
}

/// Errors raised by a [`crate::SafetyClassifier`] while evaluating an action in `Auto` mode.
#[derive(Debug, Error)]
pub enum ClassifierError {
    /// Classifier did not return a verdict within the configured timeout.
    #[error("safety classifier timed out after {timeout_ms}ms")]
    Timeout {
        /// Effective timeout duration in milliseconds.
        timeout_ms: u64,
    },

    /// Classifier returned malformed, non-JSON, or out-of-range verdict output.
    #[error("safety classifier returned invalid response: {0}")]
    InvalidResponse(String),

    /// Underlying model client, network, or provider backend failed.
    #[error("safety classifier backend error: {0}")]
    Backend(String),

    /// Classification was cancelled before completion.
    #[error("safety classifier cancelled")]
    Cancelled,
}

/// Errors raised by structured audit logging sinks (such as [`crate::JsonlAuditLogger`]).
#[derive(Debug, Error)]
pub enum AuditError {
    /// Filesystem I/O failure while opening, writing, or flushing an audit log file.
    #[error("audit log I/O failed for `{path}`: {source}")]
    Io {
        /// Target audit log file or directory path.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Failed to serialize a [`crate::PermissionAuditEvent`] as JSON.
    #[error("failed to serialize audit event: {0}")]
    Serialize(#[from] serde_json::Error),

    /// Background audit writer channel was closed before the operation completed.
    #[error("audit writer channel closed")]
    ChannelClosed,
}
