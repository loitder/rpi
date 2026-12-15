use clap::{Parser, Subcommand, ValueEnum};
use rpi_ai::{ApiKind, ReasoningLevel};
use rpi_harness::tools::BuiltinTool;
use rpi_server::ListenAddr;
use std::path::PathBuf;

/// Local coding sessions with persistent history and interactive control.
#[derive(Debug, Parser)]
#[command(
    name = "rpi",
    version,
    after_help = "Text entered during a run steers it; /follow-up queues input.\nExit status: 0 completed, 1 failed, 2 invalid arguments, 130 cancelled.\nLocal tools run with your user permissions; cwd is not a sandbox."
)]
pub(crate) struct Args {
    /// Optional subcommand (for example `rpi serve` or `rpi serve openapi`)
    #[command(subcommand)]
    pub command: Option<SubCommand>,
    /// Run one task and print its final answer
    #[arg(short = 'p', long = "print", value_parser = nonblank)]
    pub prompt: Option<String>,
    /// Resume a saved session ID
    #[arg(long, value_parser = nonblank)]
    pub resume: Option<String>,
    /// Session logs (default: `<cwd>/.rpi/sessions`)
    #[arg(long)]
    pub session_dir: Option<PathBuf>,
    /// Emit newline-delimited JSON events on stdout
    #[arg(long)]
    pub json: bool,
    /// Full-screen interface (requires terminal stdin and stdout)
    #[arg(long, conflicts_with_all = ["json", "prompt"])]
    pub tui: bool,
    #[command(flatten)]
    pub overrides: Overrides,
    /// Show tool progress, thinking, and per-step usage on stderr
    #[arg(short, long)]
    pub verbose: bool,
}

#[derive(Debug, Subcommand)]
pub(crate) enum SubCommand {
    /// Start the unified HTTP REST + SSE control-plane server or export its OpenAPI 3.1 contract
    Serve(ServeArgs),
}

#[derive(Debug, clap::Args)]
pub(crate) struct ServeArgs {
    /// Server utility subcommand (for example `rpi serve openapi`)
    #[command(subcommand)]
    pub command: Option<ServeCommand>,
    /// Listen address (`127.0.0.1:4096` or `unix:///path/to/rpi.sock`)
    #[arg(long, default_value = "127.0.0.1:4096")]
    pub listen: ListenAddr,
    /// JSON configuration (default: `<cwd>/agent.local.json`)
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Default workspace directory (default: current directory)
    #[arg(long)]
    pub cwd: Option<PathBuf>,
    /// Bearer token for `/v1/*` and `/openapi.json` (mandatory on non-loopback TCP; falls back to `RPI_SERVER_TOKEN`)
    #[arg(long)]
    pub token: Option<String>,
    /// Allowed workspace root directories (repeatable or comma-separated)
    #[arg(long = "allowed-roots", value_delimiter = ',')]
    pub allowed_roots: Vec<PathBuf>,
    /// Allowed browser `Origin` headers (repeatable or comma-separated)
    #[arg(long = "allowed-origins", value_delimiter = ',')]
    pub allowed_origins: Vec<String>,
    /// Unload idle sessions with zero active SSE subscribers after N seconds
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    pub idle_unload_seconds: Option<u64>,
    /// Session logs directory (default: `<cwd>/.rpi/sessions`)
    #[arg(long)]
    pub session_dir: Option<PathBuf>,
    /// Allow clients to request `auto_approve` permission mode
    #[arg(long)]
    pub allow_auto_approve: bool,
}

