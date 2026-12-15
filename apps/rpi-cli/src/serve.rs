use crate::{
    args::{Overrides, ServeArgs, ServeCommand},
    settings,
};
use anyhow::Context;
use rpi_agent::CancellationToken;
use rpi_ai::{
    ApiKind, Auth, Client, Model, ProviderOptions, ReasoningLevel, RequestOptions, Secret,
};
use rpi_harness::{
    PermissionOptions, mcp::McpConnection, mcp::McpServerOptions, tools::BuiltinTool,
};
use rpi_server::{
    AuthConfig, AuthToken, HttpServer, IdleUnloadConfig, ModelProfile, ModelRegistry,
    PolicyCeiling, ServerConfig, ServerCore, openapi_doc,
};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
    time::Duration,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MultiModelServerConfig {
    models: Vec<ModelEntryConfig>,
    default_model: Option<String>,
    #[serde(default)]
    permissions: PermissionOptions,
    #[serde(default)]
    allow_auto_approve: bool,
    #[serde(default)]
    allowed_roots: Vec<PathBuf>,
    #[serde(default)]
    allowed_origins: Vec<String>,
    token: Option<String>,
    idle_unload_seconds: Option<u64>,
    max_steps: Option<usize>,
    #[serde(default)]
    model_retries: usize,
    context_budget: Option<usize>,
    #[serde(default)]
    auto_compact: bool,
    #[serde(default)]
    skill_directories: Vec<PathBuf>,
    #[serde(default)]
    template_directories: Vec<PathBuf>,
    builtin_tools: Option<Vec<BuiltinTool>>,
    #[serde(default)]
    mcp_servers: Vec<McpEntryConfig>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelEntryConfig {
    id: Option<String>,
    #[serde(default = "default_provider")]
    provider: String,
    api: ApiKind,
    base_url: String,
    model: String,
    api_key: Option<String>,
    #[serde(default = "default_tokens")]
    max_tokens: u32,
    context_window: Option<u32>,
    reasoning: Option<ReasoningLevel>,
    reasoning_capable: Option<bool>,
    #[serde(default)]
    image_input: bool,
    #[serde(default)]
    is_default: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct McpEntryConfig {
    name: String,
    command: String,
    #[serde(default)]
    args: Vec<String>,
    cwd: Option<PathBuf>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    timeout_seconds: Option<u64>,
}

fn default_provider() -> String {
    "local".into()
}

fn default_tokens() -> u32 {
    4096
}

pub(crate) async fn run(args: ServeArgs) -> anyhow::Result<ExitCode> {
    if let Some(ServeCommand::Openapi { out }) = args.command {
        export_openapi(out.as_deref())?;
        return Ok(ExitCode::SUCCESS);
    }

    let cwd = args
        .cwd
        .clone()
        .unwrap_or_else(|| PathBuf::from("."))
        .canonicalize()
        .context("resolving --cwd")?;
    let config_path = args
        .config
        .clone()
        .unwrap_or_else(|| cwd.join("agent.local.json"));

    let (mut server_config, registry, mcp_servers) = load_server_config(&args, &cwd, &config_path)?;

    let mut connections = Vec::new();
    for mcp in mcp_servers {
        let conn = McpConnection::connect(mcp, CancellationToken::new()).await?;
        let ext = conn.extension(CancellationToken::new()).await?;
        server_config.extensions.push(ext);
        connections.push(conn);
    }

    let core = Arc::new(ServerCore::new(server_config, registry)?);
    let server = HttpServer::bind(Arc::clone(&core)).await?;
    eprintln!("rpi-server listening on {}", server.local_addr());

    let serve_result = server.serve_with_shutdown(shutdown_signal()).await;

    let mut first_mcp_err = None;
    for conn in &connections {
        if let Err(err) = conn.close().await {
            first_mcp_err.get_or_insert(err);
        }
    }

    serve_result?;
    if let Some(err) = first_mcp_err {
        return Err(err.into());
    }
    Ok(ExitCode::SUCCESS)
}

pub(crate) fn export_openapi(out: Option<&Path>) -> anyhow::Result<()> {
    let doc = openapi_doc();
    let json = serde_json::to_string_pretty(&doc).context("serializing OpenAPI 3.1 document")?;
    if let Some(path) = out {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        fs::write(path, format!("{json}\n"))
            .with_context(|| format!("writing {}", path.display()))?;
    } else {
        println!("{json}");
    }
    Ok(())
}

fn load_server_config(
    args: &ServeArgs,
    cwd: &Path,
    config_path: &Path,
) -> anyhow::Result<(ServerConfig, ModelRegistry, Vec<McpServerOptions>)> {
    let raw = fs::read_to_string(config_path)
        .with_context(|| format!("reading {}", config_path.display()))?;
    let raw_value: serde_json::Value =
        serde_json::from_str(&raw).with_context(|| format!("parsing {}", config_path.display()))?;

    let session_dir = args
        .session_dir
        .clone()
        .unwrap_or_else(|| cwd.join(".rpi/sessions"));

    let cli_token = args
        .token
        .clone()
        .or_else(|| std::env::var("RPI_SERVER_TOKEN").ok())
        .filter(|s| !s.trim().is_empty());

    if raw_value
        .as_object()
        .is_some_and(|obj| obj.contains_key("models"))
    {
        let cfg: MultiModelServerConfig = serde_json::from_value(raw_value)
            .with_context(|| format!("parsing multi-model config {}", config_path.display()))?;
        if cfg.models.is_empty() {
            anyhow::bail!("server config `models` list must contain at least one model profile");
        }
        let mut registry = ModelRegistry::new();
        for entry in cfg.models {
            let auth = match entry.api_key {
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
                reasoning: entry.reasoning,
                ..Default::default()
            };
            let client = Client::builder()
                .provider(ProviderOptions::new(entry.provider, entry.base_url, auth))
                .model(model.clone())
                .build()?;
            let profile_id = entry.id.unwrap_or_else(|| model.key.id.clone());
            let is_default = entry.is_default
                || cfg
                    .default_model
                    .as_deref()
                    .is_some_and(|default_id| default_id == profile_id);
            let mut profile = ModelProfile::new(model, client)
                .with_id(profile_id)
                .with_default_options(request_options);
            if is_default {
                profile = profile.as_default();
            }
            registry.register(profile);
        }

        let token = cli_token
            .or(cfg.token)
            .filter(|s| !s.trim().is_empty())
            .map(AuthToken::new);
        let allowed_roots = if !args.allowed_roots.is_empty() {
            args.allowed_roots.clone()
        } else {
            cfg.allowed_roots
        };
        let allowed_origins = if !args.allowed_origins.is_empty() {
            args.allowed_origins.clone()
        } else {
            cfg.allowed_origins
        };
        let idle_timeout = args
            .idle_unload_seconds
            .or(cfg.idle_unload_seconds)
            .map(Duration::from_secs);

        let mut server_config = ServerConfig::new(cwd, session_dir);
        server_config.listen = args.listen.clone();
        server_config.auth = AuthConfig {
            token,
            allowed_origins,
        };
        server_config.allowed_roots = allowed_roots;
        server_config.policy_ceiling = PolicyCeiling {
            permissions: cfg.permissions,
            allow_auto_approve: args.allow_auto_approve || cfg.allow_auto_approve,
        };
        if let Some(tools) = cfg.builtin_tools {
            server_config.default_builtin_tools = tools;
        }
        if let Some(max_steps) = cfg.max_steps {
            server_config.default_max_steps = max_steps;
        }
        server_config.default_model_retries = cfg.model_retries;
        server_config.default_context_budget = cfg.context_budget;
        server_config.default_auto_compact = cfg.auto_compact;
        server_config.skill_directories = cfg.skill_directories;
        server_config.template_directories = cfg.template_directories;
        server_config.idle_unload = IdleUnloadConfig {
            idle_timeout,
            ..IdleUnloadConfig::default()
        };

        let mcp_servers = cfg
            .mcp_servers
            .into_iter()
            .map(|entry| {
                let mut server = McpServerOptions::new(entry.name, entry.command);
                server.args = entry.args;
                server.cwd = Some(
                    entry
                        .cwd
                        .map_or_else(|| cwd.to_path_buf(), |path| cwd.join(path)),
                );
                server.env = entry.env;
                if let Some(seconds) = entry.timeout_seconds {
                    server.timeout = Duration::from_secs(seconds);
                }
                server
            })
            .collect();

        Ok((server_config, registry, mcp_servers))
    } else {
        // Reuse existing single-model `agent.local.json` loader.
        let overrides = Overrides {
            approval: None,
            cwd: Some(cwd.to_path_buf()),
            config: Some(config_path.to_path_buf()),
            model: None,
            base_url: None,
            api: None,
            max_tokens: None,
            reasoning: None,
            max_steps: None,
            model_retries: None,
            bash_timeout: None,
            tools: None,
        };
        let loaded = settings::load(&overrides)?;
        let mut registry = ModelRegistry::new();
        registry.register(
            ModelProfile::new(loaded.model, loaded.client)
                .with_default_options(loaded.request_options)
                .as_default(),
        );

        let mut server_config = ServerConfig::new(loaded.settings.cwd, session_dir);
        server_config.listen = args.listen.clone();
        server_config.auth = AuthConfig {
            token: cli_token.map(AuthToken::new),
            allowed_origins: args.allowed_origins.clone(),
        };
        server_config.allowed_roots = args.allowed_roots.clone();
        server_config.policy_ceiling = PolicyCeiling {
            permissions: loaded.settings.permissions,
            allow_auto_approve: args.allow_auto_approve,
        };
        server_config.default_builtin_tools = loaded.settings.builtin_tools;
        server_config.default_max_steps = loaded.settings.max_steps;
        server_config.default_model_retries = loaded.settings.model_retries;
        server_config.default_bash_timeout = loaded.settings.bash_timeout;
        server_config.default_context_budget = loaded.settings.context_budget;
        server_config.default_auto_compact = loaded.settings.auto_compact;
        server_config.skill_directories = loaded.settings.skill_directories;
        server_config.template_directories = loaded.settings.template_directories;
        server_config.idle_unload = IdleUnloadConfig {
            idle_timeout: args.idle_unload_seconds.map(Duration::from_secs),
            ..IdleUnloadConfig::default()
        };

        Ok((server_config, registry, loaded.mcp_servers))
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sigterm) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            let _ = sigterm.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::Args;
    use clap::Parser;

    #[test]
    fn serve_openapi_exports_valid_openapi_3_1_file_without_model_config() {
        let dir = tempfile::tempdir().unwrap();
        let out_path = dir.path().join("openapi.json");
        let parsed = Args::try_parse_from([
            "rpi",
            "serve",
            "openapi",
            "--out",
            out_path.to_str().unwrap(),
        ])
        .unwrap();
        let Some(crate::args::SubCommand::Serve(serve_args)) = parsed.command else {
            panic!("expected serve subcommand");
        };
        let Some(ServeCommand::Openapi { out }) = serve_args.command else {
            panic!("expected openapi subcommand");
        };
        export_openapi(out.as_deref()).unwrap();

        let text = fs::read_to_string(&out_path).unwrap();
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(json["openapi"], "3.1.0");
        assert!(json["paths"]["/v1/sessions"].is_object());
        assert!(json["paths"]["/v1/sessions/{sessionId}/runs"].is_object());
        assert!(json["paths"]["/v1/approvals/{approvalId}/reply"].is_object());
        assert!(json["paths"]["/v1/events"].is_object());
    }

    #[test]
    fn serve_cli_parses_tcp_unix_token_roots_and_idle_flags() {
        let args = Args::try_parse_from([
            "rpi",
            "serve",
            "--listen",
            "unix:///tmp/rpi-test.sock",
            "--token",
            "secret-token",
            "--allowed-roots",
            "/tmp/a,/tmp/b",
            "--idle-unload-seconds",
            "600",
            "--allow-auto-approve",
        ])
        .unwrap();
        let Some(crate::args::SubCommand::Serve(serve)) = args.command else {
            panic!("expected serve subcommand");
        };
        assert_eq!(
            serve.listen,
            rpi_server::ListenAddr::Unix(PathBuf::from("/tmp/rpi-test.sock"))
        );
        assert_eq!(serve.token.as_deref(), Some("secret-token"));
        assert_eq!(
            serve.allowed_roots,
            vec![PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b")]
        );
        assert_eq!(serve.idle_unload_seconds, Some(600));
        assert!(serve.allow_auto_approve);
    }
}
