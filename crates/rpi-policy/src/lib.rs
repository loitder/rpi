//! Pure, UI-independent permission policy engine and interactive approval broker for `rpi`.
//!
//! This crate delivers the core permission & approval kernel components:
//! - [`config`] (`policy-config`): 5-tier TOML configuration discovery, schema validation,
//!   Workspace Trust gating & persistence, Managed governance lock enforcement, atomic rule
//!   persistence, and linear-time rule compilation.
//! - [`normalizer`] (`action-normalizer`): ancestor-first path normalization with symlink escape
//!   protection and a panic-free, depth-bounded POSIX/Bash AST command extractor.
//! - [`engine`] (`policy-engine`): stateless deterministic 4-step policy evaluation with full
//!   [`DecisionTrace`] diagnostics and [`RuleSuggester`] safe prefix extraction.
//! - [`broker`] (`approval-broker`): serialized concurrent [`ApprovalBroker`] with Just-in-Time
//!   re-evaluation, [`SessionRuleStore`], [`ApprovalTransport`] (Headless & ACP), [`ToolGuard`],
//!   and monotonic subagent policy derivation.
//! - [`hooks`] (`hook-and-guardian`): programmable `PreToolUse` and `PermissionRequest` hooks
//!   (local Command stdin/stdout JSON and HTTP webhooks) with fail-closed enforcement.
//! - [`guardian`] (`hook-and-guardian`): AI Safety Classifier / Guardian for `PermissionMode::Auto`
//!   with anti-injection prompt isolation, strict JSON schema parsing, [`HeuristicSafetyClassifier`],
//!   and fail-safe [`GuardianEvaluator`].
//! - [`audit`] (`audit-and-diag`): structured secret-redacted [`PermissionAuditEvent`] logging
//!   ([`JsonlAuditLogger`], [`InMemoryAuditSink`], [`FanoutAuditSink`]) and policy introspection
//!   diagnostics with shadowed-rule detection.
//! - [`sandbox`] (`sandbox-runtime`): platform-independent [`SandboxProfile`] compiler, macOS
//!   Seatbelt and Linux Bubblewrap backends, violation classification, and one-shot dynamic
//!   escalation via [`SandboxExecutor`].
//! - [`error`]: centralized error types (`PolicyConfigError`, `NormalizeError`, `PersistError`,
//!   `TransportError`, `BrokerError`, `SandboxError`, `HookError`, `ClassifierError`, `AuditError`).

pub mod audit;
pub mod broker;
pub mod config;
pub mod engine;
pub mod error;
pub mod guardian;
pub mod hooks;
pub mod model;
pub mod normalizer;
pub mod sandbox;

pub use audit::{
    AuditSink, DEFAULT_IN_MEMORY_AUDIT_CAPACITY, DecisionSource, EffectiveRuleSummary,
    FanoutAuditSink, InMemoryAuditSink, JsonlAuditLogger, PermissionAuditEvent,
    PermissionsDiagnosticView, REDACTED_PLACEHOLDER, SessionGrantSummary, ShadowedRuleWarning,
    inspect_policy_snapshot, redact_secrets, summarize_action_redacted, summarize_compiled_rule,
    utc_now_rfc3339,
};

pub use broker::{
    AcpApprovalAdapter, AcpRpcSender, ApprovalBroker, ApprovalOption, ApprovalTransport,
    ApprovalUiSummary, AuthorizeOutcome, BoxAcpFuture, BoxApprovalFuture, BrokerApprovalKind,
    BrokerApprovalRequest, BrokerApprovalResponse, BrokerDecision, CanUseToolCallback,
    FnCanUseTool, HeadlessTransport, SdkApprovalTransport, SessionRuleEntry, SessionRuleStore,
    SubagentPolicyScope, SubagentProfile, ToolCallContext, ToolGuard, TransportFuture,
    build_ui_summary, compute_risk_badges, derive_subagent_policy,
};
pub use config::{
    CliPolicyArgs, CompiledGlob, CompiledRule, DefaultsConfig, FsPolicyConfigLoader,
    GitignoreStatus, GovernanceConfig, GovernancePolicy, HookConfig, McpServerConfig,
    PolicyConfigLoader, PolicyFile, PolicyPaths, PolicySnapshot, RuleConfig,
    SUPPORTED_POLICY_VERSION, SandboxConfig, SandboxModeName, StringOrVec, UntrustedPolicySummary,
    WorkspaceTrustStore, check_local_policy_gitignored, persist_rule, persist_rule_for_scope,
    rule_config_from_draft, summarize_project_policy,
};
pub use engine::{
    DefaultPolicyEngine, NO_WILDCARD_PERSIST_BLACKLIST, PolicyEngine, PolicyEvalInput,
    RuleSuggester, SAFE_SUBCOMMAND_TOOLS, SuggestedApproval,
};
pub use error::{
    AuditError, BrokerError, ClassifierError, HookError, NormalizeError, PersistError,
    PolicyConfigError, SandboxError, TransportError,
};
pub use guardian::{
    ClassifierDecision, ClassifierFuture, ClassifierInput, ClassifierVerdict,
    DEFAULT_GUARDIAN_CONFIDENCE_THRESHOLD, DEFAULT_GUARDIAN_TIMEOUT_SECS, GuardianConfig,
    GuardianEvaluator, GuardianOutcome, GuardianPrompt, HeuristicSafetyClassifier,
    SafetyClassifier, build_guardian_prompt, parse_guardian_verdict,
};
pub use hooks::{
    CompiledHook, DEFAULT_HOOK_MAX_OUTPUT_BYTES, DEFAULT_HOOK_TIMEOUT_MS, HookEvent, HookExecutor,
    HookHandler, HookPayload, MAX_HOOK_TIMEOUT_MS, MAX_MODIFY_INPUT_ITERATIONS,
    PermissionRequestHookOutput, PermissionRequestOutcome, PreToolUseHookOutput, PreToolUseOutcome,
};
pub use model::{
    ConfigTier, DecisionTrace, EvaluationResult, IgnoredRuleEntry, McpAnnotations, ParseStatus,
    ParsedCommand, PermissionMode, PersistScope, PolicyDecision, RiskLevel, RuleDraft, RuleRef,
    SandboxMode, ServerTrust, ToolAction, TraceCandidate, WorkspaceTrust, WorkspaceWriteConfig,
    WriteOpKind,
};
pub use normalizer::{ActionNormalizer, DefaultActionNormalizer, NormalizeContext};
pub use sandbox::{
    DEFAULT_MAX_OUTPUT_BYTES, DEFAULT_SECRET_ENV_SCRUB_KEYS, DEFAULT_SHELL_TIMEOUT,
    LinuxBwrapRuntime, MacOsSeatbeltRuntime, SANDBOX_EXEC_PATH, SandboxAvailability,
    SandboxCapability, SandboxExecOutput, SandboxExecutor, SandboxFuture, SandboxProfile,
    SandboxProfileBuilder, SandboxRuntime, SandboxViolation, SandboxViolationClassifier,
    ShellExecSpec, UnavailableSandboxRuntime, build_bwrap_args, default_sandbox_runtime,
    render_seatbelt_profile, scrub_env,
};