#[derive(Debug, Subcommand)]
pub(crate) enum ServeCommand {
    /// Export the OpenAPI 3.1 JSON specification without starting a server
    Openapi {
        /// Destination file path (prints pretty JSON to stdout when omitted)
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

#[derive(Debug, clap::Args)]
pub(crate) struct Overrides {
    /// Tool approvals: ask, never, or explicit default auto-approval
    #[arg(long, value_enum)]
    pub approval: Option<Approval>,
    /// Workspace directory (default: current directory)
    #[arg(long)]
    pub cwd: Option<PathBuf>,
    /// JSON configuration (default: `<cwd>/agent.local.json`)
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Override configured model
    #[arg(long)]
    pub model: Option<String>,
    /// Override configured endpoint
    #[arg(long)]
    pub base_url: Option<String>,
    /// Override configured API protocol
    #[arg(long, value_enum)]
    pub api: Option<Api>,
    /// Override maximum response tokens
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub max_tokens: Option<u32>,
    /// Model reasoning effort: low, medium, or high
    #[arg(long, value_enum)]
    pub reasoning: Option<Reasoning>,
    /// Maximum model-inference + tool steps per run (default: 32)
    #[arg(long, value_parser = positive::<usize>)]
    pub max_steps: Option<usize>,
    /// Retry transient model failures up to N times per step (default: 0)
    #[arg(long)]
    pub model_retries: Option<usize>,
    /// Maximum seconds per shell command (default: 120)
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    pub bash_timeout: Option<u64>,
    /// Builtins: read,edit,write,bash,grep,find,ls; empty disables all
    #[arg(long, value_parser = tools)]
    pub tools: Option<Tools>,
}

pub(crate) struct Launch {
    pub mode: Mode,
    pub overrides: Overrides,
    pub resume: Option<String>,
    pub session_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum Api {
    OpenaiChat,
    AnthropicMessages,
}

impl From<Api> for ApiKind {
    fn from(api: Api) -> Self {
        match api {
            Api::OpenaiChat => Self::OpenAiChat,
            Api::AnthropicMessages => Self::AnthropicMessages,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum Reasoning {
    Low,
    Medium,
    High,
}

impl From<Reasoning> for ReasoningLevel {
    fn from(level: Reasoning) -> Self {
        match level {
            Reasoning::Low => Self::Low,
            Reasoning::Medium => Self::Medium,
            Reasoning::High => Self::High,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Output {
    pub json: bool,
    pub verbose: bool,
}

#[derive(Debug)]
pub(crate) enum Mode {
    Print { prompt: String, output: Output },
    Lines { output: Output, interactive: bool },
    Tui,
}

impl Args {
    pub fn launch(self, interactive: bool) -> Launch {
        let output = Output {
            json: self.json,
            verbose: self.verbose,
        };
        let mode = if let Some(prompt) = self.prompt {
            Mode::Print { prompt, output }
        } else if self.tui {
            Mode::Tui
        } else {
            Mode::Lines {
                output,
                interactive,
            }
        };
        Launch {
            mode,
            overrides: self.overrides,
            resume: self.resume,
            session_dir: self.session_dir,
        }
    }
}

pub(crate) fn nonblank(text: &str) -> Result<String, String> {
    if text.trim().is_empty() {
        Err("requires nonblank text".into())
    } else {
        Ok(text.into())
    }
}

fn positive<T: std::str::FromStr + Default + PartialEq>(text: &str) -> Result<T, String> {
    text.parse()
        .ok()
        .filter(|v| *v != T::default())
        .ok_or_else(|| "requires a positive integer".into())
}

// A wrapper is necessary because clap treats Vec<T> as repeated individual values.
#[derive(Debug, Clone)]
pub(crate) struct Tools(pub Vec<BuiltinTool>);

fn tools(text: &str) -> Result<Tools, String> {
    let mut tools = Vec::new();
    for name in text
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        let tool =
            serde_json::from_value(serde_json::Value::String(name.into())).map_err(|_| {
                format!("unknown builtin tool: {name}; use read,edit,write,bash,grep,find,ls")
            })?;
        if tools.contains(&tool) {
            return Err("--tools must not contain duplicate names".into());
        }
        tools.push(tool);
    }
    Ok(Tools(tools))
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum Approval {
    Ask,
    Never,
    AutoApprove,
}

impl From<Approval> for rpi_harness::ApprovalMode {
    fn from(value: Approval) -> Self {
        match value {
            Approval::Ask => Self::Ask,
            Approval::Never => Self::Never,
            Approval::AutoApprove => Self::AutoApprove,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrides_remain_optional_and_tools_accept_empty_or_trimmed_sets() {
        let args = Args::try_parse_from(["rpi"]).unwrap();
        assert!(
            args.overrides.api.is_none()
                && args.overrides.max_tokens.is_none()
                && args.overrides.reasoning.is_none()
                && args.overrides.model_retries.is_none()
        );
        assert!(
            args.overrides.tools.is_none()
                && args.overrides.max_steps.is_none()
                && args.overrides.bash_timeout.is_none()
        );
        let args = Args::try_parse_from([
            "rpi",
            "--tools=",
            "--model-retries=0",
            "--reasoning=medium",
            "--max-steps=12",
        ])
        .unwrap();
        assert!(args.overrides.tools.unwrap().0.is_empty());
        assert_eq!(args.overrides.model_retries, Some(0));
        assert!(matches!(args.overrides.reasoning, Some(Reasoning::Medium)));
        assert_eq!(args.overrides.max_steps, Some(12));
        let args = Args::try_parse_from(["rpi", "--tools", " read, bash,ls "]).unwrap();
        assert_eq!(args.overrides.tools.unwrap().0.len(), 3);
    }

    #[test]
    fn invalid_values_conflicts_and_repeated_scalars_are_argument_errors() {
        for flags in [
            vec!["--max-tokens=0"],
            vec!["--max-tokens=4294967296"],
            vec!["--max-steps=0"],
            vec!["--max-steps=-1"],
            vec!["--bash-timeout=0"],
            vec!["--model-retries=-1"],
            vec!["--resume=  "],
            vec!["--print=\n"],
            vec!["--tools=read,read"],
            vec!["--tools=unknown"],
            vec!["--model=one", "--model=two"],
            vec!["--tools=read", "--tools=bash"],
            vec!["--tui", "--json"],
            vec!["--tui", "--print=task"],
        ] {
            let error = Args::try_parse_from(std::iter::once("rpi").chain(flags.iter().copied()))
                .unwrap_err();
            assert_eq!(error.exit_code(), 2, "flags {flags:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn paths_preserve_non_unicode_operating_system_values() {
        use std::{ffi::OsString, os::unix::ffi::OsStringExt};
        let path = OsString::from_vec(b"path-\xff".to_vec());
        let args = Args::try_parse_from([
            OsString::from("rpi"),
            "--cwd".into(),
            path.clone(),
            "--config".into(),
            path.clone(),
            "--session-dir".into(),
            path.clone(),
        ])
        .unwrap();
        assert_eq!(args.overrides.cwd, Some(PathBuf::from(&path)));
        assert_eq!(args.overrides.config, Some(PathBuf::from(&path)));
        assert_eq!(args.session_dir, Some(PathBuf::from(path)));
    }
}
