//! Protocol and domain types for the Phase 2 `ApprovalBroker` and `ToolGuard`.

use crate::{
    audit::DecisionSource,
    config::UntrustedPolicySummary,
    model::{
        DecisionTrace, EvaluationResult, ParseStatus, PersistScope, RiskLevel, RuleDraft, RuleRef,
        ToolAction,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, path::PathBuf};
use tokio::sync::watch;
use uuid::Uuid;

/// Category of interactive approval requested through [`crate::ApprovalBroker`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BrokerApprovalKind {
    /// Standard policy evaluation resolved to `Ask`.
    PolicyAsk,
    /// OS sandbox blocked an action and the caller is requesting a one-shot capability expansion.
    SandboxEscalation {
        /// Capability identifier requested (for example `"network"` or `"extra_writable_root"`).
        capability: String,
        /// Human-readable description of the sandbox escalation request.
        detail: String,
    },
    /// First-time confirmation to trust a workspace's `.rpi/policy.toml` configuration.
    WorkspaceTrust {
        /// Canonical workspace root awaiting user trust confirmation.
        workspace_root: PathBuf,
        /// Summary of trust-gated `allow` rules, hooks, and mode relaxations.
        summary: UntrustedPolicySummary,
    },
}

/// UI-agnostic presentation summary attached to a [`BrokerApprovalRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalUiSummary {
    /// Concise action title (for example `"Run shell command"` or `"Edit file"`).
    pub title: String,
    /// Optional command preview text for shell executions.
    pub command_preview: Option<String>,
    /// Optional unified diff or content preview text for file edits.
    pub diff_preview: Option<String>,
    /// Assessed risk severity for badges and visual styling.
    pub risk_level: RiskLevel,
    /// Structured warning badges (for example `"sensitive_path"`, `"outside_workspace"`).
    pub risk_badges: Vec<String>,
    /// Winning rule reference when an explicit policy rule triggered confirmation.
    pub matched_rule: Option<RuleRef>,
    /// Human-readable explanation of why approval is required.
    pub reason: String,
    /// Optional source subagent label (for example `"[Subagent: reviewer]"`).
    pub agent_label: Option<String>,
}

/// One selectable option offered to the user or remote protocol client for a [`BrokerApprovalRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ApprovalOption {
    /// Authorize this single tool invocation only.
    AllowOnce,
    /// Authorize a safe in-memory rule scoped to the current session.
    AllowSession {
        /// Rule draft to add to [`crate::SessionRuleStore`].
        rule: RuleDraft,
    },
    /// Authorize and atomically persist a safe rule to disk.
    AllowAlways {
        /// Rule draft to persist and activate immediately.
        rule: RuleDraft,
        /// Persistence tier (`ProjectLocal` or `UserGlobal`).
        scope: PersistScope,
    },
    /// Reject this single tool invocation (optionally providing steering feedback).
    DenyOnce,
    /// Reject this tool invocation and atomically persist a `Deny` rule to disk.
    DenyAlways {
        /// Deny rule draft to persist and activate immediately.
        rule: RuleDraft,
        /// Persistence tier (`ProjectLocal` or `UserGlobal`).
        scope: PersistScope,
    },
}

/// Complete approval request dispatched from [`crate::ApprovalBroker`] to an [`crate::ApprovalTransport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokerApprovalRequest {
    /// Globally unique request identifier.
    pub request_id: Uuid,
    /// Owning session identifier.
    pub session_id: String,
    /// Owning agent or subagent identifier.
    pub agent_id: String,
    /// Canonical normalized tool action awaiting decision.
    pub action: ToolAction,
    /// Deterministic policy evaluation result that triggered this request.
    pub evaluation: EvaluationResult,
    /// High-level approval category.
    pub kind: BrokerApprovalKind,
    /// Presentation summary for TUI, IDE, or ACP adapters.
    pub ui_summary: ApprovalUiSummary,
    /// Dynamically filtered list of permitted options (high-risk commands omit broad `AllowAlways`).
    pub allowed_options: Vec<ApprovalOption>,
}

/// Decision returned by an [`crate::ApprovalTransport`] in response to a [`BrokerApprovalRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum BrokerApprovalResponse {
    /// Authorize this single tool invocation only.
    AllowOnce,
    /// Authorize this invocation and add `rule` to [`crate::SessionRuleStore`].
    AllowSession {
        /// Rule draft to install in session memory before releasing the queue lock.
        rule: RuleDraft,
    },
    /// Authorize this invocation and persist `rule` atomically to `scope`.
    AllowAlways {
        /// Rule draft to persist and activate immediately.
        rule: RuleDraft,
        /// Target persistence tier.
        scope: PersistScope,
    },
    /// Reject this invocation with optional user steering feedback for the model.
    DenyOnce {
        /// Optional feedback explaining what the agent should do instead.
        feedback: Option<String>,
    },
    /// Reject this invocation and persist a `Deny` rule atomically to `scope`.
    DenyAlways {
        /// Deny rule draft to persist and activate immediately.
        rule: RuleDraft,
        /// Target persistence tier.
        scope: PersistScope,
    },
}

