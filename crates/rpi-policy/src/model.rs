//! Canonical domain models for the `rpi` permission and policy engine.

use crate::error::PolicyConfigError;
use serde::{Deserialize, Serialize};
use std::{fmt, path::PathBuf, str::FromStr};

/// Top-level permission operating mode governing default fallback behavior.
///
/// Strictness ordering (strictest to most permissive):
/// `Plan > DontAsk > Default > AcceptEdits > Auto > BypassPermissions`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    /// Read-only exploration: all file writes, mutating shell commands, and non-read-only MCP calls are denied.
    Plan,
    /// Standard interactive security: in-workspace non-sensitive reads allowed; writes, shell, external paths, and MCP ask.
    #[default]
    #[serde(alias = "ask")]
    Default,
    /// Edit-friendly interactive mode: in-workspace non-sensitive writes auto-allowed; shell, sensitive paths, and external paths ask.
    #[serde(alias = "accept-edits")]
    AcceptEdits,
    /// Classifier-assisted mode: unmatched medium-risk actions flag `auto_eval_required` for AI guardian evaluation.
    Auto,
    /// Headless fail-closed mode: any action that would fall into `Ask` is immediately converted to `Deny`.
    #[serde(alias = "never", alias = "dont-ask")]
    DontAsk,
    /// Container/isolated full-allow mode; still strictly bound by explicit `Deny` rules and Managed governance locks.
    #[serde(alias = "bypass-permissions", alias = "bypass")]
    BypassPermissions,
}

impl PermissionMode {
    /// Returns the monotonic strictness rank (higher is stricter).
    #[must_use]
    pub const fn strictness_rank(self) -> u8 {
        match self {
            Self::Plan => 6,
            Self::DontAsk => 5,
            Self::Default => 4,
            Self::AcceptEdits => 3,
            Self::Auto => 2,
            Self::BypassPermissions => 1,
        }
    }

    /// Returns the stricter of `self` and `other`.
    ///
    /// Order: `Plan > DontAsk > Default > AcceptEdits > Auto > BypassPermissions`.
    #[must_use]
    pub const fn stricter(self, other: Self) -> Self {
        if self.strictness_rank() >= other.strictness_rank() {
            self
        } else {
            other
        }
    }

    /// Returns the canonical snake_case wire representation of this mode.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Default => "default",
            Self::AcceptEdits => "accept_edits",
            Self::Auto => "auto",
            Self::DontAsk => "dont_ask",
            Self::BypassPermissions => "bypass_permissions",
        }
    }
}

impl fmt::Display for PermissionMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for PermissionMode {
    type Err = PolicyConfigError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "plan" => Ok(Self::Plan),
            "default" | "ask" => Ok(Self::Default),
            "accept_edits" | "accept-edits" => Ok(Self::AcceptEdits),
            "auto" => Ok(Self::Auto),
            "dont_ask" | "dont-ask" | "never" => Ok(Self::DontAsk),
            "bypass_permissions" | "bypass-permissions" | "bypass" => Ok(Self::BypassPermissions),
            _ => Err(PolicyConfigError::InvalidPermissionMode {
                input: s.to_owned(),
            }),
        }
    }
}

/// Configuration parameters for [`SandboxMode::WorkspaceWrite`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceWriteConfig {
    /// Whether outbound network access is allowed inside the sandbox.
    #[serde(default)]
    pub network_access: bool,
    /// Additional writable root paths outside the workspace (for example `/tmp`).
    #[serde(default = "default_extra_writable_roots")]
    pub extra_writable_roots: Vec<PathBuf>,
    /// Workspace-relative or absolute paths forced read-only even inside a writable workspace.
    #[serde(default = "default_protected_readonly")]
    pub protected_readonly: Vec<PathBuf>,
}

fn default_extra_writable_roots() -> Vec<PathBuf> {
    vec![PathBuf::from("/tmp")]
}

