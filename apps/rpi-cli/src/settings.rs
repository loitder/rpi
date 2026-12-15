use crate::args::Overrides;
use anyhow::Context;
use rpi_ai::{
    ApiKind, Auth, Client, Model, ProviderOptions, ReasoningLevel, RequestOptions, Secret,
};
use rpi_harness::{WorkspaceOptions, mcp::McpServerOptions};
use serde::Deserialize;
use std::{collections::BTreeMap, fs, path::PathBuf, time::Duration};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    #[serde(default)]
    permissions: rpi_harness::PermissionOptions,
    api: ApiKind,
    base_url: String,
    model: String,
    api_key: Option<String>,
    #[serde(default = "default_tokens")]
    max_tokens: u32,
    reasoning: Option<ReasoningLevel>,
    reasoning_capable: Option<bool>,
    max_steps: Option<usize>,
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
    pub request_options: RequestOptions,
    pub settings: WorkspaceOptions,
    pub mcp_servers: Vec<McpServerOptions>,
}

fn default_tokens() -> u32 {
    4096
}

pub(crate) fn load(args: &Overrides) -> anyhow::Result<Loaded> {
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
    let mut config: Config = serde_json::from_str(
        &fs::read_to_string(&config_path)
            .with_context(|| format!("reading {}", config_path.display()))?,
    )
    .with_context(|| format!("parsing {}", config_path.display()))?;
    if let Some(api) = args.api {
        config.api = api.into();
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
    let reasoning = args.reasoning.map(Into::into).or(config.reasoning);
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
    model.capabilities.reasoning = config.reasoning_capable.unwrap_or(false) || reasoning.is_some();
    model.max_output_tokens = Some(config.max_tokens);
    let request_options = RequestOptions {
        max_tokens: Some(config.max_tokens),
        reasoning,
        ..Default::default()
    };
    let client = Client::builder()
        .provider(ProviderOptions::new("local", config.base_url, auth))
        .model(model.clone())
        .build()?;
    let mut settings = WorkspaceOptions::new(cwd);
    settings.permissions = config.permissions;
    if let Some(mode) = args.approval {
        settings.permissions.mode = mode.into();
    }
    if let Some(tools) = args
        .tools
        .as_ref()
        .map(|tools| tools.0.clone())
        .or(config.builtin_tools)
    {
        settings.builtin_tools = tools;
    }
    if let Some(limit) = args.max_steps.or(config.max_steps) {
        settings.max_steps = limit;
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
            let mut server = McpServerOptions::new(config.name, config.command);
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
        request_options,
        settings,
        mcp_servers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::Args;
    use clap::Parser;
    use serde_json::json;

    #[test]
    fn omitted_cli_overrides_preserve_file_settings() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("agent.local.json"),
            json!({
                "api":"anthropic-messages", "base_url":"http://127.0.0.1:1", "model":"configured",
                "max_tokens":1234, "max_steps":18, "reasoning":"high", "model_retries":7,
                "builtin_tools":["ls"], "context_budget":9000,
            })
            .to_string(),
        )
        .unwrap();
        let args = Args::try_parse_from([
            std::ffi::OsStr::new("rpi"),
            "--cwd".as_ref(),
            root.path().as_os_str(),
        ])
        .unwrap();
        let loaded = load(&args.overrides).unwrap();
        assert_eq!(loaded.model.key.id, "configured");
        assert_eq!(loaded.model.api, ApiKind::AnthropicMessages);
        assert_eq!(loaded.model.max_output_tokens, Some(1234));
        assert!(loaded.model.capabilities.reasoning);
        assert_eq!(loaded.request_options.reasoning, Some(ReasoningLevel::High));
        assert_eq!(loaded.settings.max_steps, 18);
        assert_eq!(loaded.settings.model_retries, 7);
        assert_eq!(loaded.settings.context_budget, Some(9000));
        assert_eq!(
            loaded.settings.builtin_tools,
            vec![rpi_harness::tools::BuiltinTool::Ls]
        );
    }
}
