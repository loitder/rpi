//! Pure host assembly from an injected [`rpi_config::HostConfig`] into [`ServerHost`].
//!
//! `rpi-server` never discovers or parses `config.toml` on its own; callers load host configuration
//! explicitly via `rpi-config` and pass the resulting [`HostConfig`] into
//! [`assemble_from_host_config`] or [`ServerHost::from_host_config`].

use crate::{
    config::{
        AuthConfig, AuthToken, IdleUnloadConfig, ListenAddr, PolicyCeiling, ServerConfig,
        SessionsLifecycleConfig,
    },
    core::{
        ServerCore, context_options_from_config,
        models::{ModelProfile, ModelRegistry},
    },
    error::{ServerError, StartupError},
};
use rpi_ai::{ApiKind, Auth, Client, Model, ProviderOptions, RequestOptions, Secret};
use rpi_config::{DEFAULT_MAX_TOKENS, HostConfig, ProviderApi, expand_env_vars_with};
use rpi_harness::{
    ApprovalMode, PermissionOptions,
    mcp::{CancellationToken, McpConnection, McpServerOptions},
    reasoning_level_from_effort,
    tools::BuiltinTool,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use tokio::task::JoinHandle;

/// Explicit runtime/CLI overrides applied when assembling a [`HostConfig`] into a [`ServerHost`].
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
    /// Override for whether `full_access` mode is permitted.
    pub allow_full_access: Option<bool>,
    /// Optional explicit `workspaces.toml` store path overriding `$RPI_HOME/workspaces.toml`.
    pub workspace_store_path: Option<PathBuf>,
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
            .field("allow_full_access", &self.allow_full_access)
            .field("workspace_store_path", &self.workspace_store_path)
            .finish()
    }
}

/// Validates, expands `${ENV_VAR}` secrets, and assembles an already-loaded [`HostConfig`]
/// into `(ServerConfig, ModelRegistry, Vec<McpServerOptions>)`.
///
/// # Errors
/// Returns [`StartupError`] if no providers/models are configured, `model` does not match any
/// registered `<provider>/<model>`, a built-in tool name is unknown, an `${ENV_VAR}` placeholder
/// is missing/empty, or server validation fails.
pub fn assemble_from_host_config(
    host: HostConfig,
    overrides: &BootstrapOverrides,
) -> Result<(ServerConfig, ModelRegistry, Vec<McpServerOptions>), StartupError> {
    assemble_from_host_config_with_env(host, overrides, |key| std::env::var(key).ok())
}

fn map_provider_api(api: ProviderApi) -> ApiKind {
    match api {
        ProviderApi::OpenAiChat => ApiKind::OpenAiChat,
        ProviderApi::AnthropicMessages => ApiKind::AnthropicMessages,
    }
}

