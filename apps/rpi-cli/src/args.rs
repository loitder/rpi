use clap::{Parser, Subcommand, ValueEnum};
use rpi_protocol::{ExportFormat, ItemId, PermissionModeDto, ReasoningEffort, SessionKind};
use rpi_server::ListenAddr;
use std::path::PathBuf;

/// Coding agent CLI with full-screen TUI, headless runner, and control-plane server.
#[derive(Debug, Parser)]
#[command(
    name = "rpi",
    version,
    after_help = "Exit status: 0 completed, 1 failed, 2 invalid arguments, 130 cancelled.\nLocal tools run with your user permissions unless an OS sandbox is active."
)]
pub(crate) struct Args {
    /// Subcommand (`resume`, `attach`, `run`, `serve`, `daemon`, `session`, `doctor`)
    #[command(subcommand)]
    pub command: Option<SubCommand>,
    /// Local host options (used when starting a fresh local TUI session)
    #[command(flatten)]
    pub local: LocalHostArgs,
    /// Model, permission mode, and step limit overrides for the initial session
    #[command(flatten)]
    pub options: RunOptionsArgs,
}

/// Orthogonal top-level subcommands.
#[derive(Debug, Subcommand)]
pub(crate) enum SubCommand {
    /// Resume the latest local session in cwd or open a specific session ID in the TUI
    Resume(ResumeArgs),
    /// Attach the full-screen TUI to a running `rpi-server` (`http://`, `https://`, or `unix://`)
    Attach(AttachArgs),
    /// Run a single prompt headlessly (suitable for scripts, pipes, and CI)
    Run(RunSubcommand),
    /// Start the unified HTTP REST + SSE control-plane server or export its OpenAPI 3.1 contract
    Serve(ServeArgs),
    /// Manage the shared local `rpi` background daemon (`status`, `start`, `stop`, `restart`, `logs`)
    Daemon(DaemonArgs),
    /// Manage persisted and loaded sessions
    Session(SessionSubcommand),
    /// Inspect effective configuration, sandbox status, and policy rules (`doctor check` dry-runs policies)
    Doctor(DoctorArgs),
}

/// Local daemon / embedded-host options (never mixed with remote connection flags on TUI entrypoints).
#[derive(Debug, Clone, Default, clap::Args)]
pub(crate) struct LocalHostArgs {
    /// Run an isolated in-process server instead of connecting to the shared local daemon
    #[arg(long)]
    pub embedded: bool,
    /// Path to `config.toml` configuration override (requires `--embedded`)
    #[arg(short = 'c', long, env = "RPI_CONFIG")]
    pub config: Option<PathBuf>,
    /// Working directory for sessions (default: current directory)
    #[arg(short = 'C', long)]
    pub cwd: Option<PathBuf>,
    /// Persisted session log directory (requires `--embedded`; default: `$RPI_HOME/sessions`, i.e. `~/.rpi/sessions`)
    #[arg(long)]
    pub session_dir: Option<PathBuf>,
}

/// Target selection for non-TUI commands (`rpi run` and `rpi session`): shared local daemon by
/// default, in-process with `--embedded`, or remote when `--attach <URL>` / `RPI_SERVER` is set.
#[derive(Debug, Clone, Default, clap::Args)]
pub(crate) struct TargetArgs {
    /// Remote `rpi-server` endpoint (`http://`, `https://`, or `unix://`); defaults to local daemon when omitted
    #[arg(
        long,
        env = "RPI_SERVER",
        value_name = "URL",
        value_parser = nonblank,
        conflicts_with = "embedded"
    )]
    pub attach: Option<String>,
    /// Bearer token for authenticating with `--attach`
    #[arg(long, env = "RPI_SERVER_TOKEN", value_parser = nonblank)]
    pub token: Option<String>,
    /// Local host options (`--embedded`, `-c/--config`, `-C/--cwd`, `--session-dir`)
    #[command(flatten)]
    pub local: LocalHostArgs,
}

