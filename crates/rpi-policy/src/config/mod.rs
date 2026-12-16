//! Multi-tier policy configuration discovery, schema validation, Workspace Trust gating,
//! atomic rule persistence, and rule pre-compilation (`policy-config`).

mod loader;
mod persist;
mod schema;

pub use loader::{
    CliPolicyArgs, CompiledGlob, CompiledRule, FsPolicyConfigLoader, GovernancePolicy,
    PolicyConfigLoader, PolicyPaths, PolicySnapshot, compile_glob, expand_tilde_in_pattern,
};
pub use persist::{
    GitignoreStatus, UntrustedPolicySummary, WorkspaceTrustStore, check_local_policy_gitignored,
    persist_rule, persist_rule_for_scope, rule_config_from_draft, summarize_project_policy,
};
pub use schema::{
    DefaultsConfig, GovernanceConfig, HookConfig, McpServerConfig, PolicyFile, RuleConfig,
    SUPPORTED_POLICY_VERSION, SandboxConfig, SandboxModeName, StringOrVec,
};
