//! Unified `config.toml` schema, layer merging, `${ENV_VAR}` expansion, and redacted diagnostic views.

use crate::error::ConfigError;
use rpi_policy::{
    McpServerConfig as PolicyMcpConfig, PermissionsSection, PolicyFile, SUPPORTED_POLICY_VERSION,
    SandboxConfig, ServerTrust,
};
use rpi_protocol::ReasoningEffort;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fmt, fs,
    path::{Path, PathBuf},
};

/// Schema version supported by `rpi` `config.toml` and `trusted-workspaces.toml` files.
pub const SUPPORTED_CONFIG_VERSION: u32 = SUPPORTED_POLICY_VERSION;

/// Default maximum output tokens per model step when omitted by a provider entry.
pub const DEFAULT_MAX_TOKENS: u32 = 8192;

/// Default loopback TCP listen address surfaced in diagnostics when `[server].listen` is unset.
pub const DEFAULT_LISTEN_ADDR: &str = "127.0.0.1:4096";

const fn default_config_version() -> u32 {
    SUPPORTED_CONFIG_VERSION
}

/// Wire API dialect configured under `[providers.<name>].api`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProviderApi {
    /// OpenAI Chat Completions streaming protocol.
    #[serde(rename = "openai-chat")]
    OpenAiChat,
    /// Anthropic Messages streaming protocol.
    #[serde(rename = "anthropic-messages")]
    AnthropicMessages,
}

/// Top-level unified `config.toml` file (`snake_case`, strict unknown-field rejection).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigFile {
    /// Optional schema version (defaults to `1`).
    #[serde(default = "default_config_version")]
    pub version: u32,
    /// Optional default model identifier in `<provider>/<model>` format.
    #[serde(default)]
    pub model: Option<String>,
    /// Optional default reasoning effort (`low`, `medium`, or `high`).
    #[serde(default)]
    pub reasoning: Option<ReasoningEffort>,
    /// Named model providers (`[providers.<name>]`).
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderEntryConfig>,
    /// Low-frequency runtime execution defaults (`[defaults]`).
    #[serde(default)]
    pub defaults: DefaultsConfig,
    /// Permission mode and declarative rules (`[permissions]` / `[[permissions.rules]]`).
    #[serde(default)]
    pub permissions: PermissionsSection,
    /// OS sandbox mode and workspace-write configuration (`[sandbox]`).
    #[serde(default)]
    pub sandbox: SandboxConfig,
    /// Unified MCP server connection and trust/tool policy map (`[mcp_servers.<name>]`).
    #[serde(default)]
    pub mcp_servers: BTreeMap<String, McpEntryConfig>,
    /// Daemon listener, authentication, root allowlist, and idle unload settings (`[server]`).
    ///
    /// Only allowed in host-level (`UserGlobal` / `--config`) files; rejected in project configs.
    #[serde(default)]
    pub server: Option<ServerSectionConfig>,
}

impl Default for ConfigFile {
    fn default() -> Self {
        Self {
            version: SUPPORTED_CONFIG_VERSION,
            model: None,
            reasoning: None,
            providers: BTreeMap::new(),
            defaults: DefaultsConfig::default(),
            permissions: PermissionsSection::default(),
            sandbox: SandboxConfig::default(),
            mcp_servers: BTreeMap::new(),
            server: None,
        }
    }
}

impl ConfigFile {
    /// Reads and strictly deserializes a `config.toml` file from disk.
    ///
    /// # Errors
    /// Returns [`ConfigError::Io`] on filesystem error, [`ConfigError::Parse`] when TOML is
    /// malformed or contains unknown fields, or [`ConfigError::UnsupportedVersion`] when `version`
    /// is unsupported.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let path = path.as_ref();
        let raw = fs::read_to_string(path).map_err(|source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let parsed: Self = toml::from_str(&raw).map_err(|source| ConfigError::Parse {
            path: path.to_path_buf(),
            source,
        })?;
        if parsed.version != SUPPORTED_CONFIG_VERSION {
            return Err(ConfigError::UnsupportedVersion {
                path: path.to_path_buf(),
                found: parsed.version,
                expected: SUPPORTED_CONFIG_VERSION,
            });
        }
        Ok(parsed)
    }