/// Shared runtime overrides for model, permission mode, reasoning, and step budget.
#[derive(Debug, Clone, Default, clap::Args)]
pub(crate) struct RunOptionsArgs {
    /// Model profile identifier (`<provider>/<model>`) configured in `config.toml` or on the server
    #[arg(short = 'm', long, value_name = "MODEL_ID", value_parser = nonblank)]
    pub model: Option<String>,
    /// Tool permission mode: read-only, auto, or full-access
    #[arg(long, value_enum)]
    pub mode: Option<PermissionModeArg>,
    /// Model reasoning effort: low, medium, or high
    #[arg(long, value_enum)]
    pub reasoning: Option<Reasoning>,
    /// Maximum model-inference + tool steps per run
    #[arg(long, value_parser = positive::<usize>)]
    pub max_steps: Option<usize>,
}

/// Arguments for `rpi resume [SESSION_ID]`.
#[derive(Debug, clap::Args)]
pub(crate) struct ResumeArgs {
    /// Specific session ID or unique prefix (`ses_*`) to open; resumes the latest project session when omitted
    #[arg(value_name = "SESSION_ID", value_parser = nonblank)]
    pub session_id: Option<String>,
    /// Fork the resolved session into a new branch before opening it in the TUI
    #[arg(long)]
    pub fork: bool,
    /// Match only the exact current working directory instead of aggregating by git repository root
    #[arg(long)]
    pub exact_cwd: bool,
    #[command(flatten)]
    pub local: LocalHostArgs,
    #[command(flatten)]
    pub options: RunOptionsArgs,
}

/// Arguments for `rpi attach [URL] [SESSION_ID]`.
#[derive(Debug, clap::Args)]
pub(crate) struct AttachArgs {
    /// Server endpoint (`http://`, `https://`, or `unix://`); defaults to local daemon socket when omitted
    #[arg(value_name = "URL", value_parser = nonblank)]
    pub target: Option<String>,
    /// Specific session ID (`ses_*`) to attach to; defaults to latest session in cwd (or creates one)
    #[arg(
        value_name = "SESSION_ID",
        value_parser = nonblank,
        conflicts_with = "new_session"
    )]
    pub session_id: Option<String>,
    /// Always create a fresh session on the remote server instead of attaching to the latest one
    #[arg(long = "new", conflicts_with = "session_id")]
    pub new_session: bool,
    /// Bearer token for authenticating with the server
    #[arg(long, env = "RPI_SERVER_TOKEN", value_parser = nonblank)]
    pub token: Option<String>,
    /// Working directory for newly created or matched remote sessions
    #[arg(short = 'C', long)]
    pub cwd: Option<PathBuf>,
    #[command(flatten)]
    pub options: RunOptionsArgs,
}

/// Arguments for `rpi run`.
#[derive(Debug, clap::Args)]
pub(crate) struct RunSubcommand {
    #[command(flatten)]
    pub target: TargetArgs,
    #[command(flatten)]
    pub options: RunOptionsArgs,
    /// Resume a specific session ID or unique prefix (`ses_*`) for multi-step script workflows
    #[arg(long, value_name = "SESSION_ID", value_parser = nonblank, conflicts_with = "ephemeral")]
    pub resume: Option<String>,
    /// Run in a pure in-memory session without writing any files under `$RPI_HOME/sessions`
    #[arg(long, conflicts_with = "resume")]
    pub ephemeral: bool,
    /// Emit newline-delimited raw `rpi_protocol::ServerEvent` JSON frames on stdout
    #[arg(long)]
    pub json: bool,
    /// Show reasoning, tool details, and per-step token usage on stderr
    #[arg(short, long)]
    pub verbose: bool,
    /// Prompt text to execute (pass `-` or omit with piped stdin to read from stdin)
    pub prompt: Option<String>,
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
    #[arg(short = 'c', long, env = "RPI_CONFIG")]
    pub config: Option<PathBuf>,
    /// Default workspace directory (default: current directory)
    #[arg(short = 'C', long)]
    pub cwd: Option<PathBuf>,
    /// Session logs directory (default: `$RPI_HOME/sessions`, i.e. `~/.rpi/sessions`)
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
    /// Write daemon PID and version JSON metadata to PATH on startup and remove on graceful exit
    #[arg(long, value_name = "PATH")]
    pub pid_file: Option<PathBuf>,
}

/// Arguments for `rpi daemon`.
#[derive(Debug, clap::Args)]
pub(crate) struct DaemonArgs {
    #[command(subcommand)]
    pub action: DaemonAction,
}