fn assemble_from_host_config_with_env(
    host: HostConfig,
    overrides: &BootstrapOverrides,
    env: impl Fn(&str) -> Option<String>,
) -> Result<(ServerConfig, ModelRegistry, Vec<McpServerOptions>), StartupError> {
    let resolved_session_dir = host.resolve_session_dir(overrides.session_dir.as_deref());
    let host_permissions = PermissionOptions {
        mode: ApprovalMode::from_policy_mode(host.host_permission_mode()),
        rules: host.host_rules(),
    };
    let host_skill_dirs = host.resolved_host_skill_directories();
    let default_context = context_options_from_config(&host.resolved_context());
    let workspace_config = host.to_workspace_config(overrides.workspace_store_path.clone());
    let loaded_files: Vec<String> = host
        .loaded_files
        .iter()
        .map(|p| p.display().to_string())
        .collect();
    let home_dir = host.home_dir;
    let global_instruction_files = host.global_instruction_files;
    let global_skill_directories = host.global_skill_directories;
    let cfg = host.merged;

    if cfg.providers.is_empty() {
        return Err(StartupError::InvalidConfig(
            "no `[providers.<name>]` configured (configure `~/.rpi/config.toml` or pass `-c/--config`)"
                .into(),
        ));
    }

    let mut seen_ids = BTreeSet::new();
    let mut registry = ModelRegistry::new();

    for (provider_name, entry) in cfg.providers {
        if provider_name.trim().is_empty() {
            return Err(StartupError::InvalidConfig(
                "provider name must not be empty".into(),
            ));
        }
        let api = entry.api.map(map_provider_api).ok_or_else(|| {
            StartupError::InvalidConfig(format!(
                "providers.{provider_name}.api is required (`openai-chat` or `anthropic-messages`)"
            ))
        })?;
        let base_url = entry
            .base_url
            .filter(|u| !u.trim().is_empty())
            .ok_or_else(|| {
                StartupError::InvalidConfig(format!(
                    "providers.{provider_name}.base_url is required"
                ))
            })?;
        if entry.models.is_empty() {
            return Err(StartupError::InvalidConfig(format!(
                "providers.{provider_name}.models must contain at least one model"
            )));
        }

        let expanded_api_key = match entry.api_key {
            Some(raw_key) if !raw_key.is_empty() => {
                let field = format!("providers.{provider_name}.api_key");
                Some(expand_env_vars_with(&raw_key, &field, &env)?)
            }
            _ => None,
        };

        let auth = match expanded_api_key {
            Some(key) => match api {
                ApiKind::OpenAiChat => Auth::Bearer(Secret::new(key)),
                ApiKind::AnthropicMessages => Auth::ApiKeyHeader {
                    name: "x-api-key".into(),
                    value: Secret::new(key),
                },
            },
            None => Auth::None,
        };

        let mut headers = BTreeMap::new();
        for (header_name, raw_val) in entry.headers {
            let field = format!("providers.{provider_name}.headers.{header_name}");
            let expanded = expand_env_vars_with(&raw_val, &field, &env)?;
            headers.insert(header_name, expanded);
        }

        let max_tokens = entry.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS);
        let image_input = entry.image_input.unwrap_or(false);

        for model_name in entry.models {
            if model_name.trim().is_empty() {
                return Err(StartupError::InvalidConfig(format!(
                    "providers.{provider_name}.models contains an empty model name"
                )));
            }
            let profile_id = format!("{provider_name}/{model_name}");
            if !seen_ids.insert(profile_id.clone()) {
                return Err(StartupError::InvalidConfig(format!(
                    "duplicate model id `{profile_id}`"
                )));
            }

            let mut model = Model::new(provider_name.clone(), model_name, api);
            model.capabilities.tool_calling = true;
            model.capabilities.image_input = image_input;
            model.capabilities.reasoning = cfg.reasoning.is_some();
            model.max_output_tokens = Some(max_tokens);
            model.context_window = entry.context_window;

            let request_options = RequestOptions {
                max_tokens: Some(max_tokens),
                reasoning: cfg.reasoning.map(reasoning_level_from_effort),
                ..Default::default()
            };

            let mut provider_opts =
                ProviderOptions::new(provider_name.clone(), base_url.clone(), auth.clone());
            provider_opts.headers = headers.clone();

            let client = Client::builder()
                .provider(provider_opts)
                .model(model.clone())
                .build()
                .map_err(|err| {
                    StartupError::InvalidConfig(format!(
                        "failed to build model client `{profile_id}`: {err}"
                    ))
                })?;

            let is_default = cfg.model.as_deref() == Some(profile_id.as_str());
            let mut profile = ModelProfile::new(model, client)
                .with_id(profile_id)
                .with_default_options(request_options);
            if is_default {
                profile = profile.as_default();
            }
            registry.register(profile);
        }
    }

    if let Some(ref default_id) = cfg.model
        && !seen_ids.contains(default_id)
    {
        return Err(StartupError::InvalidConfig(format!(
            "model `{default_id}` does not match any configured `<provider>/<model>` entry"
        )));
    }

    let cwd = match overrides.cwd.as_ref() {
        Some(path) => path.clone(),
        None => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    };
    let session_dir = resolved_session_dir.ok_or_else(|| {
        StartupError::InvalidConfig(
            "cannot resolve default session_dir: neither $RPI_HOME nor $HOME is set; pass `--session-dir` or configure `[server].session_dir`"
                .into(),
        )
    })?;

    let server_section = cfg.server.unwrap_or_default();

    let listen = match overrides.listen.as_ref() {
        Some(addr) => addr.clone(),
        None => match server_section.listen.as_deref() {
            Some(raw) => raw.parse::<ListenAddr>().map_err(|err| {
                StartupError::InvalidConfig(format!("invalid `server.listen`: {err}"))
            })?,
            None => ListenAddr::default(),
        },
    };

    let token = match overrides.token.as_ref() {
        Some(token) => Some(token.clone()),
        None => match server_section.token.as_deref() {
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
        .or(server_section.allowed_roots)
        .unwrap_or_default();
    let allowed_origins = overrides
        .allowed_origins
        .clone()
        .or(server_section.allowed_origins)
        .unwrap_or_default();
    let allow_full_access = overrides
        .allow_full_access
        .or(server_section.allow_full_access)
        .unwrap_or(false);
    let idle_timeout = overrides
        .idle_unload_seconds
        .or(server_section.idle_unload_seconds)
        .map(Duration::from_secs);

    let mut server_config = ServerConfig::new(&cwd, session_dir);
    server_config.listen = listen;
    server_config.auth = AuthConfig {
        token,
        allowed_origins,
    };
    server_config.allowed_roots = allowed_roots;
    server_config.policy_ceiling = PolicyCeiling {
        permissions: host_permissions,
        allow_full_access,
    };
    server_config.workspace_config = Some(workspace_config);
    server_config.home_dir = home_dir;
    server_config.config_files = loaded_files;
    server_config.global_instruction_files = global_instruction_files;
    server_config.global_skill_directories = global_skill_directories;

    if let Some(tool_names) = cfg.defaults.builtin_tools {
        let mut parsed = Vec::with_capacity(tool_names.len());
        for name in tool_names {
            let tool = BuiltinTool::from_name(&name).ok_or_else(|| {
                StartupError::InvalidConfig(format!(
                    "unknown built-in tool `{name}` in `defaults.builtin_tools`"
                ))
            })?;
            parsed.push(tool);
        }
        server_config.default_builtin_tools = parsed;
    }
    if let Some(max_steps) = cfg.defaults.max_steps {
        server_config.default_max_steps = max_steps;
    }
    if let Some(retries) = cfg.defaults.model_retries {
        server_config.default_model_retries = retries;
    }
    if let Some(secs) = cfg.defaults.bash_timeout_seconds {
        if secs == 0 {
            return Err(StartupError::InvalidConfig(
                "defaults.bash_timeout_seconds must be positive".into(),
            ));
        }
        server_config.default_bash_timeout = Duration::from_secs(secs);
    }
    server_config.default_context = default_context;
    server_config.skill_directories = host_skill_dirs;
    server_config.idle_unload = IdleUnloadConfig {
        idle_timeout,
        ..IdleUnloadConfig::default()
    };
    server_config.sessions = SessionsLifecycleConfig {
        lazy_materialize: cfg.sessions.lazy_materialize.unwrap_or(true),
        auto_title: cfg.sessions.auto_title.unwrap_or(false),
        auto_title_model: cfg
            .sessions
            .auto_title_model
            .filter(|s| !s.trim().is_empty()),
        max_loaded_sessions: cfg
            .sessions
            .max_loaded_sessions
            .unwrap_or(rpi_config::DEFAULT_MAX_LOADED_SESSIONS),
        draft_ttl: match cfg.sessions.draft_ttl_seconds {
            Some(0) => None,
            Some(secs) => Some(Duration::from_secs(secs)),
            None => Some(Duration::from_secs(rpi_config::DEFAULT_DRAFT_TTL_SECONDS)),
        },
        retention_days: cfg
            .sessions
            .retention_days
            .unwrap_or(rpi_config::DEFAULT_RETENTION_DAYS),
        max_disk_mb: cfg
            .sessions
            .max_disk_mb
            .unwrap_or(rpi_config::DEFAULT_MAX_DISK_MB),
    };

    server_config.validate()?;

    let mut mcp_servers = Vec::new();
    for (name, entry) in cfg.mcp_servers {
        if entry.enabled == Some(false) {
            continue;
        }
        let command = entry
            .command
            .filter(|c| !c.trim().is_empty())
            .ok_or_else(|| {
                StartupError::InvalidConfig(format!(
                    "mcp_servers.{name}.command is required when server is enabled"
                ))
            })?;
        let mut opts = McpServerOptions::new(name.clone(), command);
        opts.args = entry.args.unwrap_or_default();
        opts.cwd = Some(entry.cwd.map_or_else(|| cwd.clone(), |path| cwd.join(path)));
        for (env_key, raw_val) in entry.env {
            let field = format!("mcp_servers.{name}.env.{env_key}");
            let expanded = expand_env_vars_with(&raw_val, &field, &env)?;
            opts.env.insert(env_key, expanded);
        }
        if let Some(seconds) = entry.timeout_seconds {
            opts.timeout = Duration::from_secs(seconds);
        }
        mcp_servers.push(opts);
    }

    Ok((server_config, registry, mcp_servers))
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

    /// Assembles an already-loaded [`HostConfig`] with `overrides` and starts a [`ServerHost`].
    ///
    /// # Errors
    /// Returns [`StartupError`] if validation, secret expansion, MCP initialization, or server
    /// construction fails.
    pub async fn from_host_config(
        host: HostConfig,
        overrides: BootstrapOverrides,
    ) -> Result<Self, StartupError> {
        let (config, models, mcp_servers) = assemble_from_host_config(host, &overrides)?;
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
    use rpi_config::RpiHome;
    use std::fs;

    #[test]
    fn assemble_from_host_config_expands_secrets_redacts_debug_and_builds_parts() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("repo");
        let rpi_home = RpiHome::new(tmp.path().join("rpi-home"), Some(tmp.path().to_path_buf()));
        fs::create_dir_all(rpi_home.root()).unwrap();
        fs::create_dir_all(&ws).unwrap();

        fs::write(
            rpi_home.config_file(),
            r#"
model = "anthropic/claude-sonnet-4-5"
reasoning = "medium"

[providers.anthropic]
api = "anthropic-messages"
base_url = "https://api.anthropic.com"
api_key = "${ANTHROPIC_API_KEY}"
models = ["claude-sonnet-4-5", "claude-opus-4-1"]

[defaults]
max_steps = 48
model_retries = 2
bash_timeout_seconds = 90
builtin_tools = ["read", "edit", "write", "bash"]

[mcp_servers.repo-tool]
command = "echo"
args = ["hello"]
trust = "trusted"

[server]
listen = "127.0.0.1:4096"
token = "${RPI_SERVER_TOKEN}"
idle_unload_seconds = 300
"#,
        )
        .unwrap();

        let host_cfg = HostConfig::load(Some(&rpi_home), None).unwrap();

        let (server_cfg, registry, mcp_servers) = assemble_from_host_config_with_env(
            host_cfg,
            &BootstrapOverrides {
                cwd: Some(ws),
                ..Default::default()
            },
            |k| match k {
                "ANTHROPIC_API_KEY" => Some("sk-ant-top-secret".into()),
                "RPI_SERVER_TOKEN" => Some("tok-top-secret".into()),
                _ => None,
            },
        )
        .unwrap();

        assert_eq!(
            registry.default_model_id(),
            Some("anthropic/claude-sonnet-4-5")
        );
        assert_eq!(registry.list_info().len(), 2);
        assert_eq!(server_cfg.default_max_steps, 48);
        assert_eq!(server_cfg.default_model_retries, 2);
        assert_eq!(server_cfg.default_bash_timeout, Duration::from_secs(90));
        assert_eq!(mcp_servers.len(), 1);
        assert_eq!(mcp_servers[0].name, "repo-tool");
        assert_eq!(server_cfg.session_dir, tmp.path().join("rpi-home/sessions"));
        assert!(server_cfg.auth.has_valid_token());
        assert!(server_cfg.workspace_config.is_some());
        assert!(!format!("{server_cfg:?}").contains("tok-top-secret"));
        assert!(!format!("{registry:?}").contains("sk-ant-top-secret"));
    }

    #[tokio::test]
    async fn server_host_applies_trusted_project_preferences_per_session_and_preserves_explicit_rules()
     {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("repo");
        fs::create_dir_all(ws.join(".rpi")).unwrap();
        let rpi_home = RpiHome::new(tmp.path().join("rpi-home"), Some(tmp.path().to_path_buf()));
        fs::create_dir_all(rpi_home.root()).unwrap();

        let explicit_cfg = tmp.path().join("explicit.toml");
        fs::write(
            &explicit_cfg,
            r#"
[providers.local]
api = "openai-chat"
base_url = "http://127.0.0.1:8000/v1"
models = ["default-model", "project-model"]

[[permissions.rules]]
id = "explicit-deny-secret"
effect = "deny"
tool = "file_read"
path_glob = ["**/secret.key"]
"#,
        )
        .unwrap();

        fs::write(
            ws.join(".rpi/config.toml"),
            r#"
model = "local/project-model"

[defaults]
max_steps = 42

[[permissions.rules]]
id = "repo-allow-cargo"
effect = "allow"
tool = "shell_exec"
command_prefix = [["cargo", "test"]]
"#,
        )
        .unwrap();

        let host_cfg = HostConfig::load(Some(&rpi_home), Some(&explicit_cfg)).unwrap();
        let host = ServerHost::from_host_config(
            host_cfg,
            BootstrapOverrides {
                cwd: Some(ws.clone()),
                session_dir: Some(tmp.path().join("sessions")),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // Untrusted workspace ignores `.rpi/config.toml` model, defaults, and allow rules.
        let session = host
            .core()
            .create_session(rpi_protocol::CreateSessionRequest {
                cwd: Some(ws.to_string_lossy().into_owned()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(session.model.provider.as_deref(), Some("local"));
        assert_eq!(session.model.id, "default-model");

        let before = host
            .core()
            .get_session_permissions(&session.id)
            .await
            .unwrap();
        assert_eq!(
            before.workspace_trust,
            rpi_protocol::WorkspaceTrust::Untrusted
        );
        assert!(
            before
                .effective_rules
                .iter()
                .any(|r| r.id == "explicit-deny-secret")
        );
        assert!(
            !before
                .effective_rules
                .iter()
                .any(|r| r.id == "repo-allow-cargo")
        );

        let after = host
            .core()
            .update_session_permissions(
                &session.id,
                rpi_protocol::UpdateSessionPermissionsRequest {
                    mode: None,
                    workspace_trust: Some(rpi_protocol::WorkspaceTrustAction::Trust),
                },
            )
            .await
            .unwrap();
        assert_eq!(after.workspace_trust, rpi_protocol::WorkspaceTrust::Trusted);
        assert!(
            after
                .effective_rules
                .iter()
                .any(|r| r.id == "explicit-deny-secret"),
            "explicit --config rule must remain active after trusting workspace"
        );
        assert!(
            after
                .effective_rules
                .iter()
                .any(|r| r.id == "repo-allow-cargo")
        );

        // New session in the now-trusted workspace honors `.rpi/config.toml` model preference.
        let trusted_session = host
            .core()
            .create_session(rpi_protocol::CreateSessionRequest {
                cwd: Some(ws.to_string_lossy().into_owned()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(trusted_session.model.provider.as_deref(), Some("local"));
        assert_eq!(trusted_session.model.id, "project-model");

        host.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn project_shared_unknown_model_falls_back_gracefully_to_host_default() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("repo");
        fs::create_dir_all(ws.join(".rpi")).unwrap();
        let rpi_home = RpiHome::new(tmp.path().join("rpi-home"), Some(tmp.path().to_path_buf()));
        fs::create_dir_all(rpi_home.root()).unwrap();
        fs::write(
            rpi_home.config_file(),
            r#"
model = "local/m1"

[providers.local]
api = "openai-chat"
base_url = "http://127.0.0.1:8000/v1"
models = ["m1"]
"#,
        )
        .unwrap();
        fs::write(
            ws.join(".rpi/config.toml"),
            "model = \"unconfigured-provider/other-model\"\n",
        )
        .unwrap();

        let store = rpi_config::WorkspaceStore::from_home(&rpi_home);
        store
            .set_trusted(&ws, rpi_policy::WorkspaceTrust::Trusted)
            .unwrap();

        let host_cfg = HostConfig::load(Some(&rpi_home), None).unwrap();
        let host = ServerHost::from_host_config(
            host_cfg,
            BootstrapOverrides {
                cwd: Some(ws.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let session = host
            .core()
            .create_session(rpi_protocol::CreateSessionRequest {
                cwd: Some(ws.to_string_lossy().into_owned()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(session.model.provider.as_deref(), Some("local"));
        assert_eq!(session.model.id, "m1");
        host.shutdown().await.unwrap();
    }

    #[test]
    fn assemble_fails_closed_when_session_dir_cannot_be_resolved() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("repo");
        fs::create_dir_all(&ws).unwrap();
        let explicit_cfg = tmp.path().join("explicit.toml");
        fs::write(
            &explicit_cfg,
            r#"
[providers.local]
api = "openai-chat"
base_url = "http://127.0.0.1:8000/v1"
models = ["m1"]
"#,
        )
        .unwrap();
        let host_cfg = HostConfig::load(None, Some(&explicit_cfg)).unwrap();

        let err = assemble_from_host_config_with_env(
            host_cfg,
            &BootstrapOverrides {
                cwd: Some(ws),
                ..Default::default()
            },
            |_| None,
        )
        .unwrap_err();
        assert!(matches!(err, StartupError::InvalidConfig(msg) if msg.contains("session_dir")));
    }
}