fn default_protected_readonly() -> Vec<PathBuf> {
    vec![
        PathBuf::from(".git/hooks"),
        PathBuf::from(".git/config"),
        PathBuf::from(".git/HEAD"),
        PathBuf::from(".rpi"),
    ]
}

impl Default for WorkspaceWriteConfig {
    fn default() -> Self {
        Self {
            network_access: false,
            extra_writable_roots: default_extra_writable_roots(),
            protected_readonly: default_protected_readonly(),
        }
    }
}

/// OS sandbox isolation mode orthogonal to [`PermissionMode`].
///
/// Strictness ordering: `ReadOnly > WorkspaceWrite > Unrestricted`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SandboxMode {
    /// Entire filesystem is read-only and network access is disabled.
    ReadOnly,
    /// Workspace is writable subject to [`WorkspaceWriteConfig`] protections.
    WorkspaceWrite(WorkspaceWriteConfig),
    /// No OS-level filesystem or network sandbox applied.
    Unrestricted,
}

impl Default for SandboxMode {
    fn default() -> Self {
        Self::WorkspaceWrite(WorkspaceWriteConfig::default())
    }
}

impl SandboxMode {
    /// Returns the stricter of `self` and `other`.
    ///
    /// Order: `ReadOnly > WorkspaceWrite > Unrestricted`. When both are `WorkspaceWrite`,
    /// network access is ANDed, extra writable roots are intersected, and protected read-only
    /// paths are unioned.
    #[must_use]
    pub fn stricter(self, other: Self) -> Self {
        match (self, other) {
            (Self::ReadOnly, _) | (_, Self::ReadOnly) => Self::ReadOnly,
            (Self::Unrestricted, other) => other,
            (current, Self::Unrestricted) => current,
            (Self::WorkspaceWrite(a), Self::WorkspaceWrite(b)) => {
                let extra_writable_roots = a
                    .extra_writable_roots
                    .into_iter()
                    .filter(|root| b.extra_writable_roots.contains(root))
                    .collect();
                let mut protected_readonly = a.protected_readonly;
                for path in b.protected_readonly {
                    if !protected_readonly.contains(&path) {
                        protected_readonly.push(path);
                    }
                }
                Self::WorkspaceWrite(WorkspaceWriteConfig {
                    network_access: a.network_access && b.network_access,
                    extra_writable_roots,
                    protected_readonly,
                })
            }
        }
    }

    /// Returns a concise display label for this sandbox mode.
    #[must_use]
    pub const fn kind_str(&self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::WorkspaceWrite(_) => "workspace-write",
            Self::Unrestricted => "unrestricted",
        }
    }
}

impl fmt::Display for SandboxMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.kind_str())
    }
}

/// Deterministic decision produced by policy evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyDecision {
    /// Action is allowed to proceed without prompting.
    Allow,
    /// Action requires user approval (or AI classifier / hook decision).
    Ask,
    /// Action is unconditionally forbidden.
    Deny,
}

impl PolicyDecision {
    /// Returns the numeric severity rank (`Allow = 0`, `Ask = 1`, `Deny = 2`).
    #[must_use]
    pub const fn severity_rank(self) -> u8 {
        match self {
            Self::Allow => 0,
            Self::Ask => 1,
            Self::Deny => 2,
        }
    }

    /// Returns the more severe decision according to `Deny > Ask > Allow`.
    #[must_use]
    pub const fn max_severity(self, other: Self) -> Self {
        if self.severity_rank() >= other.severity_rank() {
            self
        } else {
            other
        }
    }

    /// Returns the canonical lowercase string label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }
}

impl fmt::Display for PolicyDecision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Ascending risk severity level associated with an evaluated tool action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskLevel {
    /// Benign read-only or low-impact workspace operation.
    Low,
    /// Mutating workspace operation or bounded external inspection.
    Medium,
    /// Sensitive file access, external write, shell execution, or untrusted MCP call.
    High,
    /// Policy-denied red-line violation, credential exfiltration risk, or unresolved symlink escape.
    Critical,
}

