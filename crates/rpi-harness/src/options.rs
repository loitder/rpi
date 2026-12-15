use rpi_ai::{Client, Model, ReasoningLevel, RequestOptions};
use rpi_protocol::{ModelOptionsPatch, ReasoningEffort, SessionId};
use std::{collections::BTreeMap, path::PathBuf, time::Duration};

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
    /// Destination for new records; opening a session uses the supplied log path instead.
    pub persistence: SessionPersistence,
    /// Optional human-readable session title.
    pub title: Option<String>,
    /// Initial client-supplied key-value metadata.
    pub metadata: BTreeMap<String, String>,
    /// Source session identity when creating a forked child session.
    pub parent_session_id: Option<SessionId>,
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
            title: None,
            metadata: BTreeMap::new(),
            parent_session_id: None,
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

/// Destination for a newly created conversation's records.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub enum SessionPersistence {
    /// Keep the authoritative conversation in memory only.
    #[default]
    Memory,
    /// Exclusively create and synchronize a new JSONL file.
    Jsonl(PathBuf),
}

/// Local workspace and per-run execution limits; no global process cwd is changed.
#[derive(Debug, Clone)]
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
    /// Additional directories containing skill subdirectories with SKILL.md files.
    pub skill_directories: Vec<PathBuf>,
    /// Additional directories containing named Markdown prompt templates.
    pub template_directories: Vec<PathBuf>,
    /// Optional conservative context byte budget checked before model requests.
    pub context_budget: Option<usize>,
    /// Generate and durably append summaries when the byte budget is exceeded.
    /// Requires `context_budget`; disabled by default.
    pub auto_compact: bool,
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
            skill_directories: Vec::new(),
            template_directories: Vec::new(),
            context_budget: None,
            auto_compact: false,
        }
    }
}

impl Default for WorkspaceOptions {
    fn default() -> Self {
        Self::new(".")
    }
}