/// Local background daemon management subcommands under `rpi daemon`.
#[derive(Debug, Subcommand)]
pub(crate) enum DaemonAction {
    /// Show local daemon status, PID, socket, protocol version, and loaded sessions
    Status {
        /// Emit raw `DaemonStatus` JSON
        #[arg(long)]
        json: bool,
    },
    /// Start the local daemon if it is not already running (idempotent)
    Start {
        /// Emit raw `DaemonStatus` JSON
        #[arg(long)]
        json: bool,
    },
    /// Stop the local daemon (refuses when runs are active unless `--force` is passed)
    Stop {
        /// Force stop even when sessions have active runs
        #[arg(long)]
        force: bool,
        /// Emit raw `StopDaemonOutcome` JSON
        #[arg(long)]
        json: bool,
    },
    /// Restart the local daemon
    Restart {
        /// Force stop even when sessions have active runs
        #[arg(long)]
        force: bool,
        /// Emit raw `DaemonStatus` JSON
        #[arg(long)]
        json: bool,
    },
    /// Show trailing lines from `$RPI_HOME/run/daemon.log`
    Logs {
        /// Number of trailing lines to print
        #[arg(short = 'n', long, default_value_t = 50)]
        lines: usize,
    },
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
    pub target: TargetArgs,
    #[command(subcommand)]
    pub action: SessionAction,
}

