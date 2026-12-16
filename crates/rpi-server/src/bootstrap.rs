//! Unified `rpi.json` configuration loader, `${ENV_VAR}` secret expansion, and [`ServerHost`].
//!
//! This module is the single configuration parser and host lifecycle manager shared by both
//! embedded local frontends and dedicated `rpi serve` daemons.

use crate::{
    config::{AuthConfig, AuthToken, IdleUnloadConfig, ListenAddr, PolicyCeiling, ServerConfig},
    core::{
        ServerCore,
        models::{ModelProfile, ModelRegistry},
    },
    error::{ServerError, StartupError},
};
use rpi_ai::{ApiKind, Auth, Client, Model, ProviderOptions, RequestOptions, Secret};
use rpi_harness::{
    PermissionOptions,
    mcp::{CancellationToken, McpConnection, McpServerOptions},
    reasoning_level_from_effort,
    tools::BuiltinTool,
};
use rpi_protocol::{PermissionsConfigDto, ReasoningEffort};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::task::JoinHandle;

fn default_provider() -> String {
    "local".into()
}

const fn default_max_tokens() -> u32 {
    4096
}

/// Top-level `rpi.json` configuration file (`camelCase`, strict unknown-field rejection).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConfigFile {
    /// Optional default model profile identifier; defaults to the first model or one marked `isDefault`.
    #[serde(default)]
    pub default_model: Option<String>,
    /// Configured model profiles (must contain at least one entry with unique IDs).
    pub models: Vec<ModelEntryConfig>,
    /// Default workspace, tool, compaction, and permission settings.
    #[serde(default)]
    pub defaults: DefaultsConfig,
    /// Local stdio MCP servers launched and managed by [`ServerHost`].
    #[serde(default)]
    pub mcp_servers: Vec<McpEntryConfig>,
    /// HTTP/Unix listener, authentication, origin, and idle unload settings.
    #[serde(default)]
    pub server: ServerSectionConfig,
}

/// One model profile entry inside [`ConfigFile::models`].
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelEntryConfig {
    /// Optional profile identifier; defaults to [`Self::model`] when omitted.
    #[serde(default)]
    pub id: Option<String>,
    /// Provider label (defaults to `"local"`).
    #[serde(default = "default_provider")]
    pub provider: String,
    /// Wire API adapter (`"openai-chat"` or `"anthropic-messages"`).
    pub api: ApiKind,
    /// Upstream provider base URL.
    pub base_url: String,
    /// Upstream model identifier.
    pub model: String,
    /// Optional API key (supports `${ENV_VAR}` placeholder expansion; redacted in [`fmt::Debug`]).
    #[serde(default)]
    pub api_key: Option<String>,
    /// Default maximum output tokens per step (defaults to `4096`).
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
    /// Optional informational context window size in tokens.
    #[serde(default)]
    pub context_window: Option<u32>,
    /// Optional default reasoning effort level.
    #[serde(default)]
    pub reasoning: Option<ReasoningEffort>,
    /// Optional override for whether the model supports reasoning controls.
    #[serde(default)]
    pub reasoning_capable: Option<bool>,
    /// Whether the model accepts image inputs.
    #[serde(default)]
    pub image_input: bool,
    /// Whether this profile is marked as the default model.
    #[serde(default)]
    pub is_default: bool,
}

impl fmt::Debug for ModelEntryConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelEntryConfig")
            .field("id", &self.id)
            .field("provider", &self.provider)
            .field("api", &self.api)
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("api_key", &self.api_key.as_ref().map(|_| "[redacted]"))
            .field("max_tokens", &self.max_tokens)
            .field("context_window", &self.context_window)
            .field("reasoning", &self.reasoning)
            .field("reasoning_capable", &self.reasoning_capable)
            .field("image_input", &self.image_input)
            .field("is_default", &self.is_default)
            .finish()
    }
}

