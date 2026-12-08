use std::{path::PathBuf, time::Duration};

/// Local workspace and per-run execution limits; no global process cwd is changed.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SessionSettings {
    /// Base directory for tools and ancestor AGENTS discovery.
    pub cwd: PathBuf,
    /// Maximum model request preparations per run, including retries and summaries;
    /// defaults to 32.
    pub max_model_requests: usize,
    /// Additional attempts per failed model generation, default zero.
    /// Only transient stream failures are retried; tool execution is never replayed.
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

impl SessionSettings {
    /// Sets a working directory and conservative execution/output limits.
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            max_model_requests: 32,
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

impl Default for SessionSettings {
    fn default() -> Self {
        Self::new(".")
    }
}