    /// Projects the policy-relevant sections of this file into an `rpi-policy` [`PolicyFile`].
    #[must_use]
    pub fn to_policy_file(&self) -> PolicyFile {
        let mcp_servers = self
            .mcp_servers
            .iter()
            .map(|(name, entry)| {
                (
                    name.clone(),
                    PolicyMcpConfig {
                        enabled: entry.enabled,
                        trust: entry.trust.unwrap_or(ServerTrust::Untrusted),
                        allowed_tools: entry.allowed_tools.clone().unwrap_or_default(),
                        denied_tools: entry.denied_tools.clone().unwrap_or_default(),
                    },
                )
            })
            .collect();
        PolicyFile {
            version: self.version,
            permissions: self.permissions.clone(),
            sandbox: self.sandbox.clone(),
            mcp_servers,
        }
    }
}

/// One `[providers.<name>]` entry defining an upstream endpoint, credentials, and model list.
#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderEntryConfig {
    /// Wire API adapter (`"openai-chat"` or `"anthropic-messages"`).
    #[serde(default)]
    pub api: Option<ProviderApi>,
    /// Upstream provider base URL.
    #[serde(default)]
    pub base_url: Option<String>,
    /// Optional API key (supports `${ENV_VAR}` placeholder expansion; redacted in [`fmt::Debug`]).
    #[serde(default)]
    pub api_key: Option<String>,
    /// Upstream model identifiers exposed by this provider (registered as `<provider>/<model>`).
    #[serde(default)]
    pub models: Vec<String>,
    /// Optional default maximum output tokens per step (defaults to `8192`).
    #[serde(default)]
    pub max_tokens: Option<u32>,
    /// Optional informational context window size in tokens.
    #[serde(default)]
    pub context_window: Option<u32>,
    /// Whether models on this provider accept image inputs (defaults to `false`).
    #[serde(default)]
    pub image_input: Option<bool>,
    /// Additional HTTP request headers (values support `${ENV_VAR}`; redacted in [`fmt::Debug`]).
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

impl fmt::Debug for ProviderEntryConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderEntryConfig")
            .field("api", &self.api)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "[redacted]"))
            .field("models", &self.models)
            .field("max_tokens", &self.max_tokens)
            .field("context_window", &self.context_window)
            .field("image_input", &self.image_input)
            .field("headers", &self.headers.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// Low-frequency runtime execution defaults inside `[defaults]`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DefaultsConfig {
    /// Default per-run `max_steps` budget.
    #[serde(default)]
    pub max_steps: Option<usize>,
    /// Default per-step transient model retry count.
    #[serde(default)]
    pub model_retries: Option<usize>,
    /// Default shell command timeout in seconds.
    #[serde(default)]
    pub bash_timeout_seconds: Option<u64>,
    /// Optional ordered list of enabled built-in tool names (`read`, `edit`, `write`, `bash`, `grep`, `find`, `ls`).
    #[serde(default)]
    pub builtin_tools: Option<Vec<String>>,
    /// Optional conservative context byte budget.
    #[serde(default)]
    pub context_budget: Option<usize>,
    /// Whether automatic compaction is enabled by default (requires `context_budget`).
    #[serde(default)]
    pub auto_compact: Option<bool>,
    /// Additional directories containing skill subdirectories with `SKILL.md` files.
    #[serde(default)]
    pub skill_directories: Vec<PathBuf>,
}

/// Unified `[mcp_servers.<name>]` entry combining stdio connection and trust/tool policy settings.
#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpEntryConfig {
    /// Whether this MCP server is enabled (defaults to `true`; `false` disables an inherited server).
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Executable path or name resolved on `PATH`.
    #[serde(default)]
    pub command: Option<String>,
    /// Arguments passed directly to the executable without a shell.
    #[serde(default)]
    pub args: Option<Vec<String>>,
    /// Optional working directory (relative paths resolve against the host cwd).
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    /// Additional environment variables passed to the MCP process (values support `${ENV_VAR}`).
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Optional per-request timeout in seconds.
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
    /// Configured trust level for this MCP server (defaults to [`ServerTrust::Untrusted`]).
    #[serde(default)]
    pub trust: Option<ServerTrust>,
    /// Optional list of explicitly allowed tool patterns.
    #[serde(default)]
    pub allowed_tools: Option<Vec<String>>,
    /// Optional list of explicitly denied tool patterns.
    #[serde(default)]
    pub denied_tools: Option<Vec<String>>,
}