impl RiskLevel {
    /// Returns the canonical lowercase string label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Critical => "critical",
        }
    }
}

impl fmt::Display for RiskLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Configuration precedence tier for policy rules and settings.
///
/// Precedence ranking for Ask/Allow competition:
/// `Managed(70) > RuntimeCli(60) > ProjectLocal(50) > SessionMemory(45) > ProjectShared(40) > UserGlobal(30) > BuiltInDefault(10)`.
///
/// Any tier's explicit `Deny` always overrides any `Allow`, regardless of rank.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigTier {
    /// Enterprise / system-managed policy (highest priority; cannot be overridden).
    Managed,
    /// Runtime CLI flags or explicit dry-run rules override.
    RuntimeCli,
    /// Per-developer local workspace overrides (`.rpi/policy.local.toml`, gitignored).
    ProjectLocal,
    /// Repository-shared policy (`.rpi/policy.toml`, gated by [`WorkspaceTrust`]).
    ProjectShared,
    /// Per-user global policy (`~/.rpi/policy.toml`).
    UserGlobal,
    /// In-memory rules granted during the current session.
    SessionMemory,
    /// Built-in baseline rules shipped with `rpi`.
    BuiltInDefault,
}

impl ConfigTier {
    /// Returns the strict precedence rank used when comparing `Ask` and `Allow` rules.
    #[must_use]
    pub const fn rank(self) -> u8 {
        match self {
            Self::Managed => 70,
            Self::RuntimeCli => 60,
            Self::ProjectLocal => 50,
            Self::SessionMemory => 45,
            Self::ProjectShared => 40,
            Self::UserGlobal => 30,
            Self::BuiltInDefault => 10,
        }
    }

    /// Returns the canonical lowercase string label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Managed => "managed",
            Self::RuntimeCli => "runtime_cli",
            Self::ProjectLocal => "project_local",
            Self::ProjectShared => "project_shared",
            Self::UserGlobal => "user_global",
            Self::SessionMemory => "session_memory",
            Self::BuiltInDefault => "built_in_default",
        }
    }
}

impl fmt::Display for ConfigTier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Trust gate controlling whether repository-shared policy allows and hooks may take effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceTrust {
    /// User has explicitly trusted this workspace.
    Trusted,
    /// Workspace has not been trusted; `ProjectShared` `Allow` rules, mode relaxations, and hooks are stripped.
    #[default]
    Untrusted,
}

/// Trust classification of an MCP server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerTrust {
    /// First-party server shipped with `rpi`.
    BuiltIn,
    /// Explicitly trusted MCP server.
    Trusted,
    /// Untrusted MCP server; annotations are advisory hints only and never grant auto-allow.
    #[default]
    Untrusted,
}

/// Advisory tool annotations published by an MCP server.
///
/// Defaults are conservative (`read_only_hint: false`, `destructive_hint: true`,
/// `idempotent_hint: false`, `open_world_hint: true`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpAnnotations {
    /// Hint indicating the tool does not modify state.
    #[serde(default)]
    pub read_only_hint: bool,
    /// Hint indicating the tool may perform destructive mutations.
    #[serde(default = "default_true")]
    pub destructive_hint: bool,
    /// Hint indicating repeated identical invocations have no additional effect.
    #[serde(default)]
    pub idempotent_hint: bool,
    /// Hint indicating the tool interacts with external/open-world systems.
    #[serde(default = "default_true")]
    pub open_world_hint: bool,
}

const fn default_true() -> bool {
    true
}

impl Default for McpAnnotations {
    fn default() -> Self {
        Self {
            read_only_hint: false,
            destructive_hint: true,
            idempotent_hint: false,
            open_world_hint: true,
        }
    }
}

/// Specific mutation category for [`ToolAction::FileWrite`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteOpKind {
    /// Creating a new file.
    Create,
    /// Modifying or overwriting an existing file.
    Edit,
    /// Deleting a file or directory.
    Delete,
    /// Renaming or moving a file.
    Rename,
}

