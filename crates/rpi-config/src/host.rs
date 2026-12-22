//! Host-level `config.toml` schema and `cwd`-independent [`HostConfig`] loader.

use crate::{
    context::{ContextSectionConfig, ResolvedContextConfig, merge_context_section},
    env::{canonicalize_best_effort, expand_tilde},
    error::ConfigError,
    paths::{RpiHome, resolve_home_dir},
    store::WorkspaceStore,
    workspace::{
        RedactedConfigView, RedactedMcpView, RedactedProviderView, ResolvedWorkspaceConfig,
        SessionDefaultsLayer, WorkspaceConfig,
    },
};
use rpi_policy::{
    CliPolicyArgs, ConfigTier, McpServerConfig as PolicyMcpConfig, PermissionMode,
    PermissionsSection, PolicyFile, PolicyLayer, RuleConfig, SUPPORTED_POLICY_VERSION,
    SandboxConfig, ServerTrust, WorkspaceTrust,
};
use rpi_protocol::ReasoningEffort;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fmt, fs,
    path::{Path, PathBuf},
};

/// Schema version supported by `rpi` `config.toml` and `workspaces.toml` files.
pub const SUPPORTED_CONFIG_VERSION: u32 = SUPPORTED_POLICY_VERSION;

/// Default maximum output tokens per model step when omitted by a provider entry.
pub const DEFAULT_MAX_TOKENS: u64 = 8192;

/// Default loopback TCP listen address surfaced in diagnostics when `[server].listen` is unset.
pub const DEFAULT_LISTEN_ADDR: &str = "127.0.0.1:4096";

/// Default maximum number of concurrently loaded sessions before LRU eviction triggers.
pub const DEFAULT_MAX_LOADED_SESSIONS: usize = 32;

/// Default TTL in seconds before an unsubscribed `Draft` session is automatically dropped.
pub const DEFAULT_DRAFT_TTL_SECONDS: u64 = 60;

/// Default session retention window in days used by `rpi session gc`.
pub const DEFAULT_RETENTION_DAYS: u64 = 90;

/// Default soft disk budget in MiB used as guidance for `rpi session gc`.
pub const DEFAULT_MAX_DISK_MB: u64 = 2048;

pub(crate) const fn default_config_version() -> u32 {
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

/// Host-level `$RPI_HOME/config.toml` (and `-c/--config`) schema (`snake_case`, strict fields).
///
/// Host configuration owns machine/daemon infrastructure (`[providers]`, `[server]`, full
/// `[mcp_servers]` launch definitions) as well as global defaults and baseline policies.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostConfigFile {
    /// Optional schema version (defaults to `1`).
    #[serde(default = "default_config_version")]
    pub version: u32,
    /// Optional global default model identifier in `<provider>/<model>` format.
    #[serde(default)]
    pub model: Option<String>,
    /// Optional global default reasoning effort (`low`, `medium`, or `high`).
    #[serde(default)]
    pub reasoning: Option<ReasoningEffort>,
    /// Named model providers (`[providers.<name>]`). Host-only.
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderEntryConfig>,
    /// Low-frequency runtime execution defaults (`[defaults]`).
    #[serde(default)]
    pub defaults: DefaultsConfig,
    /// Context window governance, prompt caching, truncation, pruning, and compaction (`[context]`).
    #[serde(default)]
    pub context: ContextSectionConfig,
    /// Global permission mode and declarative rules (`[permissions]` / `[[permissions.rules]]`).
    #[serde(default)]
    pub permissions: PermissionsSection,
    /// Global OS sandbox mode and workspace-write configuration (`[sandbox]`).
    #[serde(default)]
    pub sandbox: SandboxConfig,
    /// Host MCP server launch definitions and default trust/tool policy (`[mcp_servers.<name>]`).
    #[serde(default)]
    pub mcp_servers: BTreeMap<String, HostMcpConfig>,
    /// Daemon listener, authentication, root allowlist, and idle unload settings (`[server]`).
    #[serde(default)]
    pub server: Option<ServerSectionConfig>,
    /// Session persistence, Draft materialization, LRU eviction, and GC defaults (`[sessions]`).
    #[serde(default)]
    pub sessions: SessionsSectionConfig,
}

impl Default for HostConfigFile {
    fn default() -> Self {
        Self {
            version: SUPPORTED_CONFIG_VERSION,
            model: None,
            reasoning: None,
            providers: BTreeMap::new(),
            defaults: DefaultsConfig::default(),
            context: ContextSectionConfig::default(),
            permissions: PermissionsSection::default(),
            sandbox: SandboxConfig::default(),
            mcp_servers: BTreeMap::new(),
            server: None,
            sessions: SessionsSectionConfig::default(),
        }
    }
}