/// Default execution, tool, compaction, and permission settings inside [`ConfigFile::defaults`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DefaultsConfig {
    /// Default per-run `maxSteps` budget.
    #[serde(default)]
    pub max_steps: Option<usize>,
    /// Default per-step transient model retry count.
    #[serde(default)]
    pub model_retries: usize,
    /// Default shell command timeout in seconds.
    #[serde(default)]
    pub bash_timeout_seconds: Option<u64>,
    /// Optional ordered list of enabled built-in tools.
    #[serde(default)]
    pub builtin_tools: Option<Vec<BuiltinTool>>,
    /// Optional conservative context byte budget.
    #[serde(default)]
    pub context_budget: Option<usize>,
    /// Whether automatic compaction is enabled by default (requires `context_budget`).
    #[serde(default)]
    pub auto_compact: bool,
    /// Base permission ceiling policy (reuses protocol [`PermissionsConfigDto`]).
    #[serde(default)]
    pub permissions: PermissionsConfigDto,
    /// Additional directories containing skill subdirectories with `SKILL.md` files.
    #[serde(default)]
    pub skill_directories: Vec<PathBuf>,
}

/// Local stdio MCP server entry inside [`ConfigFile::mcp_servers`].
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpEntryConfig {
    /// Stable identifier used as the prefix for registered MCP tools.
    pub name: String,
    /// Executable path or name resolved on `PATH`.
    pub command: String,
    /// Arguments passed directly to the executable without a shell.
    #[serde(default)]
    pub args: Vec<String>,
    /// Optional working directory (relative paths resolve against the host cwd).
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    /// Additional environment variables passed to the MCP process.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Optional per-request timeout in seconds.
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
}

impl fmt::Debug for McpEntryConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpEntryConfig")
            .field("name", &self.name)
            .field("command", &self.command)
            .field("args_count", &self.args.len())
            .field("cwd", &self.cwd)
            .field("env_keys", &self.env.keys().collect::<Vec<_>>())
            .field("timeout_seconds", &self.timeout_seconds)
            .finish()
    }
}

/// HTTP/Unix listener, authentication, and idle lifecycle section inside [`ConfigFile::server`].
#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServerSectionConfig {
    /// Listener address (`host:port` or `unix:///path/to/socket`).
    #[serde(default)]
    pub listen: Option<String>,
    /// Optional bearer token (supports `${ENV_VAR}` expansion; redacted in [`fmt::Debug`]).
    #[serde(default)]
    pub token: Option<String>,
    /// Allowed workspace root directories; empty means unrestricted.
    #[serde(default)]
    pub allowed_roots: Vec<PathBuf>,
    /// Explicit allowlist of permitted browser `Origin` headers.
    #[serde(default)]
    pub allowed_origins: Vec<String>,
    /// Whether clients are permitted to request `auto_approve` mode.
    #[serde(default)]
    pub allow_auto_approve: bool,
    /// Idle session auto-unload timeout in seconds (`None` disables).
    #[serde(default)]
    pub idle_unload_seconds: Option<u64>,
}

impl fmt::Debug for ServerSectionConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerSectionConfig")
            .field("listen", &self.listen)
            .field("token", &self.token.as_ref().map(|_| "[redacted]"))
            .field("allowed_roots", &self.allowed_roots)
            .field("allowed_origins", &self.allowed_origins)
            .field("allow_auto_approve", &self.allow_auto_approve)
            .field("idle_unload_seconds", &self.idle_unload_seconds)
            .finish()
    }
}

/// Explicit runtime/CLI overrides applied on top of a loaded [`ConfigFile`].
#[derive(Clone, Default)]
pub struct BootstrapOverrides {
    /// Override for the default working directory.
    pub cwd: Option<PathBuf>,
    /// Override for the persisted session log directory.
    pub session_dir: Option<PathBuf>,
    /// Override for the TCP or Unix domain socket listen address.
    pub listen: Option<ListenAddr>,
    /// Override for the server bearer authentication token.
    pub token: Option<AuthToken>,
    /// Override for the allowed workspace roots (replaces config list when `Some`).
    pub allowed_roots: Option<Vec<PathBuf>>,
    /// Override for the allowed browser origins (replaces config list when `Some`).
    pub allowed_origins: Option<Vec<String>>,
    /// Override for the idle session auto-unload timeout in seconds.
    pub idle_unload_seconds: Option<u64>,
    /// Override for whether `auto_approve` mode is permitted.
    pub allow_auto_approve: Option<bool>,
}