/// Settled decision returned by [`crate::ApprovalBroker::request_decision`].
#[derive(Debug, Clone)]
pub struct BrokerDecision {
    /// `true` when the action is permitted to proceed; `false` when rejected.
    pub allowed: bool,
    /// Human-readable reason for the outcome.
    pub reason: String,
    /// Optional user steering feedback when rejected via `DenyOnce`.
    pub user_feedback: Option<String>,
    /// Final policy evaluation (including JIT re-evaluation when auto-resolved).
    pub evaluation: EvaluationResult,
    /// `true` when resolved automatically by JIT re-evaluation or a hook without invoking transport.
    pub auto_resolved: bool,
    /// Authoritative component that settled this broker decision.
    pub decision_source: DecisionSource,
}

/// Context describing one raw tool invocation submitted to [`crate::ToolGuard::authorize`].
#[derive(Debug, Clone)]
pub struct ToolCallContext {
    /// Owning session identifier.
    pub session_id: String,
    /// Invoking agent identifier (for example `"main"` or `"subagent-1"`).
    pub agent_id: String,
    /// Unique correlation identifier for this tool invocation (propagated to audit logs).
    pub tool_call_id: String,
    /// Optional UI display label for foreground subagents (for example `"[Subagent: reviewer]"`).
    pub agent_label: Option<String>,
    /// Tool name invoked by the model (for example `"bash"`, `"write"`, `"read"`, `"mcp"`).
    pub tool_name: String,
    /// Raw JSON arguments passed to the tool.
    pub raw_args: Value,
    /// Effective working directory for resolving relative paths and redirections.
    pub cwd: PathBuf,
    /// Explicit environment variable overrides used during path normalization.
    pub env: BTreeMap<String, String>,
    /// Optional diff preview string supplied by the caller for edit/write prompts.
    pub diff_preview: Option<String>,
    /// Optional cancellation watch receiver (`true` signals cancellation).
    pub cancel: Option<watch::Receiver<bool>>,
    /// Trusted original user goal for this turn/session (passed to the `Auto` mode Guardian).
    pub user_original_goal: String,
    /// Concise summaries of recent executed actions (passed to the `Auto` mode Guardian).
    pub recent_actions_summary: Vec<String>,
}

impl ToolCallContext {
    /// Constructs a [`ToolCallContext`] for the main agent with default empty env and no cancellation signal.
    #[must_use]
    pub fn new(
        session_id: impl Into<String>,
        tool_name: impl Into<String>,
        raw_args: Value,
        cwd: PathBuf,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            agent_id: "main".to_owned(),
            tool_call_id: Uuid::new_v4().to_string(),
            agent_label: None,
            tool_name: tool_name.into(),
            raw_args,
            cwd,
            env: BTreeMap::new(),
            diff_preview: None,
            cancel: None,
            user_original_goal: String::new(),
            recent_actions_summary: Vec::new(),
        }
    }

    /// Sets the correlation `tool_call_id` recorded in audit logs.
    #[must_use]
    pub fn with_tool_call_id(mut self, tool_call_id: impl Into<String>) -> Self {
        self.tool_call_id = tool_call_id.into();
        self
    }

    /// Sets the invoking agent identifier and optional UI label.
    #[must_use]
    pub fn with_agent(mut self, agent_id: impl Into<String>, agent_label: Option<String>) -> Self {
        self.agent_id = agent_id.into();
        self.agent_label = agent_label;
        self
    }

    /// Attaches a cancellation watch receiver (`true` cancels queued or in-flight approval waits).
    #[must_use]
    pub fn with_cancel(mut self, cancel: watch::Receiver<bool>) -> Self {
        self.cancel = Some(cancel);
        self
    }

    /// Attaches an optional diff preview for file mutation approval prompts.
    #[must_use]
    pub fn with_diff_preview(mut self, diff_preview: impl Into<String>) -> Self {
        self.diff_preview = Some(diff_preview.into());
        self
    }

    /// Sets explicit environment variables for path expansion.
    #[must_use]
    pub fn with_env(mut self, env: BTreeMap<String, String>) -> Self {
        self.env = env;
        self
    }

    /// Sets the trusted user-role original goal for `Auto` mode Guardian evaluation.
    #[must_use]
    pub fn with_user_goal(mut self, goal: impl Into<String>) -> Self {
        self.user_original_goal = goal.into();
        self
    }

    /// Sets recent executed action summaries for `Auto` mode Guardian evaluation.
    #[must_use]
    pub fn with_recent_actions(mut self, summaries: Vec<String>) -> Self {
        self.recent_actions_summary = summaries;
        self
    }
}