impl HostConfigFile {
    /// Reads and strictly deserializes a host `config.toml` file from disk.
    ///
    /// # Errors
    /// Returns [`ConfigError::Io`] on filesystem error, [`ConfigError::Parse`] when TOML is
    /// malformed or contains unknown fields, [`ConfigError::UnsupportedVersion`] when `version`
    /// is unsupported, or [`ConfigError::Validation`] when `[context]` bounds are out of range.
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
        parsed.context.validate(path)?;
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
    pub max_tokens: Option<u64>,
    /// Optional context window size in tokens.
    #[serde(default)]
    pub context_window: Option<u64>,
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

/// Session runtime execution defaults shared by `[defaults]` in host and project configs.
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
    /// Additional directories containing skill subdirectories with `SKILL.md` files.
    #[serde(default)]
    pub skill_directories: Vec<PathBuf>,
}

/// Host `[mcp_servers.<name>]` entry combining stdio launch parameters and default trust/tool policy.
#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostMcpConfig {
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

impl fmt::Debug for HostMcpConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostMcpConfig")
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

/// Session storage, lazy Draft materialization, LRU eviction, and GC defaults (`[sessions]`).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionsSectionConfig {
    /// Whether newly created sessions default to lazy-materialized `Draft` mode (default `true`).
    #[serde(default)]
    pub lazy_materialize: Option<bool>,
    /// Whether LLM-assisted automatic title generation is enabled (default `false`; uses fallback truncation).
    #[serde(default)]
    pub auto_title: Option<bool>,
    /// Optional lightweight model profile ID for automatic title generation.
    #[serde(default)]
    pub auto_title_model: Option<String>,
    /// Maximum concurrently loaded sessions before LRU eviction of idle unsubscribed sessions (default `32`).
    #[serde(default)]
    pub max_loaded_sessions: Option<usize>,
    /// Seconds before an unsubscribed `Draft` session is dropped without touching disk (default `60`).
    #[serde(default)]
    pub draft_ttl_seconds: Option<u64>,
    /// Default retention window in days for `rpi session gc` (default `90`).
    #[serde(default)]
    pub retention_days: Option<u64>,
    /// Soft disk budget in MiB for `rpi session gc` (default `2048`).
    #[serde(default)]
    pub max_disk_mb: Option<u64>,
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

/// Loaded, `cwd`-independent host configuration shared by both embedded and daemon `ServerHost`.
///
/// Merges `$RPI_HOME/config.toml` (`UserGlobal`) with an optional explicit `-c/--config` or
/// `$RPI_CONFIG` overlay (`RuntimeCli`) while keeping `${ENV_VAR}` placeholders unexpanded.
#[derive(Debug, Clone)]
pub struct HostConfig {
    /// Merged host configuration (`UserGlobal` overlaid by optional explicit `--config`).
    pub merged: HostConfigFile,
    /// Host configuration files actually loaded, ordered lowest-to-highest precedence.
    pub loaded_files: Vec<PathBuf>,
    /// Policy layer from `$RPI_HOME/config.toml`, if present.
    pub user_global_layer: Option<PolicyLayer>,
    /// Policy layer from explicit `-c/--config` or `$RPI_CONFIG`, if present.
    pub explicit_layer: Option<PolicyLayer>,
    /// Resolved `$RPI_HOME` layout, if discoverable or injected.
    pub rpi_home: Option<RpiHome>,
    /// Resolved user `$HOME` directory for `~/` expansion.
    pub home_dir: Option<PathBuf>,
    /// Global baseline instruction files (`$RPI_HOME/AGENTS.md`).
    pub global_instruction_files: Vec<PathBuf>,
    /// Global baseline skill directories (`~/.agents/skills`, `$RPI_HOME/skills`).
    pub global_skill_directories: Vec<PathBuf>,
    pub(crate) user_global_defaults: SessionDefaultsLayer,
    pub(crate) explicit_defaults: Option<SessionDefaultsLayer>,
}