/// Outcome of parsing a shell command string into structured subcommands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ParseStatus {
    /// Command syntax was completely parsed with static clarity.
    Exact,
    /// Command contained dynamic execution, unparseable syntax, or exceeded safety limits.
    Ambiguous {
        /// Human-readable reason the command could not be statically verified.
        reason: String,
    },
}

/// A single simple command extracted from a POSIX/Bash shell AST.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedCommand {
    /// Unquoted argument vector (`argv[0]` is the command name).
    pub argv: Vec<String>,
    /// Raw command text slice for diagnostics and regex matching.
    pub raw: String,
    /// Built-in dangerous flags detected on this command (e.g. `git -c`, `find -exec`).
    pub dangerous_flags: Vec<String>,
    /// Whether one or more transparent wrappers (`env`, `time`, `nice`, `timeout`, `nohup`) were stripped.
    pub wrapper_stripped: bool,
}

/// Normalized, strongly-typed representation of a tool invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ToolAction {
    /// Reading a file or listing/searching a directory path.
    FileRead {
        /// Original raw path argument from the tool call.
        raw_path: String,
        /// Canonicalized target path (with symlinks resolved ancestor-first).
        canonical_path: PathBuf,
        /// Whether `canonical_path` resides within the canonical workspace root (component boundary).
        in_workspace: bool,
        /// Whether the target matches built-in sensitive path protections.
        is_sensitive: bool,
        /// Whether the path was safely resolved without dangling symlinks or resolution errors.
        resolved: bool,
    },
    /// Creating, editing, deleting, or renaming a file.
    FileWrite {
        /// Original raw path argument from the tool call.
        raw_path: String,
        /// Canonicalized target path (with symlinks resolved ancestor-first).
        canonical_path: PathBuf,
        /// Whether `canonical_path` resides within the canonical workspace root (component boundary).
        in_workspace: bool,
        /// Whether the target matches built-in sensitive path protections.
        is_sensitive: bool,
        /// Whether the path was safely resolved without dangling symlinks or resolution errors.
        resolved: bool,
        /// Category of filesystem mutation.
        op_kind: WriteOpKind,
    },
    /// Executing a POSIX/Bash shell command.
    ShellExec {
        /// Original raw shell command string.
        raw_command: String,
        /// Working directory against which relative redirections and paths are resolved.
        cwd: PathBuf,
        /// All simple subcommands extracted recursively from pipelines, chains, substitutions, and control flow.
        subcommands: Vec<ParsedCommand>,
        /// Synthetic [`ToolAction::FileWrite`] actions synthesized from output redirections (`>`, `>>`, etc.).
        synthetic_writes: Vec<ToolAction>,
        /// Whether static AST extraction succeeded cleanly or fell back to [`ParseStatus::Ambiguous`].
        parse_status: ParseStatus,
    },
    /// Outbound HTTP/HTTPS or network resource fetch.
    NetworkFetch {
        /// Full normalized URL string.
        url: String,
        /// URL scheme (e.g. `https`).
        scheme: String,
        /// Target host name or IP literal.
        host: String,
        /// Resolved TCP port (explicit or scheme default).
        port: u16,
        /// HTTP method (e.g. `GET`, `POST`).
        method: String,
    },
    /// Invocation of a Model Context Protocol (MCP) server tool.
    McpCall {
        /// Logical name of the MCP server.
        server_name: String,
        /// Tool name exposed by the MCP server.
        tool_name: String,
        /// Configured trust level of the MCP server.
        server_trust: ServerTrust,
        /// Advisory annotations reported by the MCP server.
        annotations: McpAnnotations,
        /// Raw JSON arguments passed to the MCP tool.
        args_json: serde_json::Value,
    },
    /// Any other unrecognized or custom tool call.
    GenericTool {
        /// Name of the invoked tool.
        tool_name: String,
        /// Raw JSON arguments passed to the tool.
        args_json: serde_json::Value,
    },
}

