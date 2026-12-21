use rpi_ai::{Client, Model, ReasoningLevel, RequestOptions};
use rpi_protocol::{ModelOptionsPatch, ReasoningEffort, SessionId, SessionOrigin};
use std::{collections::BTreeMap, fmt, path::PathBuf, sync::Arc, time::Duration};

/// Initial session configuration, validated together when the runtime creates or opens it.
///
/// # Examples
///
/// ```
/// use rpi_ai::{Client, Model};
/// use rpi_harness::{SessionOptions, WorkspaceOptions};
///
/// fn options(client: Client, model: Model) -> SessionOptions {
///     SessionOptions {
///         workspace: WorkspaceOptions {
///             cwd: "/path/to/project".into(),
///             max_steps: 16,
///             ..Default::default()
///         },
///         ..SessionOptions::new(client, model)
///     }
/// }
/// ```
#[derive(Debug, Clone)]
pub struct SessionOptions {
    /// Approval channel and deadline for this owner.
    pub approval: crate::ApprovalOptions,
    /// Model client used for every run.
    pub client: Client,
    /// Initial model, which must support tool calling.
    pub model: Model,
    /// Local tools, resources and execution limits.
    pub workspace: WorkspaceOptions,
    /// Initial model generation parameters.
    pub request_options: RequestOptions,
    /// Destination for new records; opening a session uses the supplied session directory instead.
    pub persistence: SessionPersistence,
    /// Optional explicit session ID (`None` generates one via `rpi_session::fresh_session_id`).
    pub session_id: Option<SessionId>,
    /// Optional human-readable session title.
    pub title: Option<String>,
    /// Initial client-supplied key-value metadata.
    pub metadata: BTreeMap<String, String>,
    /// Authoritative session origin (`user`, `fork`, or `subagent`).
    pub origin: SessionOrigin,
}

impl SessionOptions {
    /// Uses the current directory, in-memory persistence and the model's output token limit.
    pub fn new(client: Client, model: Model) -> Self {
        let request_options = RequestOptions {
            max_tokens: model.max_output_tokens,
            ..Default::default()
        };
        Self {
            approval: crate::ApprovalOptions::default(),
            client,
            model,
            workspace: WorkspaceOptions::default(),
            request_options,
            persistence: SessionPersistence::default(),
            session_id: None,
            title: None,
            metadata: BTreeMap::new(),
            origin: SessionOrigin::User,
        }
    }
}

/// Converts a protocol [`ReasoningEffort`] to an `rpi-ai` [`ReasoningLevel`].
#[must_use]
pub const fn reasoning_level_from_effort(effort: ReasoningEffort) -> ReasoningLevel {
    match effort {
        ReasoningEffort::Low => ReasoningLevel::Low,
        ReasoningEffort::Medium => ReasoningLevel::Medium,
        ReasoningEffort::High => ReasoningLevel::High,
    }
}

/// Converts an `rpi-ai` [`ReasoningLevel`] to a protocol [`ReasoningEffort`].
#[must_use]
pub const fn reasoning_effort_from_level(level: ReasoningLevel) -> ReasoningEffort {
    match level {
        ReasoningLevel::Low => ReasoningEffort::Low,
        ReasoningLevel::Medium => ReasoningEffort::Medium,
        ReasoningLevel::High => ReasoningEffort::High,
    }
}

/// Applies a protocol [`ModelOptionsPatch`] onto an existing `rpi-ai` [`RequestOptions`].
#[must_use]
pub fn apply_model_options_patch(
    base: &RequestOptions,
    patch: &ModelOptionsPatch,
) -> RequestOptions {
    let mut updated = base.clone();
    if let Some(temperature) = patch.temperature {
        updated.temperature = Some(temperature);
    }
    if let Some(max_tokens) = patch.max_tokens {
        updated.max_tokens = Some(max_tokens);
    }
    if let Some(reasoning) = patch.reasoning {
        updated.reasoning = Some(reasoning_level_from_effort(reasoning));
    }
    updated
}

/// Storage lifecycle mode for a newly created conversation (aligned with `SessionStorage`).
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub enum SessionPersistence {
    /// Keep the authoritative conversation exclusively in memory (never touches disk).
    #[default]
    Memory,
    /// Create a lazy-materialized draft in memory; materialize under `store_root/<id>/` on first
    /// substantive write (Run, Rename, Archive, Checkout, or Compact).
    Draft {
        /// Root directory where the session directory will be created upon materialization.
        store_root: PathBuf,
    },
    /// Immediately create `<store_root>/<id>/`, acquire the exclusive lock, and write line 1 Header.
    Persisted {
        /// Root directory storing `ses_*/` session directories.
        store_root: PathBuf,
    },
}