impl fmt::Debug for BootstrapOverrides {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BootstrapOverrides")
            .field("cwd", &self.cwd)
            .field("session_dir", &self.session_dir)
            .field("listen", &self.listen)
            .field("token", &self.token)
            .field("allowed_roots", &self.allowed_roots)
            .field("allowed_origins", &self.allowed_origins)
            .field("idle_unload_seconds", &self.idle_unload_seconds)
            .field("allow_auto_approve", &self.allow_auto_approve)
            .finish()
    }
}

/// Discovers the configuration file path using the canonical precedence order:
///
/// 1. Explicit `--config <PATH>`
/// 2. Environment variable `RPI_CONFIG` (when non-empty)
/// 3. Project-local `<cwd>/rpi.json` (when present on disk)
/// 4. User-global `$XDG_CONFIG_HOME/rpi/config.json` (or `$HOME/.config/rpi/config.json`)
#[must_use]
pub fn discover_config_path(explicit: Option<&Path>, cwd: &Path) -> Option<PathBuf> {
    discover_config_path_with(explicit, cwd, |key| std::env::var(key).ok())
}

fn discover_config_path_with(
    explicit: Option<&Path>,
    cwd: &Path,
    env: impl Fn(&str) -> Option<String>,
) -> Option<PathBuf> {
    if let Some(path) = explicit {
        return Some(path.to_path_buf());
    }
    if let Some(from_env) = env("RPI_CONFIG").filter(|val| !val.trim().is_empty()) {
        return Some(PathBuf::from(from_env));
    }
    let project_local = cwd.join("rpi.json");
    if project_local.is_file() {
        return Some(project_local);
    }
    let global_candidate = env("XDG_CONFIG_HOME")
        .filter(|val| !val.trim().is_empty())
        .map(|xdg| PathBuf::from(xdg).join("rpi/config.json"))
        .or_else(|| {
            env("HOME")
                .filter(|val| !val.trim().is_empty())
                .map(|home| PathBuf::from(home).join(".config/rpi/config.json"))
        });
    global_candidate.filter(|path| path.is_file())
}

/// Expands `${ENV_VAR}` placeholders in a secret configuration string.
///
/// Placeholder names may contain only ASCII letters, digits, and `_`. Any referenced variable
/// that is unset or empty returns [`StartupError::MissingEnvVar`].
///
/// # Errors
/// Returns [`StartupError::MissingEnvVar`] if a referenced variable is unset or empty, or
/// [`StartupError::InvalidConfig`] if a `${...}` placeholder is malformed.
pub fn expand_env_vars(raw: &str, field: &str) -> Result<String, StartupError> {
    expand_env_vars_with(raw, field, |key| std::env::var(key).ok())
}

fn expand_env_vars_with(
    raw: &str,
    field: &str,
    env: impl Fn(&str) -> Option<String>,
) -> Result<String, StartupError> {
    let mut output = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find("${") {
        output.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find('}') else {
            return Err(StartupError::InvalidConfig(format!(
                "unclosed `${{...}}` placeholder in `{field}`"
            )));
        };
        let var_name = &after_open[..end];
        if var_name.is_empty()
            || !var_name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(StartupError::InvalidConfig(format!(
                "invalid environment variable name `{var_name}` in `{field}`"
            )));
        }
        let value =
            env(var_name)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| StartupError::MissingEnvVar {
                    var: var_name.to_owned(),
                    field: field.to_owned(),
                })?;
        output.push_str(&value);
        rest = &after_open[end + 1..];
    }
    output.push_str(rest);
    Ok(output)
}

