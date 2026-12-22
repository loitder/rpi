//! Unified TOML configuration discovery, strict host/project schema separation, `${ENV_VAR}`
//! expansion, secret-free diagnostics, and `$RPI_HOME/workspaces.toml` state storage for `rpi`.
//!
//! This crate is the single boundary in the workspace that reads or writes `$RPI_HOME/config.toml`,
//! `$RPI_HOME/workspaces.toml`, and repository-shared `<cwd>/.rpi/config.toml`. All runtime crates
//! (`rpi-policy`, `rpi-harness`, `rpi-server`) consume configuration exclusively by injection.

mod context;
mod env;
pub mod error;
mod host;
mod paths;
mod store;
mod workspace;

pub use context::{
    ContextConfig, ContextSectionConfig, DEFAULT_AUTO_COMPACT, DEFAULT_AUTO_PRUNE,
    DEFAULT_CACHE_TTL_SECONDS, DEFAULT_COMPACT_TRIGGER_RATIO, DEFAULT_PROMPT_CACHING,
    DEFAULT_PROVIDER_CONTEXT_EDITING, DEFAULT_PRUNE_TRIGGER_RATIO,
    DEFAULT_STEP_TOOL_OUTPUT_MAX_BYTES, DEFAULT_TOOL_OUTPUT_MAX_BYTES,
    DEFAULT_TOOL_OUTPUT_MAX_LINES, MAX_CONTEXT_TRIGGER_RATIO, MAX_TOOL_OUTPUT_MAX_BYTES,
    MAX_TOOL_OUTPUT_MAX_LINES, MIN_CONTEXT_TRIGGER_RATIO, MIN_TOOL_OUTPUT_MAX_BYTES,
    MIN_TOOL_OUTPUT_MAX_LINES, ResolvedContextConfig,
};
pub use env::{expand_env_vars, expand_env_vars_with};
pub use error::ConfigError;
pub use host::{
    DEFAULT_DRAFT_TTL_SECONDS, DEFAULT_LISTEN_ADDR, DEFAULT_MAX_DISK_MB,
    DEFAULT_MAX_LOADED_SESSIONS, DEFAULT_MAX_TOKENS, DEFAULT_RETENTION_DAYS, DefaultsConfig,
    HostConfig, HostConfigFile, HostMcpConfig, ProviderApi, ProviderEntryConfig,
    SUPPORTED_CONFIG_VERSION, ServerSectionConfig, SessionsSectionConfig,
};
pub use paths::{RpiHome, resolve_home_dir};
pub use store::{
    UntrustedPolicySummary, WorkspaceStore, WorkspaceTrustDecision, persist_rule,
    persist_rule_for_scope, summarize_project_config,
};
pub use workspace::{
    ConfigValueSource, ProjectConfigFile, ProjectMcpPolicy, RedactedConfigView, RedactedMcpView,
    RedactedProviderView, ResolvedSessionDefaults, ResolvedWorkspaceConfig, WorkspaceConfig,
};
