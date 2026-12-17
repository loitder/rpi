use clap::{Parser, Subcommand, ValueEnum};
use rpi_protocol::{ItemId, PermissionModeDto, ReasoningEffort, SessionId};
use rpi_server::ListenAddr;
use std::path::PathBuf;

/// Coding agent CLI with full-screen TUI, headless runner, and control-plane server.
#[derive(Debug, Parser)]
#[command(
    name = "rpi",
    version,
    after_help = "Exit status: 0 completed, 1 failed, 2 invalid arguments, 130 cancelled.\nLocal tools run with your user permissions; cwd is not a sandbox."
)]
pub(crate) struct Args {
    /// Optional subcommand (`run`, `attach`, `serve`, `session`, `config`, `policy`)
    #[command(subcommand)]
    pub command: Option<SubCommand>,
    /// Connection and local host options (used by default TUI mode)
    #[command(flatten)]
    pub connect: ConnectArgs,
    /// Session creation and selection options (used by default TUI mode)
    #[command(flatten)]
    pub session: SessionArgs,
}

/// Orthogonal top-level subcommands.
#[derive(Debug, Subcommand)]
pub(crate) enum SubCommand {
    /// Run a single prompt headlessly (suitable for scripts, pipes, and CI)
    Run(RunSubcommand),
    /// Attach the full-screen TUI to an existing `rpi-server` (`http://`, `https://`, or `unix://`)
    Attach(AttachArgs),
    /// Start the unified HTTP REST + SSE control-plane server or export its OpenAPI 3.1 contract
    Serve(ServeArgs),
    /// Manage persisted and loaded sessions via the control plane
    Session(SessionSubcommand),
    /// Inspect loaded `config.toml` files and effective (redacted) configuration
    Config(ConfigArgs),
    /// Inspect and dry-run permission policies offline
    Policy(PolicySubcommand),
}

/// Connection and local embedded-host options shared by `rpi`, `rpi run`, and `rpi session`.
#[derive(Debug, Clone, Default, clap::Args)]
pub(crate) struct ConnectArgs {
    /// Remote `rpi-server` endpoint (`http://`, `https://`, or `unix://`); local embedded when omitted
    #[arg(long, env = "RPI_SERVER", value_parser = nonblank)]
    pub server: Option<String>,
    /// Bearer token for authenticating with `--server`
    #[arg(long, env = "RPI_SERVER_TOKEN", value_parser = nonblank)]
    pub token: Option<String>,
    /// Working directory for sessions (default: current directory)
    #[arg(short = 'C', long)]
    pub cwd: Option<PathBuf>,
    /// Path to `config.toml` configuration override (local embedded mode only)
    #[arg(long, env = "RPI_CONFIG")]
    pub config: Option<PathBuf>,
    /// Persisted session log directory (local embedded mode only; default: `<cwd>/.rpi/sessions`)
    #[arg(long)]
    pub session_dir: Option<PathBuf>,
}

/// Session selection and initial option overrides shared by `rpi`, `rpi run`, and `rpi attach`.
#[derive(Debug, Clone, Default, clap::Args)]
pub(crate) struct SessionArgs {
    /// Resume an existing session by ID (`ses_*`)
    #[arg(
        short = 'r',
        long,
        value_name = "SESSION_ID",
        value_parser = nonblank,
        conflicts_with = "continue_session"
    )]
    pub resume: Option<String>,
    /// Continue the most recently updated session in the current working directory
    #[arg(short = 'c', long = "continue", conflicts_with = "resume")]
    pub continue_session: bool,
    /// Model profile identifier (`<provider>/<model>`) configured on the server or in `config.toml`
    #[arg(short = 'm', long, value_name = "MODEL_ID", value_parser = nonblank)]
    pub model: Option<String>,
    /// Model reasoning effort: low, medium, or high
    #[arg(long, value_enum)]
    pub reasoning: Option<Reasoning>,
    /// Maximum model-inference + tool steps per run
    #[arg(long, value_parser = positive::<usize>)]
    pub max_steps: Option<usize>,
    /// Tool permission mode: read-only, auto, or full-access
    #[arg(long, value_enum)]
    pub approval: Option<Approval>,
}