impl ConfigFile {
    /// Reads and strictly deserializes a `rpi.json` file from disk.
    ///
    /// # Errors
    /// Returns [`StartupError::ConfigRead`] on filesystem error or [`StartupError::ConfigParse`]
    /// when the JSON is malformed or contains unknown fields.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, StartupError> {
        let path = path.as_ref();
        let raw = fs::read_to_string(path).map_err(|source| StartupError::ConfigRead {
            path: path.to_path_buf(),
            source,
        })?;
        serde_json::from_str(&raw).map_err(|err| StartupError::ConfigParse {
            path: path.to_path_buf(),
            reason: err.to_string(),
        })
    }

    /// Validates, expands secrets, and converts this configuration into `(ServerConfig, ModelRegistry, Vec<McpServerOptions>)`.
    ///
    /// # Errors
    /// Returns [`StartupError`] if `models` is empty, model IDs collide, `defaultModel` is unknown,
    /// an `${ENV_VAR}` placeholder is missing/empty, or server config validation fails.
    pub fn into_server_parts(
        self,
        overrides: &BootstrapOverrides,
    ) -> Result<(ServerConfig, ModelRegistry, Vec<McpServerOptions>), StartupError> {
        self.into_server_parts_with_env(overrides, |key| std::env::var(key).ok())
    }

    fn into_server_parts_with_env(
        self,
        overrides: &BootstrapOverrides,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<(ServerConfig, ModelRegistry, Vec<McpServerOptions>), StartupError> {
        if self.models.is_empty() {
            return Err(StartupError::InvalidConfig(
                "config `models` must contain at least one model entry".into(),
            ));
        }

        let mut seen_ids = BTreeSet::new();
        let mut registry = ModelRegistry::new();

        for (index, entry) in self.models.into_iter().enumerate() {
            let profile_id = entry.id.unwrap_or_else(|| entry.model.clone());
            if profile_id.trim().is_empty() {
                return Err(StartupError::InvalidConfig(format!(
                    "models[{index}] has an empty model id"
                )));
            }
            if !seen_ids.insert(profile_id.clone()) {
                return Err(StartupError::InvalidConfig(format!(
                    "duplicate model id `{profile_id}`"
                )));
            }

            let expanded_api_key = match entry.api_key {
                Some(raw_key) => {
                    let field = format!("models[{index}].apiKey");
                    let expanded = expand_env_vars_with(&raw_key, &field, &env)?;
                    Some(expanded)
                }
                None => None,
            };

            let auth = match expanded_api_key {
                Some(key) => match entry.api {
                    ApiKind::OpenAiChat => Auth::Bearer(Secret::new(key)),
                    ApiKind::AnthropicMessages => Auth::ApiKeyHeader {
                        name: "x-api-key".into(),
                        value: Secret::new(key),
                    },
                },
                None => Auth::None,
            };

            let mut model = Model::new(entry.provider.clone(), entry.model, entry.api);
            model.capabilities.tool_calling = true;
            model.capabilities.image_input = entry.image_input;
            model.capabilities.reasoning =
                entry.reasoning_capable.unwrap_or(false) || entry.reasoning.is_some();
            model.max_output_tokens = Some(entry.max_tokens);
            model.context_window = entry.context_window;

            let request_options = RequestOptions {
                max_tokens: Some(entry.max_tokens),
                reasoning: entry.reasoning.map(reasoning_level_from_effort),
                ..Default::default()
            };

            let client = Client::builder()
                .provider(ProviderOptions::new(entry.provider, entry.base_url, auth))
                .model(model.clone())
                .build()
                .map_err(|err| {
                    StartupError::InvalidConfig(format!(
                        "failed to build model client `{profile_id}`: {err}"
                    ))
                })?;

            let is_default = match self.default_model.as_deref() {
                Some(default_id) => default_id == profile_id,
                None => entry.is_default,
            };
            let mut profile = ModelProfile::new(model, client)
                .with_id(profile_id)
                .with_default_options(request_options);
            if is_default {
                profile = profile.as_default();
            }
            registry.register(profile);
        }

        if let Some(ref default_id) = self.default_model
            && !seen_ids.contains(default_id)
        {
            return Err(StartupError::InvalidConfig(format!(
                "defaultModel `{default_id}` does not match any configured model id"
            )));
        }

        let cwd = match overrides.cwd.as_ref() {
            Some(path) => path.clone(),
            None => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        };
        let session_dir = overrides
            .session_dir
            .clone()
            .unwrap_or_else(|| cwd.join(".rpi/sessions"));

        let listen = match overrides.listen.as_ref() {
            Some(addr) => addr.clone(),
            None => match self.server.listen.as_deref() {
                Some(raw) => raw.parse::<ListenAddr>().map_err(|err| {
                    StartupError::InvalidConfig(format!("invalid `server.listen`: {err}"))
                })?,
                None => ListenAddr::default(),
            },
        };

        let token = match overrides.token.as_ref() {
            Some(token) => Some(token.clone()),
            None => match self.server.token.as_deref() {
                Some(raw) => {
                    let expanded = expand_env_vars_with(raw, "server.token", &env)?;
                    if expanded.trim().is_empty() {
                        None
                    } else {
                        Some(AuthToken::new(expanded))
                    }
                }
                None => None,
            },
        };

        let allowed_roots = overrides
            .allowed_roots
            .clone()
            .unwrap_or(self.server.allowed_roots);
        let allowed_origins = overrides
            .allowed_origins
            .clone()
            .unwrap_or(self.server.allowed_origins);
        let allow_auto_approve = overrides
            .allow_auto_approve
            .unwrap_or(self.server.allow_auto_approve);
        let idle_timeout = overrides
            .idle_unload_seconds
            .or(self.server.idle_unload_seconds)
            .map(Duration::from_secs);

        let mut server_config = ServerConfig::new(&cwd, session_dir);
        server_config.listen = listen;
        server_config.auth = AuthConfig {
            token,
            allowed_origins,
        };
        server_config.allowed_roots = allowed_roots;
        server_config.policy_ceiling = PolicyCeiling {
            permissions: PermissionOptions::from_dto(&self.defaults.permissions),
            allow_auto_approve,
            ..PolicyCeiling::default()
        };
        if let Some(tools) = self.defaults.builtin_tools {
            server_config.default_builtin_tools = tools;
        }
        if let Some(max_steps) = self.defaults.max_steps {
            server_config.default_max_steps = max_steps;
        }
        server_config.default_model_retries = self.defaults.model_retries;
        if let Some(secs) = self.defaults.bash_timeout_seconds {
            if secs == 0 {
                return Err(StartupError::InvalidConfig(
                    "defaults.bashTimeoutSeconds must be positive".into(),
                ));
            }
            server_config.default_bash_timeout = Duration::from_secs(secs);
        }
        server_config.default_context_budget = self.defaults.context_budget;
        server_config.default_auto_compact = self.defaults.auto_compact;
        server_config.skill_directories = self.defaults.skill_directories;
        server_config.idle_unload = IdleUnloadConfig {
            idle_timeout,
            ..IdleUnloadConfig::default()
        };

        server_config.validate()?;

        let mcp_servers = self
            .mcp_servers
            .into_iter()
            .map(|entry| {
                let mut opts = McpServerOptions::new(entry.name, entry.command);
                opts.args = entry.args;
                opts.cwd = Some(entry.cwd.map_or_else(|| cwd.clone(), |path| cwd.join(path)));
                opts.env = entry.env;
                if let Some(seconds) = entry.timeout_seconds {
                    opts.timeout = Duration::from_secs(seconds);
                }
                opts
            })
            .collect();

        Ok((server_config, registry, mcp_servers))
    }
}