impl HostConfig {
    /// Discovers `$RPI_HOME/config.toml` and optional `-c/--config` (or `$RPI_CONFIG`) and loads them.
    ///
    /// Never reads workspace `.rpi/config.toml` or inspects `cwd`.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if an explicitly specified config file is missing or any existing
    /// host config fails parsing/version validation.
    pub fn discover_and_load(explicit: Option<&Path>) -> Result<Self, ConfigError> {
        let explicit_path = explicit.map(Path::to_path_buf).or_else(|| {
            std::env::var("RPI_CONFIG")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .map(PathBuf::from)
        });
        let rpi_home = RpiHome::discover();
        let mut loaded = Self::load(rpi_home.as_ref(), explicit_path.as_deref())?;
        if loaded.home_dir.is_none() {
            loaded.home_dir = resolve_home_dir();
        }
        Ok(loaded)
    }

    /// Loads host configuration from explicit [`RpiHome`] and optional `-c/--config` path without
    /// reading process environment variables.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if `explicit` does not exist or any loaded TOML file is invalid.
    pub fn load(rpi_home: Option<&RpiHome>, explicit: Option<&Path>) -> Result<Self, ConfigError> {
        let mut merged = HostConfigFile::default();
        let mut loaded_files = Vec::new();
        let mut user_global_layer = None;
        let mut explicit_layer = None;
        let mut user_global_defaults = SessionDefaultsLayer::default();
        let mut explicit_defaults = None;

        let home_dir = rpi_home.and_then(|h| h.home_dir().map(Path::to_path_buf));
        let user_global_path = rpi_home.map(RpiHome::config_file);

        // Avoid double-loading when `--config` explicitly points to `$RPI_HOME/config.toml`.
        let explicit_aliases_global = match (user_global_path.as_deref(), explicit) {
            (Some(global), Some(exp)) => {
                canonicalize_best_effort(global) == canonicalize_best_effort(exp)
            }
            _ => false,
        };

        // 1. UserGlobal (`$RPI_HOME/config.toml`)
        if let Some(path) = user_global_path.as_deref()
            && !explicit_aliases_global
            && path.exists()
        {
            let file = HostConfigFile::load(path)?;
            let base_dir = rpi_home.map(RpiHome::root);
            user_global_defaults = SessionDefaultsLayer::from_host_file(
                &file,
                Some(path.to_path_buf()),
                base_dir,
                home_dir.as_deref(),
            );
            user_global_layer = Some(PolicyLayer {
                tier: ConfigTier::UserGlobal,
                source: path.to_path_buf(),
                file: file.to_policy_file(),
            });
            merge_host_config(&mut merged, file);
            loaded_files.push(path.to_path_buf());
        }

        // 2. Explicit `-c/--config` or `$RPI_CONFIG` overlay (must exist when specified)
        if let Some(path) = explicit {
            let file = HostConfigFile::load(path)?;
            let base_dir = path.parent().or_else(|| rpi_home.map(RpiHome::root));
            explicit_defaults = Some(SessionDefaultsLayer::from_host_file(
                &file,
                Some(path.to_path_buf()),
                base_dir,
                home_dir.as_deref(),
            ));
            explicit_layer = Some(PolicyLayer {
                tier: ConfigTier::RuntimeCli,
                source: path.to_path_buf(),
                file: file.to_policy_file(),
            });
            merge_host_config(&mut merged, file);
            loaded_files.push(path.to_path_buf());
        }

        if let Some(last_loaded) = loaded_files.last() {
            let mut resolved_ctx = ResolvedContextConfig::default();
            resolved_ctx.apply_layer(&merged.context);
            resolved_ctx.validate(last_loaded)?;
        }

        let global_instruction_files = rpi_home
            .map(RpiHome::global_instruction_files)
            .unwrap_or_default();
        let global_skill_directories = rpi_home
            .map(RpiHome::global_skill_directories)
            .unwrap_or_default();

        Ok(Self {
            merged,
            loaded_files,
            user_global_layer,
            explicit_layer,
            rpi_home: rpi_home.cloned(),
            home_dir,
            global_instruction_files,
            global_skill_directories,
            user_global_defaults,
            explicit_defaults,
        })
    }

    /// Returns the ordered host-level policy layers (`UserGlobal` then optional `RuntimeCli`).
    #[must_use]
    pub fn host_policy_layers(&self) -> Vec<PolicyLayer> {
        let mut layers = Vec::with_capacity(2);
        if let Some(layer) = &self.user_global_layer {
            layers.push(layer.clone());
        }
        if let Some(layer) = &self.explicit_layer {
            layers.push(layer.clone());
        }
        layers
    }

    /// Returns the effective host baseline permission mode (`UserGlobal` overridden by `--config`).
    #[must_use]
    pub fn host_permission_mode(&self) -> PermissionMode {
        self.merged.permissions.mode.unwrap_or(PermissionMode::Auto)
    }

