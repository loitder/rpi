//! Pure policy configuration, action normalization, deterministic evaluation, and OS sandboxing for `rpi`.
//!
//! Architecture overview:
//! - [`model`]: 3-tier [`PermissionMode`] (`read_only` / `auto` / `full_access`), [`SandboxMode`],
//!   [`PolicyDecision`], [`RiskLevel`], [`ConfigTier`], [`WorkspaceTrust`], [`ToolAction`], and [`EvaluationResult`].
//! - [`config`]: TOML `version = 1` schema, 4-tier discovery & trust-gated loading, atomic persistence,
//!   and [`WorkspaceTrustStore`].
//! - [`normalizer`]: fail-closed Shell AST splitting, redirection extraction, path `realpath`
//!   canonicalization, sensitive-path detection, and MCP tool normalization.
//! - [`engine`]: deterministic `Deny > Ask > Allow` evaluator with built-in safe read-only Shell
//!   AST allowlist, active-sandbox auto-allow in `Auto` mode, and safe rule suggestions.
//! - [`sandbox`]: platform OS sandbox runtimes (macOS Seatbelt / Linux Bubblewrap) and env scrubbing.
//! - [`session_store`] & [`risk`]: live session rule store and UI risk badge derivation.
//! - [`audit`]: secret redaction and offline/runtime policy diagnostics.

pub mod audit;
pub mod config;
pub mod engine;
pub mod error;
pub mod model;
pub mod normalizer;
pub mod risk;
pub mod sandbox;
pub mod session_store;

pub use audit::{
    EffectiveRuleSummary, PermissionsDiagnosticView, REDACTED_PLACEHOLDER, SessionGrantSummary,
    ShadowedRuleWarning, inspect_policy_snapshot, redact_secrets, summarize_compiled_rule,
};
pub use config::{
    CliPolicyArgs, CompiledGlob, CompiledRule, DefaultsConfig, FsPolicyConfigLoader,
    GitignoreStatus, McpServerConfig, PolicyConfigLoader, PolicyFile, PolicyPaths, PolicySnapshot,
    RuleConfig, SUPPORTED_POLICY_VERSION, SandboxConfig, SandboxModeName, StringOrVec,
    UntrustedPolicySummary, WorkspaceTrustDecision, WorkspaceTrustStore,
    check_local_policy_gitignored, persist_rule, persist_rule_for_scope, rule_config_from_draft,
    summarize_project_policy,
};
pub use engine::{
    ApprovalOption, DefaultPolicyEngine, NO_WILDCARD_PERSIST_BLACKLIST, PolicyEngine,
    PolicyEvalInput, RuleSuggester, SAFE_SUBCOMMAND_TOOLS, SuggestedApproval,
    is_safe_readonly_subcommand,
};
pub use error::{NormalizeError, PersistError, PolicyConfigError, SandboxError};
pub use model::{
    ConfigTier, DecisionTrace, EvaluationResult, IgnoredRuleEntry, McpAnnotations, ParseStatus,
    ParsedCommand, PermissionMode, PersistScope, PolicyDecision, RiskLevel, RuleDraft, RuleRef,
    SandboxMode, ServerTrust, ToolAction, TraceCandidate, WorkspaceTrust, WorkspaceWriteConfig,
    WriteOpKind,
};
pub use normalizer::{ActionNormalizer, DefaultActionNormalizer, NormalizeContext};
pub use risk::compute_risk_badges;
pub use sandbox::{
    DEFAULT_MAX_OUTPUT_BYTES, DEFAULT_SECRET_ENV_SCRUB_KEYS, DEFAULT_SHELL_TIMEOUT,
    LinuxBwrapRuntime, MacOsSeatbeltRuntime, SANDBOX_EXEC_PATH, SandboxAvailability,
    SandboxCapability, SandboxExecOutput, SandboxFuture, SandboxProfile, SandboxProfileBuilder,
    SandboxRuntime, SandboxViolation, ShellExecSpec, UnavailableSandboxRuntime, build_bwrap_args,
    classify_sandbox_violation, default_sandbox_runtime, render_seatbelt_profile, scrub_env,
};
pub use session_store::{SessionRuleEntry, SessionRuleStore};