/// Arguments for `rpi run`.
#[derive(Debug, clap::Args)]
pub(crate) struct RunSubcommand {
    #[command(flatten)]
    pub connect: ConnectArgs,
    #[command(flatten)]
    pub session: SessionArgs,
    #[command(flatten)]
    pub run: RunArgs,
}

/// Execution and output options specific to `rpi run`.
#[derive(Debug, clap::Args)]
pub(crate) struct RunArgs {
    /// Prompt text to execute (pass `-` or omit with piped stdin to read from stdin)
    pub prompt: Option<String>,
    /// Emit newline-delimited raw `rpi_protocol::ServerEvent` JSON frames on stdout
    #[arg(long)]
    pub json: bool,
    /// Show reasoning, tool details, and per-step token usage on stderr
    #[arg(short, long)]
    pub verbose: bool,
}

/// Arguments for `rpi attach <TARGET>`.
#[derive(Debug, clap::Args)]
pub(crate) struct AttachArgs {
    /// Remote `rpi-server` endpoint (`http://`, `https://`, or `unix://`)
    #[arg(value_name = "TARGET", value_parser = nonblank)]
    pub target: String,
    /// Bearer token for authenticating with the server
    #[arg(long, env = "RPI_SERVER_TOKEN", value_parser = nonblank)]
    pub token: Option<String>,
    /// Working directory for newly created or continued sessions
    #[arg(short = 'C', long)]
    pub cwd: Option<PathBuf>,
    #[command(flatten)]
    pub session: SessionArgs,
}

/// Arguments for `rpi serve`.
#[derive(Debug, clap::Args)]
pub(crate) struct ServeArgs {
    /// Server utility subcommand (for example `rpi serve openapi`)
    #[command(subcommand)]
    pub command: Option<ServeCommand>,
    /// Listen address (`host:port` or `unix:///path/to/rpi.sock`)
    #[arg(long)]
    pub listen: Option<ListenAddr>,
    /// Path to `config.toml` configuration override
    #[arg(long, env = "RPI_CONFIG")]
    pub config: Option<PathBuf>,
    /// Default workspace directory (default: current directory)
    #[arg(short = 'C', long)]
    pub cwd: Option<PathBuf>,
    /// Session logs directory (default: `<cwd>/.rpi/sessions`)
    #[arg(long)]
    pub session_dir: Option<PathBuf>,
    /// Bearer token for `/v1/*` and `/openapi.json` (mandatory on non-loopback TCP)
    #[arg(long, env = "RPI_SERVER_TOKEN")]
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
    /// Allow clients to request `full_access` permission mode
    #[arg(long)]
    pub allow_full_access: bool,
}

