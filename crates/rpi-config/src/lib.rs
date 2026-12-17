//! Unified TOML configuration discovery, layered merging, `${ENV_VAR}` expansion,
//! secret-free diagnostics, rule persistence, and Workspace Trust storage for `rpi`.
//!
//! This crate is the single boundary in the workspace that reads or writes `config.toml`,
//! `config.local.toml`, and `trusted-workspaces.toml`. All runtime crates (`rpi-policy`,
//! `rpi-harness`, `rpi-server`) consume configuration exclusively by injection.

pub mod error;
mod loader;
mod persist;
mod schema;

pub use error::ConfigError;
pub use loader::{
    ConfigPaths, LoadedConfig, ResolvedWorkspacePolicy, WorkspaceConfig, resolve_home_dir,
    resolve_rpi_home,
};
pub use persist::{
    UntrustedPolicySummary, WorkspaceTrustDecision, WorkspaceTrustStore, persist_rule,
    persist_rule_for_scope, summarize_project_config,
};
pub use schema::{
    ConfigFile, DEFAULT_LISTEN_ADDR, DEFAULT_MAX_TOKENS, DefaultsConfig, McpEntryConfig,
    ProviderApi, ProviderEntryConfig, RedactedConfigView, RedactedMcpView, RedactedProviderView,
    SUPPORTED_CONFIG_VERSION, ServerSectionConfig, expand_env_vars, expand_env_vars_with,
};
