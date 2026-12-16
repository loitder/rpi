//! Structured permission audit logging, secret redaction, and policy introspection diagnostics.

pub mod diag;
pub mod logger;
pub mod redact;

pub use diag::{
    EffectiveRuleSummary, PermissionsDiagnosticView, SessionGrantSummary, ShadowedRuleWarning,
    inspect_policy_snapshot, summarize_compiled_rule,
};
pub use logger::{
    AuditSink, DEFAULT_IN_MEMORY_AUDIT_CAPACITY, DecisionSource, FanoutAuditSink,
    InMemoryAuditSink, JsonlAuditLogger, PermissionAuditEvent, summarize_action_redacted,
    utc_now_rfc3339,
};
pub use redact::{REDACTED_PLACEHOLDER, redact_secrets};
