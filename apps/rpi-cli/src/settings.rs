use crate::args::Args;
use rpi_ai::{ApiKind, Auth, Client, Model, ProviderConfig, Secret};
use rpi_harness::{SessionSettings, mcp::McpServerConfig};
use serde::Deserialize;
use std::{collections::BTreeMap, fs, path::PathBuf, time::Duration};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    api: ApiKind,
    base_url: String,
    model: String,
    api_key: Option<String>,
    #[serde(default = "default_tokens")]
    max_tokens: u32,
    context_budget: Option<usize>,
    #[serde(default)]
    auto_compact: bool,
    #[serde(default)]
    model_retries: usize,
    #[serde(default)]
    skill_directories: Vec<PathBuf>,
    #[serde(default)]
    template_directories: Vec<PathBuf>,
    #[serde(default)]
    mcp_servers: Vec<McpConfig>,
    builtin_tools: Option<Vec<rpi_harness::tools::BuiltinTool>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct McpConfig {
    name: String,
    command: String,
    #[serde(default)]
    args: Vec<String>,
    cwd: Option<PathBuf>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    timeout_seconds: Option<u64>,
}

pub(crate) struct Loaded {
    pub client: Client,
    pub model: Model,
    pub settings: SessionSettings,
    pub mcp_servers: Vec<McpServerConfig>,
}

fn default_tokens() -> u32 {
    4096
}

pub(crate) fn load(args: &Args) -> Result<Loaded, Box<dyn std::error::Error>> {
    let cwd = args
        .cwd
        .clone()
        .unwrap_or_else(|| PathBuf::from("."))
        .canonicalize()?;
    // Explicit config paths are relative to the invoking process, not --cwd.
    let config_path = args
        .config
        .clone()
        .unwrap_or_else(|| cwd.join("agent.local.json"));
    let mut config: Config =
        serde_json::from_str(&fs::read_to_string(&config_path).map_err(|e| {
            std::io::Error::new(e.kind(), format!("{}: {e}", config_path.display()))
        })?)?;
    if let Some(api) = &args.api {
        config.api = serde_json::from_value(serde_json::Value::String(api.clone()))?;
    }
    if let Some(model) = &args.model {
        config.model.clone_from(model);
    }
    if let Some(url) = &args.base_url {
        config.base_url.clone_from(url);
    }
    if let Some(tokens) = args.max_tokens {
        config.max_tokens = tokens;
    }
    let auth = match config.api_key {
        Some(key) => match config.api {
            ApiKind::OpenAiChat => Auth::Bearer(Secret::new(key)),
            ApiKind::AnthropicMessages => Auth::ApiKeyHeader {
                name: "x-api-key".into(),
                value: Secret::new(key),
            },
        },
        None => Auth::None,
    };
    let mut model = Model::new("local", config.model, config.api);
    model.capabilities.tool_calling = true;
    model.max_output_tokens = Some(config.max_tokens);
    let client = Client::builder()
        .provider(ProviderConfig::new("local", config.base_url, auth))
        .model(model.clone())
        .build()?;
    let mut settings = SessionSettings::new(cwd);
    if let Some(tools) = args.tools.clone().or(config.builtin_tools) {
        settings.builtin_tools = tools;
    }
    if let Some(limit) = args.max_requests {
        settings.max_model_requests = limit;
    }
    if let Some(seconds) = args.bash_timeout {
        settings.bash_timeout = Duration::from_secs(seconds);
    }
    settings.context_budget = config.context_budget;
    settings.auto_compact = config.auto_compact;
    settings.model_retries = args.model_retries.unwrap_or(config.model_retries);
    settings.skill_directories = config.skill_directories;
    settings.template_directories = config.template_directories;
    let mcp_servers = config
        .mcp_servers
        .into_iter()
        .map(|config| {
            let mut server = McpServerConfig::new(config.name, config.command);
            server.args = config.args;
            server.cwd = Some(
                config
                    .cwd
                    .map_or_else(|| settings.cwd.clone(), |path| settings.cwd.join(path)),
            );
            server.env = config.env;
            if let Some(seconds) = config.timeout_seconds {
                server.timeout = Duration::from_secs(seconds);
            }
            server
        })
        .collect();
    Ok(Loaded {
        client,
        model,
        settings,
        mcp_servers,
    })
}