/// Control-plane session management actions under `rpi session`.
#[derive(Debug, Subcommand)]
pub(crate) enum SessionAction {
    /// List sessions (defaults to current git project root, excludes archived and empty drafts)
    Ls {
        /// List sessions across all working directories
        #[arg(short = 'g', long, conflicts_with = "exact_cwd")]
        global: bool,
        /// Filter to exact current working directory instead of aggregating by project root
        #[arg(long, conflicts_with = "global")]
        exact_cwd: bool,
        /// Case-insensitive substring filter over title, ID, cwd, and last message preview
        #[arg(short = 'q', long, value_name = "TEXT", value_parser = nonblank)]
        query: Option<String>,
        /// Include archived sessions
        #[arg(long)]
        all: bool,
        /// Include empty / unmaterialized draft sessions
        #[arg(long)]
        include_empty: bool,
        /// Filter by session kind (`primary` or `subagent`)
        #[arg(long, value_enum)]
        kind: Option<SessionKindArg>,
        /// Emit raw `ListPage<Session>` JSON
        #[arg(long)]
        json: bool,
    },
    /// Show the authoritative snapshot of a session
    Show {
        /// Session identifier or unique prefix (`ses_*`)
        #[arg(value_name = "SESSION_ID", value_parser = nonblank)]
        session_id: String,
        /// Emit raw `Session` JSON
        #[arg(long)]
        json: bool,
    },
    /// Rename a session's display title (works for both loaded and unloaded sessions)
    Rename {
        /// Session identifier or unique prefix (`ses_*`)
        #[arg(value_name = "SESSION_ID", value_parser = nonblank)]
        session_id: String,
        /// New non-empty session title
        #[arg(value_parser = nonblank)]
        title: String,
        /// Emit raw `Session` JSON
        #[arg(long)]
        json: bool,
    },
    /// Archive a session so it is hidden from default listings and `rpi resume`
    Archive {
        /// Session identifier or unique prefix (`ses_*`)
        #[arg(value_name = "SESSION_ID", value_parser = nonblank)]
        session_id: String,
        /// Emit raw `Session` JSON
        #[arg(long)]
        json: bool,
    },
    /// Restore an archived session back into active listings
    Unarchive {
        /// Session identifier or unique prefix (`ses_*`)
        #[arg(value_name = "SESSION_ID", value_parser = nonblank)]
        session_id: String,
        /// Emit raw `Session` JSON
        #[arg(long)]
        json: bool,
    },
    /// Fork a persisted session into a new independent child session
    Fork {
        /// Source session identifier or unique prefix (`ses_*`)
        #[arg(value_name = "SESSION_ID", value_parser = nonblank)]
        session_id: String,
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
    /// Export a persisted session transcript to Markdown or JSON (secrets redacted by default)
    Export {
        /// Session identifier or unique prefix (`ses_*`)
        #[arg(value_name = "SESSION_ID", value_parser = nonblank)]
        session_id: String,
        /// Export format (`markdown` or `json`)
        #[arg(long, value_enum, default_value_t = ExportFormatArg::Markdown)]
        format: ExportFormatArg,
        /// Disable automatic secret redaction before exporting
        #[arg(long)]
        no_redact: bool,
        /// Write exported content to PATH instead of stdout
        #[arg(short = 'o', long, value_name = "PATH")]
        out: Option<PathBuf>,
        /// Emit raw `ExportedSession` JSON
        #[arg(long)]
        json: bool,
    },
    /// Run garbage collection over archived sessions, orphaned temp files, and stale backups
    Gc {
        /// Preview reclaimable items without deleting any files
        #[arg(long)]
        dry_run: bool,
        /// Delete archived sessions older than N days (never deletes active or unarchived sessions)
        #[arg(long, value_name = "DAYS")]
        older_than_days: Option<u32>,
        /// Remove orphaned `.*.tmp` files in unlocked session directories
        #[arg(long)]
        clean_orphan_tmp: bool,
        /// Remove crash tail backups under `backups/` older than N days
        #[arg(long, value_name = "DAYS")]
        clean_backups_older_than_days: Option<u32>,
        /// Emit raw `GcReport` JSON
        #[arg(long)]
        json: bool,
    },
    /// Inspect and repair corrupted JSONL tails or stale `meta.json` caches
    Repair {
        /// Specific session identifier or unique prefix (`ses_*`) to repair
        #[arg(value_name = "SESSION_ID", value_parser = nonblank, conflicts_with = "all")]
        session_id: Option<String>,
        /// Scan and repair all unlocked persisted sessions
        #[arg(long, conflicts_with = "session_id")]
        all: bool,
        /// Emit raw `RepairReport` JSON
        #[arg(long)]
        json: bool,
    },
    /// Close and unload a loaded session
    Close {
        /// Session identifier or unique prefix (`ses_*`)
        #[arg(value_name = "SESSION_ID", value_parser = nonblank)]
        session_id: String,
        /// Force cancellation of an active run before closing
        #[arg(long)]
        force: bool,
        /// Emit raw `CloseSessionResponse` JSON
        #[arg(long)]
        json: bool,
    },
    /// Permanently delete a session and its persisted directory
    Rm {
        /// Session identifier or unique prefix (`ses_*`)
        #[arg(value_name = "SESSION_ID", value_parser = nonblank)]
        session_id: String,
        /// Force cancellation if the session currently has an active run
        #[arg(long)]
        force: bool,
        /// Emit raw `DeleteSessionResponse` JSON
        #[arg(long)]
        json: bool,
    },
}

/// Arguments for `rpi doctor` (unified offline config, sandbox, and policy diagnostics).
#[derive(Debug, clap::Args)]
pub(crate) struct DoctorArgs {
    /// Diagnostic utility subcommand (for example `rpi doctor check`)
    #[command(subcommand)]
    pub command: Option<DoctorCommand>,
    /// Optional explicit `config.toml` override
    #[arg(short = 'c', long, env = "RPI_CONFIG")]
    pub config: Option<PathBuf>,
    /// Workspace root and working directory (defaults to current directory)
    #[arg(short = 'C', long)]
    pub cwd: Option<PathBuf>,
    /// Permission mode override (`read-only`, `auto`, `full-access`)
    #[arg(long, value_enum)]
    pub mode: Option<PermissionModeArg>,
    /// Sandbox mode override (`read-only`, `workspace-write`, `unrestricted`)
    #[arg(long, value_enum)]
    pub sandbox: Option<SandboxModeArg>,
    /// Treat workspace as explicitly trusted (enables `.rpi/config.toml`)
    #[arg(long, conflicts_with = "untrusted")]
    pub trust: bool,
    /// Treat workspace as untrusted (skips `.rpi/config.toml`)
    #[arg(long, conflicts_with = "trust")]
    pub untrusted: bool,
    /// Emit structured JSON report on stdout
    #[arg(long)]
    pub json: bool,
}

/// Utility subcommands under `rpi doctor`.
#[derive(Debug, Subcommand)]
pub(crate) enum DoctorCommand {
    /// Dry-run a tool call against the policy engine and print the full decision trace
    Check(DoctorCheckArgs),
}

/// Arguments for `rpi doctor check`.
#[derive(Debug, clap::Args)]
pub(crate) struct DoctorCheckArgs {
    /// Optional explicit `config.toml` override
    #[arg(short = 'c', long, env = "RPI_CONFIG")]
    pub config: Option<PathBuf>,
    /// Workspace root and working directory (defaults to current directory)
    #[arg(short = 'C', long)]
    pub cwd: Option<PathBuf>,
    /// Permission mode override (`read-only`, `auto`, `full-access`)
    #[arg(long, value_enum)]
    pub mode: Option<PermissionModeArg>,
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
    /// Emit full structured `EvaluationResult` JSON on stdout
    #[arg(long)]
    pub json: bool,
}

/// Unified CLI selector for permission mode (`--mode`), shared across all subcommands and TUI `/permissions mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum PermissionModeArg {
    ReadOnly,
    Auto,
    FullAccess,
}