/// Unified host lifecycle wrapper owning [`ServerCore`], active MCP connections, and the optional
/// background idle session unloader.
///
/// Shared by both local embedded mode (`rpi` / `rpi run`) and dedicated daemon mode (`rpi serve`).
pub struct ServerHost {
    core: Arc<ServerCore>,
    mcp_connections: Vec<McpConnection>,
    idle_unloader: Option<JoinHandle<()>>,
}

impl fmt::Debug for ServerHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerHost")
            .field("mcp_connections", &self.mcp_connections.len())
            .field("idle_unloader_active", &self.idle_unloader.is_some())
            .finish_non_exhaustive()
    }
}

impl ServerHost {
    /// Connects configured MCP servers, attaches their extensions, constructs [`ServerCore`],
    /// and starts the background idle unloader when configured.
    ///
    /// If any MCP connection or [`ServerCore::new`] fails, already-opened MCP connections are
    /// closed before returning the error.
    ///
    /// # Errors
    /// Returns [`StartupError`] on MCP initialization or server configuration failure.
    pub async fn start(
        mut config: ServerConfig,
        models: ModelRegistry,
        mcp_servers: Vec<McpServerOptions>,
    ) -> Result<Self, StartupError> {
        let mut mcp_connections = Vec::with_capacity(mcp_servers.len());
        for mcp in mcp_servers {
            let name = mcp.name.clone();
            let conn = match McpConnection::connect(mcp, CancellationToken::new()).await {
                Ok(conn) => conn,
                Err(source) => {
                    close_mcp_connections(&mcp_connections).await;
                    return Err(StartupError::McpConnect { name, source });
                }
            };
            let ext = match conn.extension(CancellationToken::new()).await {
                Ok(ext) => ext,
                Err(source) => {
                    let _ = conn.close().await;
                    close_mcp_connections(&mcp_connections).await;
                    return Err(StartupError::McpConnect { name, source });
                }
            };
            config.extensions.push(ext);
            mcp_connections.push(conn);
        }

        let core = match ServerCore::new(config, models) {
            Ok(core) => Arc::new(core),
            Err(err) => {
                close_mcp_connections(&mcp_connections).await;
                return Err(err);
            }
        };
        let idle_unloader = core.start_idle_unloader();
        Ok(Self {
            core,
            mcp_connections,
            idle_unloader,
        })
    }