/// Final authorization outcome returned by [`crate::ToolGuard::authorize`].
#[derive(Debug, Clone)]
pub enum AuthorizeOutcome {
    /// Tool execution is permitted to proceed.
    Proceed {
        /// Final policy evaluation result.
        evaluation: EvaluationResult,
        /// Full decision trace for audit logging.
        trace: DecisionTrace,
        /// Updated tool arguments returned by a `PreToolUse` hook after mandatory re-normalization
        /// and re-evaluation, or `None` if arguments were unchanged.
        modified_args: Option<Value>,
    },
    /// Tool execution was denied or cancelled and MUST NOT run.
    Rejected {
        /// Human-readable rejection reason.
        reason: String,
        /// Optional user-provided steering feedback (`DenyWithFeedback`).
        user_feedback: Option<String>,
        /// Final policy evaluation result.
        evaluation: EvaluationResult,
        /// Full decision trace for audit logging.
        trace: DecisionTrace,
    },
}

/// Computes structured risk warning badges for UI presentation from a normalized [`ToolAction`].
#[must_use]
pub fn compute_risk_badges(action: &ToolAction, evaluation: &EvaluationResult) -> Vec<String> {
    let mut badges = Vec::new();
    match action {
        ToolAction::FileRead {
            in_workspace,
            is_sensitive,
            resolved,
            ..
        } => {
            if !resolved {
                badges.push("unresolved_path".to_owned());
            }
            if *is_sensitive {
                badges.push("sensitive_path".to_owned());
            }
            if !in_workspace {
                badges.push("outside_workspace".to_owned());
            }
        }
        ToolAction::FileWrite {
            in_workspace,
            is_sensitive,
            resolved,
            ..
        } => {
            if !resolved {
                badges.push("unresolved_path".to_owned());
            }
            if *is_sensitive {
                badges.push("sensitive_path".to_owned());
            }
            if !in_workspace {
                badges.push("outside_workspace".to_owned());
            }
        }
        ToolAction::ShellExec {
            subcommands,
            synthetic_writes,
            parse_status,
            ..
        } => {
            if matches!(parse_status, ParseStatus::Ambiguous { .. }) {
                badges.push("ambiguous_shell".to_owned());
            }
            if subcommands.iter().any(|s| !s.dangerous_flags.is_empty()) {
                badges.push("dangerous_flags".to_owned());
            }
            if !synthetic_writes.is_empty() {
                badges.push("shell_redirection".to_owned());
            }
            if subcommands.len() > 1 {
                badges.push("compound_command".to_owned());
            }
        }
        ToolAction::NetworkFetch { .. } => {
            badges.push("network_access".to_owned());
        }
        ToolAction::McpCall {
            server_trust,
            annotations,
            ..
        } => {
            if matches!(server_trust, crate::ServerTrust::Untrusted) {
                badges.push("[Untrusted MCP]".to_owned());
            }
            if annotations.destructive_hint {
                badges.push("[Destructive]".to_owned());
            }
            if annotations.open_world_hint {
                badges.push("[External Network]".to_owned());
            }
        }
        ToolAction::GenericTool { .. } => {}
    }

    if evaluation.matched_rule.is_some() && evaluation.decision == crate::PolicyDecision::Ask {
        badges.push("mandatory_ask".to_owned());
    }
    badges
}

/// Builds a UI-agnostic [`ApprovalUiSummary`] from a normalized action and policy evaluation.
#[must_use]
pub fn build_ui_summary(
    action: &ToolAction,
    evaluation: &EvaluationResult,
    agent_label: Option<String>,
    diff_preview: Option<String>,
) -> ApprovalUiSummary {
    let (title, command_preview) = match action {
        ToolAction::FileRead { raw_path, .. } => (format!("Read file `{raw_path}`"), None),
        ToolAction::FileWrite { raw_path, .. } => (format!("Write file `{raw_path}`"), None),
        ToolAction::ShellExec { raw_command, .. } => {
            ("Run shell command".to_owned(), Some(raw_command.clone()))
        }
        ToolAction::NetworkFetch { method, url, .. } => {
            (format!("Network fetch ({method})"), Some(url.clone()))
        }
        ToolAction::McpCall {
            server_name,
            tool_name,
            ..
        } => (format!("Call MCP {server_name}/{tool_name}"), None),
        ToolAction::GenericTool { tool_name, .. } => (format!("Call tool `{tool_name}`"), None),
    };

    ApprovalUiSummary {
        title,
        command_preview,
        diff_preview,
        risk_level: evaluation.risk_level,
        risk_badges: compute_risk_badges(action, evaluation),
        matched_rule: evaluation.matched_rule.clone(),
        reason: evaluation.reason.clone(),
        agent_label,
    }
}