/// Reference identifying a specific rule in a specific configuration tier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleRef {
    /// Configuration tier that owns the rule.
    pub tier: ConfigTier,
    /// Unique identifier of the rule within that tier.
    pub rule_id: String,
}

/// Target persistence scope for user-approved rules (used by Phase 2 approval persistence).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistScope {
    /// Persist into `.rpi/policy.local.toml`.
    ProjectLocal,
    /// Persist into `~/.rpi/policy.toml`.
    UserGlobal,
}

/// Structured rule draft suggested for safe persistence after approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleDraft {
    /// Proposed rule identifier.
    pub id: String,
    /// Proposed rule effect (`Allow` or `Deny`).
    pub effect: PolicyDecision,
    /// Optional tool selector name.
    pub tool: Option<String>,
    /// Optional token-level command prefix matchers.
    pub command_prefix: Vec<Vec<String>>,
    /// Optional path glob matchers.
    pub path_glob: Vec<String>,
    /// Optional MCP server name.
    pub mcp_server: Option<String>,
    /// Optional MCP tool name or glob.
    pub mcp_tool: Option<String>,
    /// Optional human-readable rationale.
    pub reason: Option<String>,
}

/// A single candidate rule that matched during policy evaluation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceCandidate {
    /// Tier owning the candidate rule.
    pub tier: ConfigTier,
    /// Identifier of the candidate rule.
    pub rule_id: String,
    /// Declared effect of the candidate rule.
    pub effect: PolicyDecision,
    /// Declared numeric priority within its tier.
    pub priority: i32,
    /// Optional rationale attached to the rule.
    pub reason: Option<String>,
}

/// Record of a rule or directive ignored during config loading (e.g. untrusted repo allow or non-managed governance lock).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IgnoredRuleEntry {
    /// Configuration tier from which the item originated.
    pub tier: ConfigTier,
    /// Identifier of the ignored rule or directive.
    pub rule_id: String,
    /// Explanation of why the item was ignored.
    pub reason: String,
}

/// Full deterministic audit trail explaining how an [`EvaluationResult`] was computed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionTrace {
    /// Effective [`PermissionMode`] after any Managed governance clamping.
    pub mode: PermissionMode,
    /// Active [`SandboxMode`].
    pub sandbox_mode: SandboxMode,
    /// Active [`WorkspaceTrust`] state.
    pub workspace_trust: WorkspaceTrust,
    /// All active rules that matched this action.
    pub candidates: Vec<TraceCandidate>,
    /// Winning rule, if an explicit rule determined the outcome.
    pub winner: Option<RuleRef>,
    /// Rules or settings ignored due to trust gates or governance rules.
    pub ignored_rules: Vec<IgnoredRuleEntry>,
    /// Additional diagnostic notes (mode clamping, dangerous flags, ambiguity, fallback matrix).
    pub notes: Vec<String>,
}

/// Complete output of evaluating a [`ToolAction`] against a policy snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvaluationResult {
    /// Final policy verdict (`Allow`, `Ask`, or `Deny`).
    pub decision: PolicyDecision,
    /// Human-readable explanation of the verdict.
    pub reason: String,
    /// Computed risk classification for UI badges and audit logs.
    pub risk_level: RiskLevel,
    /// Winning rule reference, when decided by an explicit rule.
    pub matched_rule: Option<RuleRef>,
    /// Optional safe rule suggestion for interactive approval flows.
    pub suggested_rule: Option<RuleDraft>,
    /// True when `PermissionMode::Auto` requires an AI safety classifier evaluation before prompting.
    pub auto_eval_required: bool,
    /// Per-subcommand and per-synthetic-write evaluation results for compound shell commands.
    pub sub_results: Vec<EvaluationResult>,
    /// Detailed evaluation trace for offline diagnostics and auditing.
    pub trace: DecisionTrace,
}