impl fmt::Debug for McpEntryConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpEntryConfig")
            .field("enabled", &self.enabled)
            .field("command", &self.command)
            .field("args_count", &self.args.as_ref().map(Vec::len))
            .field("cwd", &self.cwd)
            .field("env_keys", &self.env.keys().collect::<Vec<_>>())
            .field("timeout_seconds", &self.timeout_seconds)
            .field("trust", &self.trust)
            .field("allowed_tools", &self.allowed_tools)
            .field("denied_tools", &self.denied_tools)
            .finish()
    }
}

/// HTTP/Unix listener, authentication, and idle lifecycle section inside `[server]`.
#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerSectionConfig {
    /// Listener address (`host:port` or `unix:///path/to/socket`).
    #[serde(default)]
    pub listen: Option<String>,
    /// Optional bearer token (supports `${ENV_VAR}` expansion; redacted in [`fmt::Debug`]).
    #[serde(default)]
    pub token: Option<String>,
    /// Allowed workspace root directories; empty means unrestricted.
    #[serde(default)]
    pub allowed_roots: Option<Vec<PathBuf>>,
    /// Explicit allowlist of permitted browser `Origin` headers.
    #[serde(default)]
    pub allowed_origins: Option<Vec<String>>,
    /// Whether clients are permitted to request `full_access` mode.
    #[serde(default)]
    pub allow_full_access: Option<bool>,
    /// Idle session auto-unload timeout in seconds (`None` disables).
    #[serde(default)]
    pub idle_unload_seconds: Option<u64>,
    /// Persisted session log directory override (supports `~/`; relative paths resolve against `$RPI_HOME`).
    #[serde(default)]
    pub session_dir: Option<PathBuf>,
}

impl fmt::Debug for ServerSectionConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerSectionConfig")
            .field("listen", &self.listen)
            .field("token", &self.token.as_ref().map(|_| "[redacted]"))
            .field("allowed_roots", &self.allowed_roots)
            .field("allowed_origins", &self.allowed_origins)
            .field("allow_full_access", &self.allow_full_access)
            .field("idle_unload_seconds", &self.idle_unload_seconds)
            .field("session_dir", &self.session_dir)
            .finish()
    }
}

/// Sanitized, secret-free view of the merged configuration for `rpi config` and diagnostics.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RedactedConfigView {
    /// Configuration files actually loaded, ordered from lowest to highest precedence.
    pub loaded_files: Vec<String>,
    /// Repository-shared config files skipped because the workspace is untrusted.
    pub skipped_untrusted: Vec<String>,
    /// Effective workspace trust state.
    pub workspace_trust: String,
    /// Selected default model (`<provider>/<model>`), if any.
    pub default_model: Option<String>,
    /// Effective reasoning effort, if configured.
    pub reasoning: Option<ReasoningEffort>,
    /// Configured providers (credentials redacted).
    pub providers: BTreeMap<String, RedactedProviderView>,
    /// Effective permission mode.
    pub permission_mode: String,
    /// Effective sandbox mode.
    pub sandbox_mode: String,
    /// Number of compiled policy rules across active tiers.
    pub rule_count: usize,
    /// Configured MCP servers (environment values redacted).
    pub mcp_servers: BTreeMap<String, RedactedMcpView>,
    /// Effective server listen address.
    pub server_listen: String,
    /// Whether a server bearer token is configured.
    pub server_token_configured: bool,
    /// Whether `full_access` mode is allowed by server policy.
    pub allow_full_access: bool,
    /// Resolved session log directory (`[server].session_dir` or `$RPI_HOME/sessions`), if resolvable.
    pub session_dir: Option<String>,
}

/// Sanitized provider entry inside [`RedactedConfigView`].
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RedactedProviderView {
    /// Wire API adapter.
    pub api: Option<ProviderApi>,
    /// Upstream base URL.
    pub base_url: Option<String>,
    /// Whether an API key is configured (never reveals value).
    pub has_api_key: bool,
    /// Configured model identifiers under this provider.
    pub models: Vec<String>,
    /// Maximum output tokens per step.
    pub max_tokens: u32,
    /// Configured custom HTTP header names (never reveals values).
    pub header_names: Vec<String>,
}