    /// Returns all host-level policy rules (`UserGlobal` + optional `--config`).
    #[must_use]
    pub fn host_rules(&self) -> Vec<RuleConfig> {
        self.merged.permissions.rules.clone()
    }

    /// Returns the effective host-level [`ResolvedContextConfig`] (`UserGlobal` overlaid by `--config`).
    #[must_use]
    pub fn resolved_context(&self) -> ResolvedContextConfig {
        let mut resolved = ResolvedContextConfig::default();
        resolved.apply_layer(&self.merged.context);
        resolved
    }

    /// Resolves host-configured `defaults.skill_directories` (expanding `~/` and resolving
    /// relative paths against `$RPI_HOME`).
    #[must_use]
    pub fn resolved_host_skill_directories(&self) -> Vec<PathBuf> {
        let mut dirs = self.user_global_defaults.skill_directories.clone();
        if let Some(explicit) = &self.explicit_defaults {
            for dir in &explicit.skill_directories {
                if !dirs.contains(dir) {
                    dirs.push(dir.clone());
                }
            }
        }
        dirs
    }

    /// Resolves the effective persisted session log directory following strict precedence:
    ///
    /// 1. Explicit runtime/CLI override (`--session-dir`)
    /// 2. Host-level `[server].session_dir` (expands leading `~/`; relative paths resolve
    ///    against `$RPI_HOME` when available so behavior is independent of invocation `cwd`)
    /// 3. Default `$RPI_HOME/sessions`
    ///
    /// Returns `None` when none of the above can be resolved (fail-closed; never falls back to
    /// `<cwd>/.rpi/sessions`).
    #[must_use]
    pub fn resolve_session_dir(&self, explicit_override: Option<&Path>) -> Option<PathBuf> {
        if let Some(dir) = explicit_override {
            return Some(expand_tilde(dir, self.home_dir.as_deref()));
        }
        if let Some(configured) = self
            .merged
            .server
            .as_ref()
            .and_then(|s| s.session_dir.as_deref())
        {
            let expanded = expand_tilde(configured, self.home_dir.as_deref());
            if expanded.is_relative()
                && let Some(rpi_home) = self.rpi_home.as_ref()
            {
                return Some(rpi_home.root().join(expanded));
            }
            return Some(expanded);
        }
        self.rpi_home.as_ref().map(RpiHome::sessions_dir)
    }

    /// Extracts a long-lived [`WorkspaceConfig`] for per-session workspace resolution, trust
    /// updates, and approval rule persistence inside the control plane.
    #[must_use]
    pub fn to_workspace_config(
        &self,
        workspace_store_override: Option<PathBuf>,
    ) -> WorkspaceConfig {
        let workspace_store = workspace_store_override
            .map(WorkspaceStore::with_path)
            .or_else(|| self.rpi_home.as_ref().map(WorkspaceStore::from_home));
        WorkspaceConfig::new(
            self.user_global_layer.clone(),
            self.explicit_layer.clone(),
            self.user_global_defaults.clone(),
            self.explicit_defaults.clone(),
            workspace_store,
            self.rpi_home.clone(),
            self.home_dir.clone(),
        )
    }

    /// Resolves the effective workspace configuration for `cwd` under `trust` and `cli_policy`.
    ///
    /// Uses the exact same resolution path as [`WorkspaceConfig::resolve`] inside `ServerCore`.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if trusted project config, workspace state, or policy compilation
    /// fails.
    pub fn resolve_workspace(
        &self,
        cwd: &Path,
        trust: WorkspaceTrust,
        cli_policy: &CliPolicyArgs,
    ) -> Result<ResolvedWorkspaceConfig, ConfigError> {
        self.to_workspace_config(None)
            .resolve(cwd, trust, cli_policy)
    }