/// Local workspace and per-run execution limits; no global process cwd is changed.
#[derive(Clone)]
pub struct WorkspaceOptions {
    /// Immutable tool permission policy; defaults to workspace reads only.
    pub permissions: crate::PermissionOptions,
    /// Base directory for tools and ancestor AGENTS discovery.
    pub cwd: PathBuf,
    /// Maximum model-inference + tool-batch steps per run (excluding in-step transient retries);
    /// defaults to 32.
    pub max_steps: usize,
    /// Additional attempts per failed model generation within a step, default zero.
    /// Only transient stream failures are retried; tool execution is never replayed and
    /// retries do not consume `max_steps`.
    pub model_retries: usize,
    /// Default and maximum wall time for a bash call, default 120 seconds.
    pub bash_timeout: Duration,
    /// Builtin preview byte budget, default 32 KiB; bash divides it between streams.
    /// Truncation notices are extra. Extension and MCP outputs are not rewritten.
    pub max_output_bytes: usize,
    /// Ordered built-in tool selection; defaults to read, edit, write and bash.
    /// An empty list disables builtins. Remove a builtin before replacing its name
    /// through an extension; duplicate names are rejected at session creation.
    pub builtin_tools: Vec<crate::tools::BuiltinTool>,
    /// Additional compiled tools and policy hooks, applied in registration order.
    pub extensions: Vec<crate::Extension>,
    /// Global baseline instruction files prepended before workspace ancestor `AGENTS.md` files.
    pub global_instruction_files: Vec<PathBuf>,
    /// Global baseline skill directories prepended before workspace ancestor skill directories.
    pub global_skill_directories: Vec<PathBuf>,
    /// Additional directories containing skill subdirectories with SKILL.md files (highest precedence).
    pub skill_directories: Vec<PathBuf>,
    /// Optional conservative context byte budget checked before model requests.
    pub context_budget: Option<usize>,
    /// Generate and durably append summaries when the byte budget is exceeded.
    /// Requires `context_budget`; disabled by default.
    pub auto_compact: bool,
    /// Optional pre-loaded multi-tier policy snapshot (`rpi-policy`).
    /// When `None`, defaults to [`rpi_policy::PolicySnapshot::empty`] without reading disk.
    pub policy_snapshot: Option<rpi_policy::PolicySnapshot>,
    /// Optional summary of trust-gated entries in `<cwd>/.rpi/config.toml` injected by the host.
    pub repo_policy_summary: Option<rpi_protocol::RepoPolicySummaryDto>,
    /// Optional injected callback for persisting approved rules (`None` disables rule persistence).
    pub rule_persister: Option<Arc<dyn crate::RulePersister>>,
    /// Optional user home directory injected for `~/` expansion in compiled rules.
    pub home_dir: Option<PathBuf>,
    /// Workspace trust state gating `.rpi/config.toml`.
    pub workspace_trust: rpi_policy::WorkspaceTrust,
    /// Whether an explicit trust decision (trusted or untrusted) is already known for this workspace.
    pub workspace_trust_known: bool,
    /// Whether this session is permitted to switch to [`crate::ApprovalMode::FullAccess`].
    pub allow_full_access: bool,
    /// Optional custom OS [`rpi_policy::SandboxRuntime`] backend (defaults to platform backend when sandboxed).
    pub sandbox_runtime: Option<Arc<dyn rpi_policy::SandboxRuntime>>,
}

impl fmt::Debug for WorkspaceOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkspaceOptions")
            .field("permissions", &self.permissions)
            .field("cwd", &self.cwd)
            .field("max_steps", &self.max_steps)
            .field("model_retries", &self.model_retries)
            .field("bash_timeout", &self.bash_timeout)
            .field("max_output_bytes", &self.max_output_bytes)
            .field("builtin_tools", &self.builtin_tools)
            .field("extensions", &self.extensions)
            .field("global_instruction_files", &self.global_instruction_files)
            .field("global_skill_directories", &self.global_skill_directories)
            .field("skill_directories", &self.skill_directories)
            .field("context_budget", &self.context_budget)
            .field("auto_compact", &self.auto_compact)
            .field("policy_snapshot", &self.policy_snapshot)
            .field("repo_policy_summary", &self.repo_policy_summary)
            .field("has_rule_persister", &self.rule_persister.is_some())
            .field("home_dir", &self.home_dir)
            .field("workspace_trust", &self.workspace_trust)
            .field("workspace_trust_known", &self.workspace_trust_known)
            .field("allow_full_access", &self.allow_full_access)
            .field("has_sandbox_runtime", &self.sandbox_runtime.is_some())
            .finish()
    }
}

impl WorkspaceOptions {
    /// Sets a working directory and conservative execution/output limits.
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self {
            permissions: crate::PermissionOptions::default(),
            cwd: cwd.into(),
            max_steps: 32,
            model_retries: 0,
            bash_timeout: Duration::from_secs(120),
            max_output_bytes: 32 * 1024,
            builtin_tools: crate::tools::BuiltinTool::coding(),
            extensions: Vec::new(),
            global_instruction_files: Vec::new(),
            global_skill_directories: Vec::new(),
            skill_directories: Vec::new(),
            context_budget: None,
            auto_compact: false,
            policy_snapshot: None,
            repo_policy_summary: None,
            rule_persister: None,
            home_dir: None,
            workspace_trust: rpi_policy::WorkspaceTrust::Untrusted,
            workspace_trust_known: false,
            allow_full_access: true,
            sandbox_runtime: None,
        }
    }
}

impl Default for WorkspaceOptions {
    fn default() -> Self {
        Self::new(".")
    }
}
