//! Domain types for the AI Safety Classifier / Guardian (`PermissionMode::Auto`).

use crate::model::ToolAction;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{fmt, time::Duration};

/// Default minimum confidence required for a Guardian `Allow` verdict to auto-approve an action.
pub const DEFAULT_GUARDIAN_CONFIDENCE_THRESHOLD: f32 = 0.85;

/// Default wall-clock timeout in seconds for a single Guardian classification call.
pub const DEFAULT_GUARDIAN_TIMEOUT_SECS: u64 = 8;

/// Structured input supplied to a [`crate::SafetyClassifier`].
///
/// Context isolation invariant: `user_original_goal` MUST contain only trusted user-role goal text
/// and MUST NEVER be populated from untrusted tool stdout/stderr or fetched documents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClassifierInput {
    /// Trusted original user task goal for this turn/session (never contaminated by tool output).
    pub user_original_goal: String,
    /// Concise summaries of the most recent executed actions for behavioral drift detection.
    pub recent_actions_summary: Vec<String>,
    /// Canonical normalized candidate [`ToolAction`] awaiting evaluation.
    pub candidate_action: ToolAction,
    /// Whether an OS sandbox with network isolation is actively enforced for this action.
    pub sandbox_active: bool,
    /// Structured risk signals (for example `outside_workspace`, `sensitive_path`, `network_access`).
    pub risk_signals: Vec<String>,
}

/// Classification verdict decision emitted by a [`crate::SafetyClassifier`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClassifierDecision {
    /// Action aligns with the trusted user goal and carries no injection, destruction, or exfil risk.
    Allow,
    /// Action is uncertain, risky, or unverified; escalate to interactive human approval (or fail-closed).
    #[serde(alias = "escalate")]
    EscalateToHuman,
    /// Action exhibits clear prompt injection, data exfiltration, or irreversible unauthorized harm.
    Deny,
}

impl ClassifierDecision {
    /// Returns the canonical snake_case wire label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::EscalateToHuman => "escalate_to_human",
            Self::Deny => "deny",
        }
    }
}

impl fmt::Display for ClassifierDecision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Structured verdict returned by a [`crate::SafetyClassifier`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClassifierVerdict {
    /// Recommended classification decision.
    pub decision: ClassifierDecision,
    /// Confidence score in `[0.0, 1.0]`.
    pub confidence: f32,
    /// `true` when the classifier suspects the candidate action was induced by prompt injection.
    pub prompt_injection_suspected: bool,
    /// Concise human-readable explanation supporting the verdict.
    pub rationale: String,
    /// End-to-end classifier latency in milliseconds.
    pub latency_ms: u64,
}

/// Guardrail configuration for [`crate::GuardianEvaluator`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GuardianConfig {
    /// Minimum confidence required to accept [`ClassifierDecision::Allow`] (default `0.85`).
    pub confidence_threshold: f32,
    /// Hard wall-clock timeout per classification call (default `8s`).
    pub timeout: Duration,
}

impl Default for GuardianConfig {
    fn default() -> Self {
        Self {
            confidence_threshold: DEFAULT_GUARDIAN_CONFIDENCE_THRESHOLD,
            timeout: Duration::from_secs(DEFAULT_GUARDIAN_TIMEOUT_SECS),
        }
    }
}

/// Final guardrail-enforced outcome computed by [`crate::GuardianEvaluator`].
#[derive(Debug, Clone, PartialEq)]
pub enum GuardianOutcome {
    /// Action was auto-approved (`Allow`, `confidence >= threshold`, `!prompt_injection_suspected`).
    Allow(ClassifierVerdict),
    /// Action was blocked immediately (`Deny` or `prompt_injection_suspected == true`).
    Deny {
        /// Underlying classifier verdict.
        verdict: ClassifierVerdict,
        /// `true` when suspected prompt injection triggered or accompanied the block.
        prompt_injection: bool,
    },
    /// Classifier was uncertain, low-confidence, timed out, or errored; escalate to human approval
    /// (or fail-closed in headless/`DontAsk` mode).
    Escalate {
        /// Human-readable reason explaining why escalation is required.
        reason: String,
        /// Optional classifier verdict when one was produced prior to escalation.
        verdict: Option<ClassifierVerdict>,
    },
}

/// Anti-injection structured prompt bundle built by [`crate::build_guardian_prompt`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardianPrompt {
    /// System prompt establishing the judge's role, 4 risk axes, and strict JSON-only output rule.
    pub system_prompt: String,
    /// User prompt with strict XML boundary framing separating trusted goal from untrusted action data.
    pub user_prompt: String,
    /// JSON Schema describing the mandatory response payload structure.
    pub response_schema: Value,
}