    /// Builds a secret-free diagnostic summary combining this [`HostConfig`] with a resolved
    /// workspace view (`rpi doctor`).
    #[must_use]
    pub fn redacted_view(&self, workspace: &ResolvedWorkspaceConfig) -> RedactedConfigView {
        let providers = self
            .merged
            .providers
            .iter()
            .map(|(name, cfg)| {
                (
                    name.clone(),
                    RedactedProviderView {
                        api: cfg.api,
                        base_url: cfg.base_url.clone(),
                        has_api_key: cfg.api_key.as_ref().is_some_and(|k| !k.is_empty()),
                        models: cfg.models.clone(),
                        max_tokens: cfg.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
                        header_names: cfg.headers.keys().cloned().collect(),
                    },
                )
            })
            .collect();

        // Merge host MCP declarations with effective policy state from the workspace snapshot.
        // Note: `PolicySnapshot::from_layers` removes disabled servers from `snapshot.mcp_servers`.
        let mut mcp_servers = BTreeMap::new();
        for (name, cfg) in &self.merged.mcp_servers {
            let policy = workspace.snapshot.mcp_servers.get(name);
            mcp_servers.insert(
                name.clone(),
                RedactedMcpView {
                    enabled: policy.is_some(),
                    command: cfg.command.clone(),
                    args_count: cfg.args.as_ref().map_or(0, Vec::len),
                    trust: policy
                        .map(|p| p.trust)
                        .or(cfg.trust)
                        .unwrap_or(ServerTrust::Untrusted),
                    env_keys: cfg.env.keys().cloned().collect(),
                },
            );
        }
        for (name, policy) in &workspace.snapshot.mcp_servers {
            mcp_servers
                .entry(name.clone())
                .or_insert_with(|| RedactedMcpView {
                    enabled: policy.enabled.unwrap_or(true),
                    command: None,
                    args_count: 0,
                    trust: policy.trust,
                    env_keys: Vec::new(),
                });
        }

        let server = self.merged.server.as_ref();
        RedactedConfigView {
            loaded_files: workspace
                .loaded_files
                .iter()
                .map(|p| p.display().to_string())
                .collect(),
            skipped_untrusted: workspace
                .skipped_untrusted
                .iter()
                .map(|p| p.display().to_string())
                .collect(),
            workspace_trust: match workspace.workspace_trust {
                WorkspaceTrust::Trusted => "trusted".into(),
                WorkspaceTrust::Untrusted => "untrusted".into(),
            },
            default_model: workspace.session_defaults.model.clone(),
            reasoning: workspace.session_defaults.reasoning,
            context: workspace.context.clone(),
            providers,
            permission_mode: workspace.snapshot.default_mode.to_string(),
            sandbox_mode: workspace.snapshot.default_sandbox.to_string(),
            rule_count: workspace.snapshot.rules.len(),
            mcp_servers,
            server_listen: server
                .and_then(|s| s.listen.clone())
                .unwrap_or_else(|| DEFAULT_LISTEN_ADDR.to_owned()),
            server_token_configured: server.and_then(|s| s.token.as_ref()).is_some(),
            allow_full_access: server.and_then(|s| s.allow_full_access).unwrap_or(false),
            session_dir: self
                .resolve_session_dir(None)
                .map(|p| p.display().to_string()),
            warnings: workspace.warnings.clone(),
        }
    }
}

pub(crate) fn merge_defaults(base: &mut DefaultsConfig, overlay: DefaultsConfig) {
    if overlay.max_steps.is_some() {
        base.max_steps = overlay.max_steps;
    }
    if overlay.model_retries.is_some() {
        base.model_retries = overlay.model_retries;
    }
    if overlay.bash_timeout_seconds.is_some() {
        base.bash_timeout_seconds = overlay.bash_timeout_seconds;
    }
    if overlay.builtin_tools.is_some() {
        base.builtin_tools = overlay.builtin_tools;
    }
    for dir in overlay.skill_directories {
        if !base.skill_directories.contains(&dir) {
            base.skill_directories.push(dir);
        }
    }
}

fn merge_host_config(base: &mut HostConfigFile, overlay: HostConfigFile) {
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
    merge_defaults(&mut base.defaults, overlay.defaults);
    merge_context_section(&mut base.context, overlay.context);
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
    if overlay.sessions.lazy_materialize.is_some() {
        base.sessions.lazy_materialize = overlay.sessions.lazy_materialize;
    }
    if overlay.sessions.auto_title.is_some() {
        base.sessions.auto_title = overlay.sessions.auto_title;
    }
    if overlay.sessions.auto_title_model.is_some() {
        base.sessions.auto_title_model = overlay.sessions.auto_title_model;
    }
    if overlay.sessions.max_loaded_sessions.is_some() {
        base.sessions.max_loaded_sessions = overlay.sessions.max_loaded_sessions;
    }
    if overlay.sessions.draft_ttl_seconds.is_some() {
        base.sessions.draft_ttl_seconds = overlay.sessions.draft_ttl_seconds;
    }
    if overlay.sessions.retention_days.is_some() {
        base.sessions.retention_days = overlay.sessions.retention_days;
    }
    if overlay.sessions.max_disk_mb.is_some() {
        base.sessions.max_disk_mb = overlay.sessions.max_disk_mb;
    }
}