    /// Loads `path` as a [`ConfigFile`], applies `overrides`, and starts a [`ServerHost`].
    ///
    /// # Errors
    /// Returns [`StartupError`] if reading, parsing, expanding secrets, validating, or starting
    /// the host fails.
    pub async fn from_config_file(
        path: impl AsRef<Path>,
        overrides: BootstrapOverrides,
    ) -> Result<Self, StartupError> {
        let config_file = ConfigFile::load(path)?;
        let (config, models, mcp_servers) = config_file.into_server_parts(&overrides)?;
        Self::start(config, models, mcp_servers).await
    }

    /// Returns the shared [`ServerCore`] managed by this host.
    #[must_use]
    pub fn core(&self) -> &Arc<ServerCore> {
        &self.core
    }

    /// Gracefully shuts down all active sessions, stops the idle unloader, and closes all MCP connections.
    ///
    /// # Errors
    /// Returns the first session shutdown or MCP teardown error, if any.
    pub async fn shutdown(mut self) -> Result<(), ServerError> {
        let core_result = self.core.shutdown().await;
        if let Some(handle) = self.idle_unloader.take() {
            handle.abort();
            let _ = handle.await;
        }
        let mcp_err = close_mcp_connections(&self.mcp_connections).await;
        core_result?;
        if let Some(err) = mcp_err {
            return Err(ServerError::Internal(format!(
                "failed to close MCP connection: {err}"
            )));
        }
        Ok(())
    }
}