/// Sanitized MCP entry inside [`RedactedConfigView`].
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RedactedMcpView {
    /// Whether the server is enabled.
    pub enabled: bool,
    /// Configured command executable.
    pub command: Option<String>,
    /// Number of arguments configured.
    pub args_count: usize,
    /// Configured trust level.
    pub trust: ServerTrust,
    /// Configured environment variable names (never reveals values).
    pub env_keys: Vec<String>,
}

/// Merges a higher-precedence `overlay` [`ConfigFile`] onto `base`.
pub(crate) fn merge_config_file(base: &mut ConfigFile, overlay: ConfigFile) {
    if overlay.model.is_some() {
        base.model = overlay.model;
    }
    if overlay.reasoning.is_some() {
        base.reasoning = overlay.reasoning;
    }
    for (name, incoming) in overlay.providers {
        let target = base.providers.entry(name).or_default();
        if incoming.api.is_some() {
            target.api = incoming.api;
        }
        if incoming.base_url.is_some() {
            target.base_url = incoming.base_url;
        }
        if incoming.api_key.is_some() {
            target.api_key = incoming.api_key;
        }
        if !incoming.models.is_empty() {
            target.models = incoming.models;
        }
        if incoming.max_tokens.is_some() {
            target.max_tokens = incoming.max_tokens;
        }
        if incoming.context_window.is_some() {
            target.context_window = incoming.context_window;
        }
        if incoming.image_input.is_some() {
            target.image_input = incoming.image_input;
        }
        for (k, v) in incoming.headers {
            target.headers.insert(k, v);
        }
    }
    if overlay.defaults.max_steps.is_some() {
        base.defaults.max_steps = overlay.defaults.max_steps;
    }
    if overlay.defaults.model_retries.is_some() {
        base.defaults.model_retries = overlay.defaults.model_retries;
    }
    if overlay.defaults.bash_timeout_seconds.is_some() {
        base.defaults.bash_timeout_seconds = overlay.defaults.bash_timeout_seconds;
    }
    if overlay.defaults.builtin_tools.is_some() {
        base.defaults.builtin_tools = overlay.defaults.builtin_tools;
    }
    if overlay.defaults.context_budget.is_some() {
        base.defaults.context_budget = overlay.defaults.context_budget;
    }
    if overlay.defaults.auto_compact.is_some() {
        base.defaults.auto_compact = overlay.defaults.auto_compact;
    }
    for dir in overlay.defaults.skill_directories {
        if !base.defaults.skill_directories.contains(&dir) {
            base.defaults.skill_directories.push(dir);
        }
    }
    if overlay.permissions.mode.is_some() {
        base.permissions.mode = overlay.permissions.mode;
    }
    base.permissions.rules.extend(overlay.permissions.rules);
    if overlay.sandbox.mode.is_some() {
        base.sandbox.mode = overlay.sandbox.mode;
    }
    if overlay.sandbox.workspace_write.is_some() {
        base.sandbox.workspace_write = overlay.sandbox.workspace_write;
    }
    for (name, incoming) in overlay.mcp_servers {
        let target = base.mcp_servers.entry(name).or_default();
        if incoming.enabled.is_some() {
            target.enabled = incoming.enabled;
        }
        if incoming.command.is_some() {
            target.command = incoming.command;
        }
        if incoming.args.is_some() {
            target.args = incoming.args;
        }
        if incoming.cwd.is_some() {
            target.cwd = incoming.cwd;
        }
        for (k, v) in incoming.env {
            target.env.insert(k, v);
        }
        if incoming.timeout_seconds.is_some() {
            target.timeout_seconds = incoming.timeout_seconds;
        }
        if incoming.trust.is_some() {
            target.trust = incoming.trust;
        }
        if incoming.allowed_tools.is_some() {
            target.allowed_tools = incoming.allowed_tools;
        }
        if incoming.denied_tools.is_some() {
            target.denied_tools = incoming.denied_tools;
        }
    }
    if let Some(incoming_server) = overlay.server {
        let target = base.server.get_or_insert_with(ServerSectionConfig::default);
        if incoming_server.listen.is_some() {
            target.listen = incoming_server.listen;
        }
        if incoming_server.token.is_some() {
            target.token = incoming_server.token;
        }
        if incoming_server.allowed_roots.is_some() {
            target.allowed_roots = incoming_server.allowed_roots;
        }
        if incoming_server.allowed_origins.is_some() {
            target.allowed_origins = incoming_server.allowed_origins;
        }
        if incoming_server.allow_full_access.is_some() {
            target.allow_full_access = incoming_server.allow_full_access;
        }
        if incoming_server.idle_unload_seconds.is_some() {
            target.idle_unload_seconds = incoming_server.idle_unload_seconds;
        }
        if incoming_server.session_dir.is_some() {
            target.session_dir = incoming_server.session_dir;
        }
    }
}