/// Utility subcommands under `rpi serve`.
#[derive(Debug, Subcommand)]
pub(crate) enum ServeCommand {
    /// Export the OpenAPI 3.1 JSON specification without starting a server
    Openapi {
        /// Destination file path (prints pretty JSON to stdout when omitted)
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

/// Arguments for `rpi session`.
#[derive(Debug, clap::Args)]
pub(crate) struct SessionSubcommand {
    #[command(flatten)]
    pub connect: ConnectArgs,
    #[command(subcommand)]
    pub action: SessionAction,
}

/// Control-plane session management actions under `rpi session`.
#[derive(Debug, Subcommand)]
pub(crate) enum SessionAction {
    /// List sessions (excludes archived sessions by default)
    Ls {
        /// Include archived sessions
        #[arg(long)]
        all: bool,
        /// Emit raw `ListPage<Session>` JSON
        #[arg(long)]
        json: bool,
    },
    /// Show the authoritative snapshot of a session
    Show {
        /// Session identifier (`ses_*`)
        session_id: SessionId,
        /// Emit raw `Session` JSON
        #[arg(long)]
        json: bool,
    },
    /// Fork a persisted session into a new independent child session
    Fork {
        /// Source session identifier (`ses_*`)
        session_id: SessionId,
        /// Inclusive item boundary to fork from (`itm_*`; defaults to active head)
        #[arg(long, value_name = "ITEM_ID")]
        from: Option<ItemId>,
        /// Optional title for the forked session
        #[arg(long)]
        title: Option<String>,
        /// Emit raw `Session` JSON
        #[arg(long)]
        json: bool,
    },
    /// Close and unload a loaded session
    Close {
        /// Session identifier (`ses_*`)
        session_id: SessionId,
        /// Force cancellation of an active run before closing
        #[arg(long)]
        force: bool,
        /// Emit raw `CloseSessionResponse` JSON
        #[arg(long)]
        json: bool,
    },
}

/// Arguments for `rpi config`.
#[derive(Debug, clap::Args)]
pub(crate) struct ConfigArgs {
    /// Path to explicit `config.toml` override
    #[arg(long, env = "RPI_CONFIG")]
    pub config: Option<PathBuf>,
    /// Workspace root and working directory (defaults to current directory)
    #[arg(short = 'C', long)]
    pub cwd: Option<PathBuf>,
    /// Simulate workspace as trusted (enables `.rpi/config.toml`)
    #[arg(long, conflicts_with = "untrusted")]
    pub trust: bool,
    /// Simulate workspace as untrusted (skips `.rpi/config.toml`)
    #[arg(long, conflicts_with = "trust")]
    pub untrusted: bool,
    /// Emit redacted configuration JSON on stdout
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `rpi policy`.
#[derive(Debug, clap::Args)]
pub(crate) struct PolicySubcommand {
    #[command(subcommand)]
    pub action: PolicyAction,
}

/// Offline policy diagnostic subcommands under `rpi policy`.
#[derive(Debug, Subcommand)]
pub(crate) enum PolicyAction {
    /// Dry-run a tool call against the policy engine and print the decision trace
    Check(PolicyCheckArgs),
    /// Inspect merged 5-tier policy configuration, effective rules, and shadowed-rule conflicts
    Inspect(PolicyInspectArgs),
}

/// Arguments for `rpi policy inspect`.
#[derive(Debug, clap::Args)]
pub(crate) struct PolicyInspectArgs {
    /// Optional explicit `config.toml` override
    #[arg(long, env = "RPI_CONFIG")]
    pub config: Option<PathBuf>,
    /// Permission mode override (`read-only`, `auto`, `full-access`)
    #[arg(long, value_enum)]
    pub mode: Option<PolicyModeArg>,
    /// Sandbox mode override (`read-only`, `workspace-write`, `unrestricted`)
    #[arg(long, value_enum)]
    pub sandbox: Option<SandboxModeArg>,
    /// Treat workspace as explicitly trusted (enables `.rpi/config.toml`)
    #[arg(long, conflicts_with = "untrusted")]
    pub trust: bool,
    /// Treat workspace as untrusted (skips `.rpi/config.toml`)
    #[arg(long, conflicts_with = "trust")]
    pub untrusted: bool,
    /// Workspace root and working directory (defaults to current directory)
    #[arg(short = 'C', long)]
    pub cwd: Option<PathBuf>,
    /// Emit full structured `PermissionsDiagnosticView` JSON on stdout
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `rpi policy check`.
#[derive(Debug, clap::Args)]
pub(crate) struct PolicyCheckArgs {
    /// Optional explicit `config.toml` override
    #[arg(long, env = "RPI_CONFIG")]
    pub config: Option<PathBuf>,
    /// Permission mode override (`read-only`, `auto`, `full-access`)
    #[arg(long, value_enum)]
    pub mode: Option<PolicyModeArg>,
    /// Sandbox mode override (`read-only`, `workspace-write`, `unrestricted`)
    #[arg(long, value_enum)]
    pub sandbox: Option<SandboxModeArg>,
    /// Simulate an actively enforced network-isolated OS sandbox
    #[arg(long)]
    pub sandbox_active: bool,
    /// Treat workspace as explicitly trusted (enables `.rpi/config.toml`)
    #[arg(long, conflicts_with = "untrusted")]
    pub trust: bool,
    /// Treat workspace as untrusted (skips `.rpi/config.toml`)
    #[arg(long, conflicts_with = "trust")]
    pub untrusted: bool,
    /// Tool name to evaluate (e.g. `read`, `write`, `bash`, `network_fetch`, `mcp`)
    #[arg(long, value_parser = nonblank)]
    pub tool: Option<String>,
    /// Raw JSON object string for tool arguments
    #[arg(long, value_name = "JSON")]
    pub args: Option<String>,
    /// Shorthand for `--tool bash --args '{"command":...}'`
    #[arg(long, value_name = "COMMAND")]
    pub cmd: Option<String>,
    /// Shorthand file path argument (paired with `--tool read` / `write` / `edit`)
    #[arg(long, value_name = "PATH")]
    pub path: Option<String>,
    /// Workspace root and working directory (defaults to current directory)
    #[arg(short = 'C', long)]
    pub cwd: Option<PathBuf>,
    /// Emit full structured `EvaluationResult` JSON on stdout
    #[arg(long)]
    pub json: bool,
}

/// CLI selector for [`rpi_policy::PermissionMode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum PolicyModeArg {
    ReadOnly,
    Auto,
    FullAccess,
}

impl From<PolicyModeArg> for rpi_policy::PermissionMode {
    fn from(value: PolicyModeArg) -> Self {
        match value {
            PolicyModeArg::ReadOnly => Self::ReadOnly,
            PolicyModeArg::Auto => Self::Auto,
            PolicyModeArg::FullAccess => Self::FullAccess,
        }
    }
}

/// CLI selector for [`rpi_policy::SandboxMode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum SandboxModeArg {
    ReadOnly,
    WorkspaceWrite,
    Unrestricted,
}

impl From<SandboxModeArg> for rpi_policy::SandboxMode {
    fn from(value: SandboxModeArg) -> Self {
        match value {
            SandboxModeArg::ReadOnly => Self::ReadOnly,
            SandboxModeArg::WorkspaceWrite => Self::default(),
            SandboxModeArg::Unrestricted => Self::Unrestricted,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum Reasoning {
    Low,
    Medium,
    High,
}

impl From<Reasoning> for ReasoningEffort {
    fn from(level: Reasoning) -> Self {
        match level {
            Reasoning::Low => Self::Low,
            Reasoning::Medium => Self::Medium,
            Reasoning::High => Self::High,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum Approval {
    ReadOnly,
    Auto,
    FullAccess,
}

impl From<Approval> for PermissionModeDto {
    fn from(value: Approval) -> Self {
        match value {
            Approval::ReadOnly => Self::ReadOnly,
            Approval::Auto => Self::Auto,
            Approval::FullAccess => Self::FullAccess,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_five_orthogonal_entrypoints_cleanly() {
        // 1. Default TUI
        let tui = Args::try_parse_from(["rpi", "-c", "-m", "claude-sonnet"]).unwrap();
        assert!(tui.command.is_none());
        assert!(tui.session.continue_session);
        assert_eq!(tui.session.model.as_deref(), Some("claude-sonnet"));

        // 2. Headless run
        let run = Args::try_parse_from([
            "rpi",
            "run",
            "--server",
            "http://127.0.0.1:4096",
            "--token",
            "tok",
            "--json",
            "-v",
            "--approval",
            "full-access",
            "fix the bug",
        ])
        .unwrap();
        let Some(SubCommand::Run(run)) = run.command else {
            panic!("expected run subcommand");
        };
        assert_eq!(run.connect.server.as_deref(), Some("http://127.0.0.1:4096"));
        assert_eq!(run.connect.token.as_deref(), Some("tok"));
        assert!(run.run.json);
        assert!(run.run.verbose);
        assert_eq!(run.session.approval, Some(Approval::FullAccess));
        assert_eq!(run.run.prompt.as_deref(), Some("fix the bug"));

        // 3. Attach
        let attach = Args::try_parse_from([
            "rpi",
            "attach",
            "unix:///tmp/rpi.sock",
            "-r",
            "ses_01",
            "--token",
            "tok",
        ])
        .unwrap();
        let Some(SubCommand::Attach(attach)) = attach.command else {
            panic!("expected attach subcommand");
        };
        assert_eq!(attach.target, "unix:///tmp/rpi.sock");
        assert_eq!(attach.session.resume.as_deref(), Some("ses_01"));
        assert_eq!(attach.token.as_deref(), Some("tok"));

        // 4. Serve + openapi
        let serve = Args::try_parse_from([
            "rpi",
            "serve",
            "--listen",
            "unix:///tmp/rpi.sock",
            "--allow-full-access",
        ])
        .unwrap();
        let Some(SubCommand::Serve(serve)) = serve.command else {
            panic!("expected serve subcommand");
        };
        assert_eq!(
            serve.listen,
            Some(ListenAddr::Unix(PathBuf::from("/tmp/rpi.sock")))
        );
        assert!(serve.allow_full_access);

        let openapi =
            Args::try_parse_from(["rpi", "serve", "openapi", "--out", "openapi.json"]).unwrap();
        let Some(SubCommand::Serve(ServeArgs {
            command: Some(ServeCommand::Openapi { out }),
            ..
        })) = openapi.command
        else {
            panic!("expected serve openapi");
        };
        assert_eq!(out, Some(PathBuf::from("openapi.json")));

        // 5. Session management
        let session = Args::try_parse_from([
            "rpi",
            "session",
            "--server",
            "http://127.0.0.1:4096",
            "fork",
            "ses_01",
            "--from",
            "itm_000001",
            "--title",
            "branch-a",
            "--json",
        ])
        .unwrap();
        let Some(SubCommand::Session(session)) = session.command else {
            panic!("expected session subcommand");
        };
        assert_eq!(
            session.connect.server.as_deref(),
            Some("http://127.0.0.1:4096")
        );
        match session.action {
            SessionAction::Fork {
                session_id,
                from,
                title,
                json,
            } => {
                assert_eq!(session_id.as_str(), "ses_01");
                assert_eq!(from.as_ref().map(ItemId::as_str), Some("itm_000001"));
                assert_eq!(title.as_deref(), Some("branch-a"));
                assert!(json);
            }
            other => panic!("unexpected session action: {other:?}"),
        }
    }

    #[test]
    fn resume_and_continue_conflict_and_legacy_flags_are_rejected_with_exit_code_2() {
        for flags in [
            vec!["-r", "ses_01", "-c"],
            vec!["run", "-r", "ses_01", "--continue", "hi"],
            vec!["attach", "http://127.0.0.1:4096", "-r", "ses_01", "-c"],
            vec!["--tui"],
            vec!["-p", "hello"],
            vec!["--print", "hello"],
            vec!["--api", "openai-chat"],
            vec!["--base-url", "http://127.0.0.1:8000/v1"],
            vec!["--max-tokens", "128"],
            vec!["--model-retries", "2"],
            vec!["--bash-timeout", "30"],
            vec!["--tools", "read"],
            vec!["--max-steps=0"],
            vec!["--resume=   "],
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
        assert_eq!(args.connect.cwd, Some(PathBuf::from(&path)));
        assert_eq!(args.connect.config, Some(PathBuf::from(&path)));
        assert_eq!(args.connect.session_dir, Some(PathBuf::from(path)));
    }
}