async fn close_mcp_connections(
    connections: &[McpConnection],
) -> Option<rpi_harness::mcp::McpError> {
    let mut first_err = None;
    for conn in connections {
        if let Err(err) = conn.close().await {
            first_err.get_or_insert(err);
        }
    }
    first_err
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn discover_config_path_follows_four_level_precedence() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().join("project");
        let xdg = tmp.path().join("xdg");
        let home = tmp.path().join("home");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(xdg.join("rpi")).unwrap();
        fs::create_dir_all(home.join(".config/rpi")).unwrap();

        let project_cfg = cwd.join("rpi.json");
        let xdg_cfg = xdg.join("rpi/config.json");
        let home_cfg = home.join(".config/rpi/config.json");
        let explicit_cfg = tmp.path().join("custom.json");

        // 1. Explicit always wins (even before file exists)
        let found = discover_config_path_with(Some(&explicit_cfg), &cwd, |_| None);
        assert_eq!(found, Some(explicit_cfg.clone()));

        // 2. RPI_CONFIG wins over project-local and global
        fs::write(&project_cfg, "{}").unwrap();
        let found = discover_config_path_with(None, &cwd, |k| {
            (k == "RPI_CONFIG").then(|| "/etc/rpi/override.json".into())
        });
        assert_eq!(found, Some(PathBuf::from("/etc/rpi/override.json")));

        // 3. Project-local <cwd>/rpi.json wins over XDG/HOME
        fs::write(&xdg_cfg, "{}").unwrap();
        let found = discover_config_path_with(None, &cwd, |k| {
            (k == "XDG_CONFIG_HOME").then(|| xdg.display().to_string())
        });
        assert_eq!(found, Some(project_cfg.clone()));

        // 4. XDG_CONFIG_HOME/rpi/config.json when no project-local file
        fs::remove_file(&project_cfg).unwrap();
        let found = discover_config_path_with(None, &cwd, |k| {
            (k == "XDG_CONFIG_HOME").then(|| xdg.display().to_string())
        });
        assert_eq!(found, Some(xdg_cfg));

        // 5. HOME/.config/rpi/config.json fallback when XDG_CONFIG_HOME unset
        fs::write(&home_cfg, "{}").unwrap();
        let found = discover_config_path_with(None, &cwd, |k| {
            (k == "HOME").then(|| home.display().to_string())
        });
        assert_eq!(found, Some(home_cfg));

        // 6. None when nothing exists
        let empty_cwd = tmp.path().join("empty");
        fs::create_dir_all(&empty_cwd).unwrap();
        let found = discover_config_path_with(None, &empty_cwd, |_| None);
        assert_eq!(found, None);
    }

    #[test]
    fn expand_env_vars_handles_full_embedded_missing_empty_and_malformed() {
        let vars: HashMap<&str, &str> = HashMap::from([
            ("API_KEY", "sk-secret-123"),
            ("EMPTY_VAR", ""),
            ("SUFFIX", "tail"),
        ]);
        let lookup = |k: &str| vars.get(k).map(|v| (*v).to_owned());

        assert_eq!(
            expand_env_vars_with("${API_KEY}", "models[0].apiKey", lookup).unwrap(),
            "sk-secret-123"
        );
        assert_eq!(
            expand_env_vars_with("prefix-${API_KEY}-${SUFFIX}", "server.token", lookup).unwrap(),
            "prefix-sk-secret-123-tail"
        );
        assert_eq!(
            expand_env_vars_with("literal-key", "models[0].apiKey", lookup).unwrap(),
            "literal-key"
        );

        let missing =
            expand_env_vars_with("${MISSING_KEY}", "models[0].apiKey", lookup).unwrap_err();
        assert!(matches!(
            missing,
            StartupError::MissingEnvVar { ref var, ref field }
                if var == "MISSING_KEY" && field == "models[0].apiKey"
        ));

        let empty = expand_env_vars_with("${EMPTY_VAR}", "server.token", lookup).unwrap_err();
        assert!(matches!(
            empty,
            StartupError::MissingEnvVar { ref var, ref field }
                if var == "EMPTY_VAR" && field == "server.token"
        ));

        let unclosed = expand_env_vars_with("${API_KEY", "server.token", lookup).unwrap_err();
        assert!(matches!(unclosed, StartupError::InvalidConfig(_)));

        let bad_name = expand_env_vars_with("${BAD-NAME}", "server.token", lookup).unwrap_err();
        assert!(matches!(bad_name, StartupError::InvalidConfig(_)));
    }

    #[test]
    fn config_file_rejects_unknown_fields_duplicate_models_and_redacts_secrets() {
        // Unknown field rejected
        let bad_json = r#"{
            "models": [{
                "api": "openai-chat",
                "baseUrl": "http://127.0.0.1:8000/v1",
                "model": "qwen3",
                "unknownField": true
            }]
        }"#;
        assert!(serde_json::from_str::<ConfigFile>(bad_json).is_err());

        // Duplicate model id rejected
        let dup_json = r#"{
            "models": [
                {
                    "id": "same",
                    "api": "openai-chat",
                    "baseUrl": "http://127.0.0.1:8000/v1",
                    "model": "m1"
                },
                {
                    "id": "same",
                    "api": "openai-chat",
                    "baseUrl": "http://127.0.0.1:8000/v1",
                    "model": "m2"
                }
            ]
        }"#;
        let dup_cfg: ConfigFile = serde_json::from_str(dup_json).unwrap();
        let err = dup_cfg
            .into_server_parts_with_env(&BootstrapOverrides::default(), |_| None)
            .unwrap_err();
        assert!(
            matches!(err, StartupError::InvalidConfig(msg) if msg.contains("duplicate model id"))
        );

        // Full schema parses cleanly and Debug redacts secrets
        let full_json = r#"{
            "defaultModel": "claude-sonnet",
            "models": [
                {
                    "id": "claude-sonnet",
                    "provider": "anthropic",
                    "api": "anthropic-messages",
                    "baseUrl": "https://api.anthropic.com",
                    "model": "claude-sonnet-4-5",
                    "apiKey": "${ANTHROPIC_API_KEY}",
                    "maxTokens": 8192,
                    "contextWindow": 200000,
                    "reasoning": "medium",
                    "reasoningCapable": true,
                    "imageInput": true
                },
                {
                    "id": "local-qwen",
                    "provider": "local",
                    "api": "openai-chat",
                    "baseUrl": "http://127.0.0.1:8000/v1",
                    "model": "qwen3-coder",
                    "apiKey": null,
                    "maxTokens": 4096
                }
            ],
            "defaults": {
                "maxSteps": 16,
                "modelRetries": 2,
                "bashTimeoutSeconds": 60,
                "builtinTools": ["read", "edit", "write", "bash", "grep", "find", "ls"],
                "contextBudget": 120000,
                "autoCompact": true,
                "permissions": {
                    "mode": "ask",
                    "rules": []
                },
                "skillDirectories": []
            },
            "mcpServers": [],
            "server": {
                "listen": "127.0.0.1:4096",
                "token": "${RPI_SERVER_TOKEN}",
                "allowedRoots": [],
                "allowedOrigins": [],
                "allowAutoApprove": false,
                "idleUnloadSeconds": 300
            }
        }"#;
        let cfg: ConfigFile = serde_json::from_str(full_json).unwrap();
        let debug_str = format!("{cfg:?}");
        assert!(!debug_str.contains("ANTHROPIC_API_KEY"));
        assert!(!debug_str.contains("RPI_SERVER_TOKEN"));

        let tmp = tempfile::tempdir().unwrap();
        let (server_cfg, registry, mcp_servers) = cfg
            .into_server_parts_with_env(
                &BootstrapOverrides {
                    cwd: Some(tmp.path().to_path_buf()),
                    ..Default::default()
                },
                |k| match k {
                    "ANTHROPIC_API_KEY" => Some("sk-ant-top-secret".into()),
                    "RPI_SERVER_TOKEN" => Some("tok-top-secret".into()),
                    _ => None,
                },
            )
            .unwrap();

        assert_eq!(registry.default_model_id(), Some("claude-sonnet"));
        assert_eq!(registry.list_info().len(), 2);
        assert_eq!(server_cfg.default_max_steps, 16);
        assert_eq!(server_cfg.default_model_retries, 2);
        assert_eq!(server_cfg.default_bash_timeout, Duration::from_secs(60));
        assert_eq!(server_cfg.default_context_budget, Some(120_000));
        assert!(server_cfg.default_auto_compact);
        assert_eq!(
            server_cfg.idle_unload.idle_timeout,
            Some(Duration::from_secs(300))
        );
        assert!(server_cfg.auth.has_valid_token());
        assert!(mcp_servers.is_empty());

        let server_cfg_debug = format!("{server_cfg:?}");
        assert!(!server_cfg_debug.contains("tok-top-secret"));
        let registry_debug = format!("{registry:?}");
        assert!(!registry_debug.contains("sk-ant-top-secret"));
    }

    #[tokio::test]
    async fn server_host_starts_and_shuts_down_cleanly() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg_path = tmp.path().join("rpi.json");
        fs::write(
            &cfg_path,
            r#"{
                "models": [
                    {
                        "id": "local-test",
                        "api": "openai-chat",
                        "baseUrl": "http://127.0.0.1:8000/v1",
                        "model": "test-model"
                    }
                ],
                "server": {
                    "idleUnloadSeconds": 60
                }
            }"#,
        )
        .unwrap();

        let host = ServerHost::from_config_file(
            &cfg_path,
            BootstrapOverrides {
                cwd: Some(tmp.path().to_path_buf()),
                session_dir: Some(tmp.path().join("sessions")),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        assert_eq!(host.core().list_models(None, None).unwrap().data.len(), 1);
        host.shutdown().await.unwrap();
    }
}