impl From<PermissionModeArg> for rpi_policy::PermissionMode {
    fn from(value: PermissionModeArg) -> Self {
        match value {
            PermissionModeArg::ReadOnly => Self::ReadOnly,
            PermissionModeArg::Auto => Self::Auto,
            PermissionModeArg::FullAccess => Self::FullAccess,
        }
    }
}

impl From<PermissionModeArg> for PermissionModeDto {
    fn from(value: PermissionModeArg) -> Self {
        match value {
            PermissionModeArg::ReadOnly => Self::ReadOnly,
            PermissionModeArg::Auto => Self::Auto,
            PermissionModeArg::FullAccess => Self::FullAccess,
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

/// CLI selector for [`SessionKind`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum SessionKindArg {
    Primary,
    Subagent,
}

impl From<SessionKindArg> for SessionKind {
    fn from(value: SessionKindArg) -> Self {
        match value {
            SessionKindArg::Primary => Self::Primary,
            SessionKindArg::Subagent => Self::Subagent,
        }
    }
}

/// CLI selector for [`ExportFormat`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum ExportFormatArg {
    Markdown,
    Json,
}

impl From<ExportFormatArg> for ExportFormat {
    fn from(value: ExportFormatArg) -> Self {
        match value {
            ExportFormatArg::Markdown => Self::Markdown,
            ExportFormatArg::Json => Self::Json,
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
    fn parses_redesigned_orthogonal_entrypoints_cleanly() {
        // 1. Default local TUI with `-c` for `--config`
        let tui = Args::try_parse_from([
            "rpi",
            "-c",
            "dev.toml",
            "-m",
            "claude-sonnet",
            "--mode",
            "auto",
        ])
        .unwrap();
        assert!(tui.command.is_none());
        assert_eq!(tui.local.config, Some(PathBuf::from("dev.toml")));
        assert_eq!(tui.options.model.as_deref(), Some("claude-sonnet"));
        assert_eq!(tui.options.mode, Some(PermissionModeArg::Auto));

        // 2. Local resume (latest and explicit ID)
        let resume_latest = Args::try_parse_from(["rpi", "resume"]).unwrap();
        let Some(SubCommand::Resume(resume_latest)) = resume_latest.command else {
            panic!("expected resume subcommand");
        };
        assert!(resume_latest.session_id.is_none());

        let resume_id = Args::try_parse_from([
            "rpi",
            "resume",
            "ses_01",
            "-c",
            "dev.toml",
            "-m",
            "claude-opus",
        ])
        .unwrap();
        let Some(SubCommand::Resume(resume_id)) = resume_id.command else {
            panic!("expected resume subcommand");
        };
        assert_eq!(resume_id.session_id.as_deref(), Some("ses_01"));
        assert_eq!(resume_id.local.config, Some(PathBuf::from("dev.toml")));
        assert_eq!(resume_id.options.model.as_deref(), Some("claude-opus"));

        // 3. Remote attach (latest, explicit ID, or `--new`)
        let attach = Args::try_parse_from([
            "rpi",
            "attach",
            "unix:///tmp/rpi.sock",
            "ses_01",
            "--token",
            "tok",
        ])
        .unwrap();
        let Some(SubCommand::Attach(attach)) = attach.command else {
            panic!("expected attach subcommand");
        };
        assert_eq!(attach.target.as_deref(), Some("unix:///tmp/rpi.sock"));
        assert_eq!(attach.session_id.as_deref(), Some("ses_01"));
        assert!(!attach.new_session);
        assert_eq!(attach.token.as_deref(), Some("tok"));

        let attach_default = Args::try_parse_from(["rpi", "attach"]).unwrap();
        let Some(SubCommand::Attach(attach_default)) = attach_default.command else {
            panic!("expected attach subcommand");
        };
        assert!(attach_default.target.is_none());
        assert!(attach_default.session_id.is_none());

        let daemon_restart =
            Args::try_parse_from(["rpi", "daemon", "restart", "--force", "--json"]).unwrap();
        assert!(matches!(
            daemon_restart.command,
            Some(SubCommand::Daemon(DaemonArgs {
                action: DaemonAction::Restart {
                    force: true,
                    json: true
                }
            }))
        ));

        let daemon_logs = Args::try_parse_from(["rpi", "daemon", "logs", "-n", "25"]).unwrap();
        assert!(matches!(
            daemon_logs.command,
            Some(SubCommand::Daemon(DaemonArgs {
                action: DaemonAction::Logs { lines: 25 }
            }))
        ));

        let attach_new =
            Args::try_parse_from(["rpi", "attach", "http://127.0.0.1:4096", "--new"]).unwrap();
        let Some(SubCommand::Attach(attach_new)) = attach_new.command else {
            panic!("expected attach subcommand");
        };
        assert!(attach_new.new_session);
        assert!(attach_new.session_id.is_none());

        // 4. Headless run
        let run = Args::try_parse_from([
            "rpi",
            "run",
            "--attach",
            "http://127.0.0.1:4096",
            "--token",
            "tok",
            "--resume",
            "ses_01",
            "--json",
            "-v",
            "--mode",
            "full-access",
            "fix the bug",
        ])
        .unwrap();
        let Some(SubCommand::Run(run)) = run.command else {
            panic!("expected run subcommand");
        };
        assert_eq!(run.target.attach.as_deref(), Some("http://127.0.0.1:4096"));
        assert_eq!(run.target.token.as_deref(), Some("tok"));
        assert_eq!(run.resume.as_deref(), Some("ses_01"));
        assert!(run.json);
        assert!(run.verbose);
        assert_eq!(run.options.mode, Some(PermissionModeArg::FullAccess));
        assert_eq!(run.prompt.as_deref(), Some("fix the bug"));

        // 5. Serve + openapi
        let serve = Args::try_parse_from([
            "rpi",
            "serve",
            "-c",
            "server.toml",
            "--listen",
            "unix:///tmp/rpi.sock",
            "--allow-full-access",
        ])
        .unwrap();
        let Some(SubCommand::Serve(serve)) = serve.command else {
            panic!("expected serve subcommand");
        };
        assert_eq!(serve.config, Some(PathBuf::from("server.toml")));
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

        // 6. Session management
        let session = Args::try_parse_from([
            "rpi",
            "session",
            "--attach",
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
            session.target.attach.as_deref(),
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

        // 6b. New session lifecycle subcommands (`ls -g --all`, `rename`, `archive`, `unarchive`, `rm`, `export`, `gc`, `repair`)
        let ls = Args::try_parse_from([
            "rpi",
            "session",
            "ls",
            "-g",
            "--all",
            "--include-empty",
            "-q",
            "auth",
            "--kind",
            "primary",
            "--json",
        ])
        .unwrap();
        assert!(matches!(
            ls.command,
            Some(SubCommand::Session(SessionSubcommand {
                action: SessionAction::Ls {
                    global: true,
                    exact_cwd: false,
                    query: Some(ref q),
                    all: true,
                    include_empty: true,
                    kind: Some(SessionKindArg::Primary),
                    json: true
                },
                ..
            })) if q == "auth"
        ));
        let export = Args::try_parse_from([
            "rpi",
            "session",
            "export",
            "ses_01",
            "--format",
            "json",
            "--no-redact",
            "-o",
            "out.json",
        ])
        .unwrap();
        assert!(matches!(
            export.command,
            Some(SubCommand::Session(SessionSubcommand {
                action: SessionAction::Export {
                    format: ExportFormatArg::Json,
                    no_redact: true,
                    out: Some(_),
                    ..
                },
                ..
            }))
        ));
        let gc = Args::try_parse_from([
            "rpi",
            "session",
            "gc",
            "--dry-run",
            "--older-than-days",
            "30",
            "--clean-orphan-tmp",
        ])
        .unwrap();
        assert!(matches!(
            gc.command,
            Some(SubCommand::Session(SessionSubcommand {
                action: SessionAction::Gc {
                    dry_run: true,
                    older_than_days: Some(30),
                    clean_orphan_tmp: true,
                    ..
                },
                ..
            }))
        ));
        let repair = Args::try_parse_from(["rpi", "session", "repair", "--all", "--json"]).unwrap();
        assert!(matches!(
            repair.command,
            Some(SubCommand::Session(SessionSubcommand {
                action: SessionAction::Repair {
                    session_id: None,
                    all: true,
                    json: true
                },
                ..
            }))
        ));
        let rename =
            Args::try_parse_from(["rpi", "session", "rename", "ses_01", "Fix auth"]).unwrap();
        assert!(matches!(
            rename.command,
            Some(SubCommand::Session(SessionSubcommand {
                action: SessionAction::Rename { ref title, .. },
                ..
            })) if title == "Fix auth"
        ));
        let archive = Args::try_parse_from(["rpi", "session", "archive", "ses_01"]).unwrap();
        assert!(matches!(
            archive.command,
            Some(SubCommand::Session(SessionSubcommand {
                action: SessionAction::Archive { .. },
                ..
            }))
        ));
        let unarchive = Args::try_parse_from(["rpi", "session", "unarchive", "ses_01"]).unwrap();
        assert!(matches!(
            unarchive.command,
            Some(SubCommand::Session(SessionSubcommand {
                action: SessionAction::Unarchive { .. },
                ..
            }))
        ));
        let rm = Args::try_parse_from(["rpi", "session", "rm", "ses_01", "--force"]).unwrap();
        assert!(matches!(
            rm.command,
            Some(SubCommand::Session(SessionSubcommand {
                action: SessionAction::Rm { force: true, .. },
                ..
            }))
        ));

        // 7. Doctor + doctor check
        let doctor =
            Args::try_parse_from(["rpi", "doctor", "-c", "dev.toml", "--trust", "--json"]).unwrap();
        let Some(SubCommand::Doctor(doctor)) = doctor.command else {
            panic!("expected doctor subcommand");
        };
        assert!(doctor.command.is_none());
        assert_eq!(doctor.config, Some(PathBuf::from("dev.toml")));
        assert!(doctor.trust);
        assert!(doctor.json);

        let check = Args::try_parse_from([
            "rpi",
            "doctor",
            "check",
            "-c",
            "dev.toml",
            "--cmd",
            "git status && rm -rf /",
            "--trust",
        ])
        .unwrap();
        let Some(SubCommand::Doctor(DoctorArgs {
            command: Some(DoctorCommand::Check(check)),
            ..
        })) = check.command
        else {
            panic!("expected doctor check");
        };
        assert_eq!(check.config, Some(PathBuf::from("dev.toml")));
        assert_eq!(check.cmd.as_deref(), Some("git status && rm -rf /"));
        assert!(check.trust);
    }

    #[test]
    fn rejects_removed_legacy_flags_and_conflicting_arguments_with_exit_code_2() {
        for flags in [
            vec!["--continue"],
            vec!["-r", "ses_01"],
            vec!["--server", "http://127.0.0.1:4096"],
            vec!["--approval", "auto"],
            vec!["run", "--continue", "hi"],
            vec![
                "run",
                "--attach",
                "http://127.0.0.1:4096",
                "--embedded",
                "hi",
            ],
            vec![
                "session",
                "--attach",
                "http://127.0.0.1:4096",
                "--embedded",
                "ls",
            ],
            vec!["run", "--server", "http://127.0.0.1:4096", "hi"],
            vec!["run", "--approval", "full-access", "hi"],
            vec!["attach", "http://127.0.0.1:4096", "ses_01", "--new"],
            vec!["attach", "http://127.0.0.1:4096", "-c", "dev.toml"],
            vec!["config"],
            vec!["policy", "inspect"],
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
            vec!["run", "--resume=   ", "hi"],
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
            "-c".into(),
            path.clone(),
            "--session-dir".into(),
            path.clone(),
        ])
        .unwrap();
        assert_eq!(args.local.cwd, Some(PathBuf::from(&path)));
        assert_eq!(args.local.config, Some(PathBuf::from(&path)));
        assert_eq!(args.local.session_dir, Some(PathBuf::from(path)));
    }
}