/// Expands `${ENV_VAR}` placeholders in a secret configuration string using process env vars.
///
/// Placeholder names may contain only ASCII letters, digits, and `_`. Any referenced variable
/// that is unset or empty returns [`ConfigError::MissingEnvVar`].
///
/// # Errors
/// Returns [`ConfigError::MissingEnvVar`] if a referenced variable is unset or empty, or
/// [`ConfigError::Invalid`] if a `${...}` placeholder is malformed.
pub fn expand_env_vars(raw: &str, field: &str) -> Result<String, ConfigError> {
    expand_env_vars_with(raw, field, |key| std::env::var(key).ok())
}

/// Deterministic variant of [`expand_env_vars`] accepting an explicit environment lookup closure.
///
/// # Errors
/// Returns [`ConfigError::MissingEnvVar`] if a referenced variable is unset or empty, or
/// [`ConfigError::Invalid`] if a `${...}` placeholder is malformed.
pub fn expand_env_vars_with(
    raw: &str,
    field: &str,
    env: impl Fn(&str) -> Option<String>,
) -> Result<String, ConfigError> {
    let mut output = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find("${") {
        output.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find('}') else {
            return Err(ConfigError::Invalid(format!(
                "unclosed `${{...}}` placeholder in `{field}`"
            )));
        };
        let var_name = &after_open[..end];
        if var_name.is_empty()
            || !var_name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(ConfigError::Invalid(format!(
                "invalid environment variable name `{var_name}` in `{field}`"
            )));
        }
        let value =
            env(var_name)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| ConfigError::MissingEnvVar {
                    var: var_name.to_owned(),
                    field: field.to_owned(),
                })?;
        output.push_str(&value);
        rest = &after_open[end + 1..];
    }
    output.push_str(rest);
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn expand_env_vars_handles_full_embedded_missing_empty_and_malformed() {
        let vars: HashMap<&str, &str> = HashMap::from([
            ("API_KEY", "sk-secret-123"),
            ("EMPTY_VAR", ""),
            ("SUFFIX", "tail"),
        ]);
        let lookup = |k: &str| vars.get(k).map(|v| (*v).to_owned());

        assert_eq!(
            expand_env_vars_with("${API_KEY}", "providers.anthropic.api_key", lookup).unwrap(),
            "sk-secret-123"
        );
        assert_eq!(
            expand_env_vars_with("prefix-${API_KEY}-${SUFFIX}", "server.token", lookup).unwrap(),
            "prefix-sk-secret-123-tail"
        );
        assert_eq!(
            expand_env_vars_with("literal-key", "providers.anthropic.api_key", lookup).unwrap(),
            "literal-key"
        );

        let missing = expand_env_vars_with("${MISSING_KEY}", "providers.anthropic.api_key", lookup)
            .unwrap_err();
        assert!(matches!(
            missing,
            ConfigError::MissingEnvVar { ref var, ref field }
                if var == "MISSING_KEY" && field == "providers.anthropic.api_key"
        ));

        let empty = expand_env_vars_with("${EMPTY_VAR}", "server.token", lookup).unwrap_err();
        assert!(matches!(
            empty,
            ConfigError::MissingEnvVar { ref var, ref field }
                if var == "EMPTY_VAR" && field == "server.token"
        ));

        let unclosed = expand_env_vars_with("${API_KEY", "server.token", lookup).unwrap_err();
        assert!(matches!(unclosed, ConfigError::Invalid(_)));

        let bad_name = expand_env_vars_with("${BAD-NAME}", "server.token", lookup).unwrap_err();
        assert!(matches!(bad_name, ConfigError::Invalid(_)));
    }
}
