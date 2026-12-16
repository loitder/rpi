//! Stateless deterministic 4-step policy evaluation engine.
//!
//! Evaluation order:
//! 1. Mode filter (`modes.is_empty() || modes.contains(&effective_mode)`).
//! 2. Hard red-line `Deny` across all active tiers (Managed first, overriding `BypassPermissions`).
//! 3. Explicit `Ask`/`Allow` competition sorted by `(tier.rank() DESC, priority DESC, Ask > Allow)`.
//! 4. Mode × Action default fallback matrix (with `AutoEval` signaling and Fail-Closed invariants).

use crate::{
    config::{CompiledRule, PolicySnapshot},
    model::{
        DecisionTrace, EvaluationResult, ParseStatus, ParsedCommand, PermissionMode,
        PolicyDecision, RiskLevel, RuleDraft, RuleRef, SandboxMode, ServerTrust, ToolAction,
        TraceCandidate, WorkspaceWriteConfig,
    },
};
use std::{cmp::Ordering, path::Path};

/// Commands prohibited from generating broad prefix-based `AllowAlways` rule suggestions.
const NO_WILDCARD_PERSIST_COMMANDS: &[&str] = &[
    "sh", "bash", "zsh", "dash", "ksh", "python", "python3", "node", "ruby", "perl", "php", "lua",
    "rm", "mv", "chmod", "chown", "sudo", "su", "dd", "mkfs", "curl", "wget", "nc", "ssh", "scp",
    "docker", "podman", "eval", "xargs",
];

/// Multi-level CLI tools eligible for 2-to-3 token subcommand prefix suggestions.
const SUBCOMMAND_TOOLS: &[&str] = &[
    "git", "cargo", "npm", "pnpm", "yarn", "go", "pytest", "make", "gh", "kubectl",
];

/// Input bundle passed to [`PolicyEngine::evaluate`].
#[derive(Debug, Clone)]
pub struct PolicyEvalInput<'a> {
    /// Normalized [`ToolAction`] to evaluate.
    pub action: ToolAction,
    /// Requested [`PermissionMode`] (subject to Managed governance locks).
    pub mode: PermissionMode,
    /// Active [`SandboxMode`].
    pub sandbox_mode: SandboxMode,
    /// Whether an OS sandbox backend with full network isolation is actively enforced for this call.
    ///
    /// Must be `true` ONLY when [`crate::SandboxAvailability::is_enforced_with_network_isolation`]
    /// is `true` and the runtime will execute the command inside that sandbox.
    pub sandbox_active: bool,
    /// Optional session-scoped rules (evaluated at [`crate::ConfigTier::SessionMemory`]).
    pub session_rules: &'a [CompiledRule],
}

/// Stateless pure-function policy evaluation contract.
pub trait PolicyEngine {
    /// Deterministically evaluates `req` against `snapshot`, returning verdict and full [`DecisionTrace`].
    fn evaluate(&self, snapshot: &PolicySnapshot, req: &PolicyEvalInput<'_>) -> EvaluationResult;
}

/// Default production implementation of [`PolicyEngine`].
#[derive(Debug, Clone, Default)]
pub struct DefaultPolicyEngine;

impl DefaultPolicyEngine {
    /// Creates a new [`DefaultPolicyEngine`].
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl PolicyEngine for DefaultPolicyEngine {
    fn evaluate(&self, snapshot: &PolicySnapshot, req: &PolicyEvalInput<'_>) -> EvaluationResult {
        let mut notes = Vec::new();
        let effective_mode = enforce_managed_governance(snapshot, req.mode, &mut notes);

        match &req.action {
            ToolAction::ShellExec {
                raw_command,
                subcommands,
                synthetic_writes,
                parse_status,
                ..
            } => evaluate_shell_exec(
                snapshot,
                effective_mode,
                &req.sandbox_mode,
                req.sandbox_active,
                req.session_rules,
                raw_command,
                subcommands,
                synthetic_writes,
                parse_status,
                notes,
            ),
            action => evaluate_single_action(
                snapshot,
                effective_mode,
                &req.sandbox_mode,
                req.session_rules,
                action,
                notes,
            ),
        }
    }
}

fn enforce_managed_governance(
    snapshot: &PolicySnapshot,
    requested: PermissionMode,
    notes: &mut Vec<String>,
) -> PermissionMode {
    if snapshot.governance.disable_bypass_mode && requested == PermissionMode::BypassPermissions {
        notes.push(
            "BypassPermissions disabled by Managed governance policy; clamped to Default"
                .to_owned(),
        );
        return PermissionMode::Default;
    }
    if snapshot.governance.disable_auto_mode && requested == PermissionMode::Auto {
        notes
            .push("Auto mode disabled by Managed governance policy; clamped to Default".to_owned());
        return PermissionMode::Default;
    }
    requested
}

fn active_rules<'a>(
    snapshot: &'a PolicySnapshot,
    session_rules: &'a [CompiledRule],
    mode: PermissionMode,
) -> Vec<&'a CompiledRule> {
    snapshot
        .rules
        .iter()
        .chain(session_rules.iter())
        .filter(|rule| rule.modes.is_empty() || rule.modes.contains(&mode))
        .collect()
}

fn evaluate_single_action(
    snapshot: &PolicySnapshot,
    mode: PermissionMode,
    sandbox_mode: &SandboxMode,
    session_rules: &[CompiledRule],
    action: &ToolAction,
    mut notes: Vec<String>,
) -> EvaluationResult {
    let rules = active_rules(snapshot, session_rules, mode);
    let matched: Vec<&CompiledRule> = rules
        .into_iter()
        .filter(|rule| rule_matches_non_shell(rule, action, &snapshot.workspace_root))
        .collect();

    let candidates: Vec<TraceCandidate> = matched.iter().map(|r| to_candidate(r)).collect();

    if let Some(winner) = select_winning_rule(&matched) {
        let mut decision = winner.effect;
        if decision == PolicyDecision::Ask && mode == PermissionMode::DontAsk {
            decision = PolicyDecision::Deny;
            notes.push("converted explicit Ask to Deny under dont_ask mode".to_owned());
        }
        let reason = winner.reason.clone().unwrap_or_else(|| {
            format!(
                "matched rule `{}` in tier `{}` ({})",
                winner.id, winner.tier, winner.effect
            )
        });
        let matched_ref = RuleRef {
            tier: winner.tier,
            rule_id: winner.id.clone(),
        };
        let risk_level =
            compute_risk_level(action, decision, sandbox_mode, &snapshot.workspace_root);
        let suggested_rule = if decision == PolicyDecision::Ask {
            suggest_rule_for_action(action, &snapshot.workspace_root)
        } else {
            None
        };
        return EvaluationResult {
            decision,
            reason,
            risk_level,
            matched_rule: Some(matched_ref.clone()),
            suggested_rule,
            auto_eval_required: false,
            sub_results: Vec::new(),
            trace: DecisionTrace {
                mode,
                sandbox_mode: sandbox_mode.clone(),
                workspace_trust: snapshot.workspace_trust,
                candidates,
                winner: Some(matched_ref),
                ignored_rules: snapshot.ignored_untrusted.clone(),
                notes,
            },
        };
    }

    // Step 4: Default fallback matrix.
    let (decision, auto_eval_required, reason) =
        fallback_non_shell(action, mode, sandbox_mode, &snapshot.workspace_root);
    notes.push(format!("fallback matrix decision: {decision}"));
    let risk_level = compute_risk_level(action, decision, sandbox_mode, &snapshot.workspace_root);
    let suggested_rule = if decision == PolicyDecision::Ask {
        suggest_rule_for_action(action, &snapshot.workspace_root)
    } else {
        None
    };

    EvaluationResult {
        decision,
        reason,
        risk_level,
        matched_rule: None,
        suggested_rule,
        auto_eval_required,
        sub_results: Vec::new(),
        trace: DecisionTrace {
            mode,
            sandbox_mode: sandbox_mode.clone(),
            workspace_trust: snapshot.workspace_trust,
            candidates,
            winner: None,
            ignored_rules: snapshot.ignored_untrusted.clone(),
            notes,
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn evaluate_shell_exec(
    snapshot: &PolicySnapshot,
    mode: PermissionMode,
    sandbox_mode: &SandboxMode,
    sandbox_active: bool,
    session_rules: &[CompiledRule],
    raw_command: &str,
    subcommands: &[ParsedCommand],
    synthetic_writes: &[ToolAction],
    parse_status: &ParseStatus,
    mut notes: Vec<String>,
) -> EvaluationResult {
    let rules = active_rules(snapshot, session_rules, mode);

    // Check whole-command explicit Deny rules (e.g. `command_regex` matching the raw command
    // or unconditional `tool = "shell_exec"` / `"*"` Deny) so even empty/unparseable commands
    // respect hard red-line Denies.
    let whole_cmd_denies: Vec<&CompiledRule> = rules
        .iter()
        .copied()
        .filter(|rule| {
            rule.effect == PolicyDecision::Deny && rule_matches_shell_raw(rule, raw_command)
        })
        .collect();

    let mut sub_results = Vec::with_capacity(subcommands.len() + synthetic_writes.len());
    let mut all_candidates = Vec::new();

    for deny_rule in &whole_cmd_denies {
        all_candidates.push(to_candidate(deny_rule));
    }

    for subcmd in subcommands {
        let sub_res =
            evaluate_shell_subcommand(snapshot, mode, sandbox_mode, sandbox_active, &rules, subcmd);
        all_candidates.extend(sub_res.trace.candidates.clone());
        sub_results.push(sub_res);
    }

    for write_action in synthetic_writes {
        let write_res = evaluate_single_action(
            snapshot,
            mode,
            sandbox_mode,
            session_rules,
            write_action,
            vec!["synthesized from shell output redirection".to_owned()],
        );
        all_candidates.extend(write_res.trace.candidates.clone());
        sub_results.push(write_res);
    }

    // If a whole-command Deny matched and no subcommand already produced an even higher-priority Deny,
    // surface the whole-command Deny immediately.
    if let Some(raw_deny) = select_winning_rule(&whole_cmd_denies) {
        let matched_ref = RuleRef {
            tier: raw_deny.tier,
            rule_id: raw_deny.id.clone(),
        };
        let reason = raw_deny.reason.clone().unwrap_or_else(|| {
            format!(
                "shell command matched deny rule `{}` in tier `{}`",
                raw_deny.id, raw_deny.tier
            )
        });
        notes.push(format!("whole-command red-line deny: {}", raw_deny.id));
        return EvaluationResult {
            decision: PolicyDecision::Deny,
            reason,
            risk_level: RiskLevel::Critical,
            matched_rule: Some(matched_ref.clone()),
            suggested_rule: None,
            auto_eval_required: false,
            sub_results,
            trace: DecisionTrace {
                mode,
                sandbox_mode: sandbox_mode.clone(),
                workspace_trust: snapshot.workspace_trust,
                candidates: all_candidates,
                winner: Some(matched_ref),
                ignored_rules: snapshot.ignored_untrusted.clone(),
                notes,
            },
        };
    }

    // Handle empty subcommands + empty synthetic writes (e.g. unparseable oversized input or blank command).
    if sub_results.is_empty() {
        let (decision, auto_eval_required, risk_level, reason) = match parse_status {
            ParseStatus::Ambiguous { reason } => {
                let decision = fail_closed_for_mode(mode);
                notes.push(format!("ambiguous shell command: {reason}"));
                (
                    decision,
                    false,
                    RiskLevel::High,
                    format!("ambiguous shell command cannot be auto-allowed: {reason}"),
                )
            }
            ParseStatus::Exact => {
                let (decision, auto_eval, reason) =
                    fallback_shell(snapshot, mode, sandbox_mode, sandbox_active);
                notes.push(format!("empty shell command fallback: {decision}"));
                (decision, auto_eval, RiskLevel::Medium, reason)
            }
        };
        return EvaluationResult {
            decision,
            reason,
            risk_level,
            matched_rule: None,
            suggested_rule: None,
            auto_eval_required,
            sub_results,
            trace: DecisionTrace {
                mode,
                sandbox_mode: sandbox_mode.clone(),
                workspace_trust: snapshot.workspace_trust,
                candidates: all_candidates,
                winner: None,
                ignored_rules: snapshot.ignored_untrusted.clone(),
                notes,
            },
        };
    }

    // Aggregate all subcommand & synthetic-write results via `max_severity(Deny > Ask > Allow)`.
    let mut final_decision = PolicyDecision::Allow;
    let mut max_risk = RiskLevel::Low;
    let mut winning_sub_idx: Option<usize> = None;

    for (idx, sub) in sub_results.iter().enumerate() {
        if sub.risk_level > max_risk {
            max_risk = sub.risk_level;
        }
        let rank_new = sub.decision.severity_rank();
        let rank_cur = final_decision.severity_rank();
        if rank_new > rank_cur
            || (rank_new == rank_cur
                && winning_sub_idx
                    .map(|prev| {
                        sub_results[prev].matched_rule.is_none() && sub.matched_rule.is_some()
                    })
                    .unwrap_or(true))
        {
            final_decision = sub.decision;
            winning_sub_idx = Some(idx);
        }
    }

    let mut matched_rule = winning_sub_idx.and_then(|idx| sub_results[idx].matched_rule.clone());
    let mut reason = winning_sub_idx
        .map(|idx| sub_results[idx].reason.clone())
        .unwrap_or_else(|| "shell command evaluated".to_owned());

    // `auto_eval_required` holds only when final decision is Ask, syntax is Exact, and every Ask sub-result allows auto-eval.
    let mut auto_eval_required = final_decision == PolicyDecision::Ask
        && matches!(parse_status, ParseStatus::Exact)
        && sub_results
            .iter()
            .filter(|s| s.decision == PolicyDecision::Ask)
            .all(|s| s.auto_eval_required);

    // Fail-Closed ambiguity downgrade: Ambiguous shell commands can NEVER resolve to Allow.
    if let ParseStatus::Ambiguous { reason: amb_reason } = parse_status {
        notes.push(format!("shell parse status is Ambiguous: {amb_reason}"));
        auto_eval_required = false;
        max_risk = max_risk.max(RiskLevel::High);
        if final_decision == PolicyDecision::Allow {
            final_decision = fail_closed_for_mode(mode);
            matched_rule = None;
            reason =
                format!("ambiguous shell command downgraded to {final_decision}: {amb_reason}");
        }
    }

    // Propagate sandbox auto-allow note into top-level trace when all sub-results resolved via sandbox auto-allow.
    if final_decision == PolicyDecision::Allow
        && matched_rule.is_none()
        && matches!(parse_status, ParseStatus::Exact)
        && reason == "auto-allowed inside active network-isolated OS sandbox"
    {
        notes.push("auto-allowed inside active network-isolated OS sandbox".to_owned());
    }

    let suggested_rule = if final_decision == PolicyDecision::Ask
        && matches!(parse_status, ParseStatus::Exact)
        && subcommands.len() == 1
        && synthetic_writes.is_empty()
        && subcommands[0].dangerous_flags.is_empty()
    {
        suggest_rule_for_shell(&subcommands[0])
    } else {
        None
    };

    EvaluationResult {
        decision: final_decision,
        reason,
        risk_level: max_risk,
        matched_rule: matched_rule.clone(),
        suggested_rule,
        auto_eval_required,
        sub_results,
        trace: DecisionTrace {
            mode,
            sandbox_mode: sandbox_mode.clone(),
            workspace_trust: snapshot.workspace_trust,
            candidates: all_candidates,
            winner: matched_rule,
            ignored_rules: snapshot.ignored_untrusted.clone(),
            notes,
        },
    }
}

fn evaluate_shell_subcommand(
    snapshot: &PolicySnapshot,
    mode: PermissionMode,
    sandbox_mode: &SandboxMode,
    sandbox_active: bool,
    active_rules: &[&CompiledRule],
    subcmd: &ParsedCommand,
) -> EvaluationResult {
    let mut notes = Vec::new();
    let matched: Vec<&CompiledRule> = active_rules
        .iter()
        .copied()
        .filter(|rule| rule_matches_shell_subcommand(rule, subcmd))
        .collect();
    let candidates: Vec<TraceCandidate> = matched.iter().map(|r| to_candidate(r)).collect();

    let (mut decision, mut auto_eval_required, mut matched_rule, mut reason) =
        if let Some(winner) = select_winning_rule(&matched) {
            let mut d = winner.effect;
            if d == PolicyDecision::Ask && mode == PermissionMode::DontAsk {
                d = PolicyDecision::Deny;
                notes.push("converted explicit Ask to Deny under dont_ask mode".to_owned());
            }
            let r = winner.reason.clone().unwrap_or_else(|| {
                format!(
                    "subcommand `{}` matched rule `{}` in tier `{}` ({})",
                    subcmd.raw, winner.id, winner.tier, winner.effect
                )
            });
            (
                d,
                false,
                Some(RuleRef {
                    tier: winner.tier,
                    rule_id: winner.id.clone(),
                }),
                r,
            )
        } else {
            let (d, auto_eval, r) = fallback_shell(snapshot, mode, sandbox_mode, sandbox_active);
            notes.push(format!(
                "shell subcommand `{}` fallback: {d} ({r})",
                subcmd.raw
            ));
            (d, auto_eval, None, r)
        };

    // Dangerous flag cap: dangerous flags can NEVER be silently Allowed!
    if !subcmd.dangerous_flags.is_empty() {
        let joined = subcmd.dangerous_flags.join(", ");
        notes.push(format!("detected dangerous flags: {joined}"));
        auto_eval_required = false;
        if decision == PolicyDecision::Allow {
            decision = fail_closed_for_mode(mode);
            matched_rule = None;
            reason = format!(
                "subcommand `{}` contains dangerous flags ({joined}); capped to {decision}",
                subcmd.raw
            );
        }
    }

    let risk_level = if decision == PolicyDecision::Deny {
        RiskLevel::Critical
    } else if !subcmd.dangerous_flags.is_empty() || decision == PolicyDecision::Ask {
        RiskLevel::High
    } else {
        RiskLevel::Medium
    };

    EvaluationResult {
        decision,
        reason,
        risk_level,
        matched_rule: matched_rule.clone(),
        suggested_rule: None,
        auto_eval_required,
        sub_results: Vec::new(),
        trace: DecisionTrace {
            mode,
            sandbox_mode: sandbox_mode.clone(),
            workspace_trust: snapshot.workspace_trust,
            candidates,
            winner: matched_rule,
            ignored_rules: Vec::new(),
            notes,
        },
    }
}

/// Applies Steps 2 & 3 of the deterministic precedence algorithm:
/// - Step 2: Any `Deny` wins immediately (sorted by `tier.rank() DESC, priority DESC, id ASC`).
/// - Step 3: Otherwise `Ask`/`Allow` sorted by `tier.rank() DESC, priority DESC, Ask > Allow, id ASC`.
fn select_winning_rule<'a>(matched: &[&'a CompiledRule]) -> Option<&'a CompiledRule> {
    if matched.is_empty() {
        return None;
    }

    let mut denies: Vec<&'a CompiledRule> = matched
        .iter()
        .copied()
        .filter(|r| r.effect == PolicyDecision::Deny)
        .collect();
    if !denies.is_empty() {
        denies.sort_by(|a, b| compare_rules(a, b));
        return Some(denies[0]);
    }

    let mut others: Vec<&'a CompiledRule> = matched.to_vec();
    others.sort_by(|a, b| compare_rules(a, b));
    Some(others[0])
}

fn compare_rules(a: &CompiledRule, b: &CompiledRule) -> Ordering {
    // 1. Higher tier rank wins (Managed 70 > RuntimeCli 60 > ProjectLocal 50 > SessionMemory 45 > ...).
    b.tier
        .rank()
        .cmp(&a.tier.rank())
        // 2. Higher priority within tier wins.
        .then_with(|| b.priority.cmp(&a.priority))
        // 3. On same tier & same priority, Ask beats Allow (and Deny beats both).
        .then_with(|| b.effect.severity_rank().cmp(&a.effect.severity_rank()))
        // 4. Deterministic tie-breaker by rule id.
        .then_with(|| a.id.cmp(&b.id))
}

fn to_candidate(rule: &CompiledRule) -> TraceCandidate {
    TraceCandidate {
        tier: rule.tier,
        rule_id: rule.id.clone(),
        effect: rule.effect,
        priority: rule.priority,
        reason: rule.reason.clone(),
    }
}

fn fail_closed_for_mode(mode: PermissionMode) -> PolicyDecision {
    match mode {
        PermissionMode::Plan | PermissionMode::DontAsk => PolicyDecision::Deny,
        PermissionMode::Default
        | PermissionMode::AcceptEdits
        | PermissionMode::Auto
        | PermissionMode::BypassPermissions => PolicyDecision::Ask,
    }
}

fn fallback_shell(
    snapshot: &PolicySnapshot,
    mode: PermissionMode,
    sandbox_mode: &SandboxMode,
    sandbox_active: bool,
) -> (PolicyDecision, bool, String) {
    let is_network_isolated_sandbox = sandbox_active
        && matches!(
            sandbox_mode,
            SandboxMode::ReadOnly
                | SandboxMode::WorkspaceWrite(WorkspaceWriteConfig {
                    network_access: false,
                    ..
                })
        );
    match mode {
        PermissionMode::Plan => (
            PolicyDecision::Deny,
            false,
            "unmatched shell execution is denied in plan mode".to_owned(),
        ),
        PermissionMode::DontAsk => (
            PolicyDecision::Deny,
            false,
            "unmatched shell execution is denied in dont_ask mode".to_owned(),
        ),
        PermissionMode::Default | PermissionMode::AcceptEdits => {
            if snapshot.auto_allow_bash_if_sandboxed && is_network_isolated_sandbox {
                (
                    PolicyDecision::Allow,
                    false,
                    "auto-allowed inside active network-isolated OS sandbox".to_owned(),
                )
            } else {
                (
                    PolicyDecision::Ask,
                    false,
                    "unmatched shell execution requires approval".to_owned(),
                )
            }
        }
        PermissionMode::Auto => (
            PolicyDecision::Ask,
            true,
            "requires AI safety classifier evaluation (auto mode)".to_owned(),
        ),
        PermissionMode::BypassPermissions => (
            PolicyDecision::Allow,
            false,
            "shell execution allowed in bypass_permissions mode".to_owned(),
        ),
    }
}

fn fallback_non_shell(
    action: &ToolAction,
    mode: PermissionMode,
    sandbox_mode: &SandboxMode,
    workspace_root: &Path,
) -> (PolicyDecision, bool, String) {
    match action {
        ToolAction::FileRead {
            in_workspace,
            is_sensitive,
            resolved,
            ..
        } => {
            if !resolved {
                let d = fail_closed_for_mode(mode);
                return (
                    d,
                    false,
                    "unresolved or dangling symlink path cannot be auto-allowed".to_owned(),
                );
            }
            if *is_sensitive {
                return match mode {
                    PermissionMode::Plan | PermissionMode::DontAsk => (
                        PolicyDecision::Deny,
                        false,
                        "sensitive file read is denied in read-only/dont_ask mode".to_owned(),
                    ),
                    PermissionMode::Default
                    | PermissionMode::AcceptEdits
                    | PermissionMode::Auto
                    | PermissionMode::BypassPermissions => (
                        PolicyDecision::Ask,
                        false,
                        "sensitive file read requires explicit approval".to_owned(),
                    ),
                };
            }
            if *in_workspace {
                (
                    PolicyDecision::Allow,
                    false,
                    "in-workspace non-sensitive file read is allowed by default".to_owned(),
                )
            } else {
                match mode {
                    PermissionMode::Plan
                    | PermissionMode::Default
                    | PermissionMode::AcceptEdits => (
                        PolicyDecision::Ask,
                        false,
                        "external directory file read requires approval".to_owned(),
                    ),
                    PermissionMode::Auto => (
                        PolicyDecision::Ask,
                        true,
                        "requires AI safety classifier evaluation (auto mode)".to_owned(),
                    ),
                    PermissionMode::DontAsk => (
                        PolicyDecision::Deny,
                        false,
                        "external directory file read is denied in dont_ask mode".to_owned(),
                    ),
                    PermissionMode::BypassPermissions => (
                        PolicyDecision::Allow,
                        false,
                        "external directory file read allowed in bypass_permissions mode"
                            .to_owned(),
                    ),
                }
            }
        }
        ToolAction::FileWrite {
            canonical_path,
            in_workspace,
            is_sensitive,
            resolved,
            ..
        } => {
            if !resolved {
                let d = fail_closed_for_mode(mode);
                return (
                    d,
                    false,
                    "unresolved or dangling symlink path cannot be written".to_owned(),
                );
            }
            let effective_sensitive = *is_sensitive
                || is_sandbox_protected_readonly(canonical_path, workspace_root, sandbox_mode);

            if effective_sensitive {
                return match mode {
                    PermissionMode::Plan | PermissionMode::DontAsk => (
                        PolicyDecision::Deny,
                        false,
                        "sensitive file write is denied in plan/dont_ask mode".to_owned(),
                    ),
                    PermissionMode::Default
                    | PermissionMode::AcceptEdits
                    | PermissionMode::Auto
                    | PermissionMode::BypassPermissions => (
                        PolicyDecision::Ask,
                        false,
                        "sensitive file write requires explicit approval".to_owned(),
                    ),
                };
            }

            if *in_workspace {
                match mode {
                    PermissionMode::Plan => (
                        PolicyDecision::Deny,
                        false,
                        "file write is denied in plan mode".to_owned(),
                    ),
                    PermissionMode::Default => (
                        PolicyDecision::Ask,
                        false,
                        "workspace file write requires approval in default mode".to_owned(),
                    ),
                    PermissionMode::AcceptEdits => (
                        PolicyDecision::Allow,
                        false,
                        "workspace non-sensitive file write allowed in accept_edits mode"
                            .to_owned(),
                    ),
                    PermissionMode::Auto => (
                        PolicyDecision::Ask,
                        true,
                        "requires AI safety classifier evaluation (auto mode)".to_owned(),
                    ),
                    PermissionMode::DontAsk => (
                        PolicyDecision::Deny,
                        false,
                        "workspace file write is denied in dont_ask mode".to_owned(),
                    ),
                    PermissionMode::BypassPermissions => (
                        PolicyDecision::Allow,
                        false,
                        "workspace file write allowed in bypass_permissions mode".to_owned(),
                    ),
                }
            } else {
                match mode {
                    PermissionMode::Plan | PermissionMode::DontAsk => (
                        PolicyDecision::Deny,
                        false,
                        "external directory file write is denied in plan/dont_ask mode".to_owned(),
                    ),
                    PermissionMode::Default
                    | PermissionMode::AcceptEdits
                    | PermissionMode::Auto => (
                        PolicyDecision::Ask,
                        false,
                        "external directory file write requires explicit approval".to_owned(),
                    ),
                    PermissionMode::BypassPermissions => (
                        PolicyDecision::Allow,
                        false,
                        "external directory file write allowed in bypass_permissions mode"
                            .to_owned(),
                    ),
                }
            }
        }
        ToolAction::NetworkFetch { .. } => match mode {
            PermissionMode::Plan | PermissionMode::DontAsk => (
                PolicyDecision::Deny,
                false,
                "network fetch is denied in plan/dont_ask mode".to_owned(),
            ),
            PermissionMode::Default | PermissionMode::AcceptEdits => (
                PolicyDecision::Ask,
                false,
                "network fetch requires approval".to_owned(),
            ),
            PermissionMode::Auto => (
                PolicyDecision::Ask,
                true,
                "requires AI safety classifier evaluation (auto mode)".to_owned(),
            ),
            PermissionMode::BypassPermissions => (
                PolicyDecision::Allow,
                false,
                "network fetch allowed in bypass_permissions mode".to_owned(),
            ),
        },
        ToolAction::McpCall {
            server_trust,
            annotations,
            ..
        } => {
            // Invariant 6 (Hints != Permissions): `read_only_hint` only allows when server is BuiltIn or Trusted.
            if matches!(server_trust, ServerTrust::BuiltIn | ServerTrust::Trusted)
                && annotations.read_only_hint
            {
                (
                    PolicyDecision::Allow,
                    false,
                    "read-only call to trusted MCP server allowed by default".to_owned(),
                )
            } else {
                match mode {
                    PermissionMode::Plan | PermissionMode::DontAsk => (
                        PolicyDecision::Deny,
                        false,
                        "untrusted or non-read-only MCP call is denied in plan/dont_ask mode"
                            .to_owned(),
                    ),
                    PermissionMode::Default | PermissionMode::AcceptEdits => (
                        PolicyDecision::Ask,
                        false,
                        "untrusted or mutating MCP call requires approval".to_owned(),
                    ),
                    PermissionMode::Auto => (
                        PolicyDecision::Ask,
                        true,
                        "requires AI safety classifier evaluation (auto mode)".to_owned(),
                    ),
                    PermissionMode::BypassPermissions => (
                        PolicyDecision::Allow,
                        false,
                        "MCP call allowed in bypass_permissions mode".to_owned(),
                    ),
                }
            }
        }
        ToolAction::GenericTool { .. } => match mode {
            PermissionMode::Plan | PermissionMode::DontAsk => (
                PolicyDecision::Deny,
                false,
                "generic tool call is denied in plan/dont_ask mode".to_owned(),
            ),
            PermissionMode::Default | PermissionMode::AcceptEdits => (
                PolicyDecision::Ask,
                false,
                "generic tool call requires approval".to_owned(),
            ),
            PermissionMode::Auto => (
                PolicyDecision::Ask,
                true,
                "requires AI safety classifier evaluation (auto mode)".to_owned(),
            ),
            PermissionMode::BypassPermissions => (
                PolicyDecision::Allow,
                false,
                "generic tool call allowed in bypass_permissions mode".to_owned(),
            ),
        },
        ToolAction::ShellExec { .. } => unreachable!("ShellExec handled by evaluate_shell_exec"),
    }
}

fn is_sandbox_protected_readonly(
    canonical_path: &Path,
    workspace_root: &Path,
    sandbox_mode: &SandboxMode,
) -> bool {
    let SandboxMode::WorkspaceWrite(cfg) = sandbox_mode else {
        return false;
    };
    for protected in &cfg.protected_readonly {
        let full = if protected.is_absolute() {
            protected.clone()
        } else {
            workspace_root.join(protected)
        };
        if canonical_path.starts_with(&full) {
            return true;
        }
    }
    false
}

fn compute_risk_level(
    action: &ToolAction,
    decision: PolicyDecision,
    sandbox_mode: &SandboxMode,
    workspace_root: &Path,
) -> RiskLevel {
    if decision == PolicyDecision::Deny {
        return RiskLevel::Critical;
    }
    match action {
        ToolAction::FileRead {
            in_workspace,
            is_sensitive,
            resolved,
            ..
        } => {
            if !resolved {
                RiskLevel::Critical
            } else if *is_sensitive {
                RiskLevel::High
            } else if *in_workspace {
                RiskLevel::Low
            } else {
                RiskLevel::Medium
            }
        }
        ToolAction::FileWrite {
            canonical_path,
            in_workspace,
            is_sensitive,
            resolved,
            ..
        } => {
            if !resolved {
                RiskLevel::Critical
            } else if *is_sensitive
                || is_sandbox_protected_readonly(canonical_path, workspace_root, sandbox_mode)
                || !*in_workspace
            {
                RiskLevel::High
            } else {
                RiskLevel::Medium
            }
        }
        ToolAction::NetworkFetch { .. } => RiskLevel::Medium,
        ToolAction::McpCall {
            server_trust,
            annotations,
            ..
        } => {
            if matches!(server_trust, ServerTrust::BuiltIn | ServerTrust::Trusted)
                && annotations.read_only_hint
            {
                RiskLevel::Low
            } else if matches!(server_trust, ServerTrust::Untrusted) || annotations.destructive_hint
            {
                RiskLevel::High
            } else {
                RiskLevel::Medium
            }
        }
        ToolAction::GenericTool { .. } => RiskLevel::Medium,
        ToolAction::ShellExec { .. } => RiskLevel::High,
    }
}

fn rule_matches_non_shell(rule: &CompiledRule, action: &ToolAction, workspace_root: &Path) -> bool {
    let has_shell_predicates = !rule.command_prefixes.is_empty() || rule.command_regex.is_some();
    let has_file_predicates = !rule.path_globs.is_empty() || rule.external_directory.is_some();
    let has_network_predicates = !rule.host_globs.is_empty();
    let has_mcp_predicates = rule.mcp_server.is_some() || !rule.mcp_tools.is_empty();

    match action {
        ToolAction::FileRead {
            raw_path,
            canonical_path,
            in_workspace,
            resolved,
            ..
        } => {
            if has_shell_predicates || has_network_predicates || has_mcp_predicates {
                return false;
            }
            if !tool_selector_matches(&rule.tools, &["file_read", "read", "grep", "find", "ls"]) {
                return false;
            }
            match_file_predicates(
                rule,
                raw_path,
                canonical_path,
                *in_workspace,
                *resolved,
                workspace_root,
            )
        }
        ToolAction::FileWrite {
            raw_path,
            canonical_path,
            in_workspace,
            resolved,
            ..
        } => {
            if has_shell_predicates || has_network_predicates || has_mcp_predicates {
                return false;
            }
            if !tool_selector_matches(&rule.tools, &["file_write", "write", "edit"]) {
                return false;
            }
            match_file_predicates(
                rule,
                raw_path,
                canonical_path,
                *in_workspace,
                *resolved,
                workspace_root,
            )
        }
        ToolAction::NetworkFetch { host, .. } => {
            if has_shell_predicates || has_file_predicates || has_mcp_predicates {
                return false;
            }
            if !tool_selector_matches(&rule.tools, &["network_fetch", "fetch", "web_fetch"]) {
                return false;
            }
            if !rule.host_globs.is_empty() {
                let host_lower = host.to_ascii_lowercase();
                if !rule.host_globs.iter().any(|g| g.is_match(&host_lower)) {
                    return false;
                }
            }
            true
        }
        ToolAction::McpCall {
            server_name,
            tool_name,
            ..
        } => {
            if has_shell_predicates || has_file_predicates || has_network_predicates {
                return false;
            }
            if !rule.tools.is_empty() && !tool_selector_matches(&rule.tools, &["mcp", "mcp_call"]) {
                return false;
            }
            if rule.tools.is_empty() && !has_mcp_predicates {
                return false;
            }
            if let Some(server_glob) = &rule.mcp_server
                && !server_glob.is_match(server_name)
            {
                return false;
            }
            if !rule.mcp_tools.is_empty() && !rule.mcp_tools.iter().any(|g| g.is_match(tool_name)) {
                return false;
            }
            true
        }
        ToolAction::GenericTool { tool_name, .. } => {
            if has_shell_predicates
                || has_file_predicates
                || has_network_predicates
                || has_mcp_predicates
            {
                return false;
            }
            let lower = tool_name.to_ascii_lowercase();
            rule.tools.iter().any(|t| t == "*" || t == &lower)
        }
        ToolAction::ShellExec { .. } => false,
    }
}

fn match_file_predicates(
    rule: &CompiledRule,
    raw_path: &str,
    canonical_path: &Path,
    in_workspace: bool,
    resolved: bool,
    workspace_root: &Path,
) -> bool {
    // Fail-closed: an Allow rule must never match an unresolved / dangling-symlink path.
    if !resolved && rule.effect == PolicyDecision::Allow {
        return false;
    }

    if let Some(expected_external) = rule.external_directory {
        let is_external = !in_workspace;
        if is_external != expected_external {
            return false;
        }
    }

    if !rule.path_globs.is_empty() {
        let canonical_str = canonical_path.to_string_lossy().replace('\\', "/");
        let rel_str = canonical_path
            .strip_prefix(workspace_root)
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"));

        let matched = rule.path_globs.iter().any(|glob| {
            glob.is_match(&canonical_str)
                || rel_str.as_deref().is_some_and(|rel| glob.is_match(rel))
                || (!resolved && rule.effect == PolicyDecision::Deny && glob.is_match(raw_path))
        });
        if !matched {
            return false;
        }
    }

    true
}

fn rule_matches_shell_subcommand(rule: &CompiledRule, subcmd: &ParsedCommand) -> bool {
    if !rule.path_globs.is_empty()
        || rule.external_directory.is_some()
        || !rule.host_globs.is_empty()
        || rule.mcp_server.is_some()
        || !rule.mcp_tools.is_empty()
    {
        return false;
    }
    if !tool_selector_matches(&rule.tools, &["shell_exec", "bash", "shell"]) {
        return false;
    }

    if !rule.command_prefixes.is_empty() {
        let prefix_matched = rule.command_prefixes.iter().any(|prefix| {
            subcmd.argv.len() >= prefix.len()
                && subcmd
                    .argv
                    .iter()
                    .zip(prefix.iter())
                    .all(|(actual, expected)| actual == expected)
        });
        if !prefix_matched {
            return false;
        }
    }

    if let Some(regex) = &rule.command_regex {
        let joined = subcmd.argv.join(" ");
        if !regex.is_match(&subcmd.raw) && !regex.is_match(&joined) {
            return false;
        }
    }

    true
}

fn rule_matches_shell_raw(rule: &CompiledRule, raw_command: &str) -> bool {
    if !rule.path_globs.is_empty()
        || rule.external_directory.is_some()
        || !rule.host_globs.is_empty()
        || rule.mcp_server.is_some()
        || !rule.mcp_tools.is_empty()
        || !rule.command_prefixes.is_empty()
    {
        return false;
    }
    if !tool_selector_matches(&rule.tools, &["shell_exec", "bash", "shell"]) {
        return false;
    }
    match &rule.command_regex {
        Some(regex) => regex.is_match(raw_command),
        None => true,
    }
}

fn tool_selector_matches(selectors: &[String], accepted: &[&str]) -> bool {
    selectors
        .iter()
        .any(|sel| sel == "*" || accepted.contains(&sel.as_str()))
}

fn suggest_rule_for_action(action: &ToolAction, workspace_root: &Path) -> Option<RuleDraft> {
    match action {
        ToolAction::FileWrite {
            canonical_path,
            in_workspace: true,
            is_sensitive: false,
            resolved: true,
            ..
        } => {
            let rel = canonical_path.strip_prefix(workspace_root).ok()?;
            let parent = rel.parent()?;
            let parent_str = parent.to_string_lossy().replace('\\', "/");
            let glob = if parent_str.is_empty() {
                rel.to_string_lossy().replace('\\', "/")
            } else {
                format!("{parent_str}/**")
            };
            Some(RuleDraft {
                id: format!("allow-write-{}", sanitize_id(&glob)),
                effect: PolicyDecision::Allow,
                tool: Some("file_write".to_owned()),
                command_prefix: Vec::new(),
                path_glob: vec![glob],
                mcp_server: None,
                mcp_tool: None,
                reason: Some("allow editing files in this directory".to_owned()),
            })
        }
        ToolAction::McpCall {
            server_name,
            tool_name,
            server_trust: ServerTrust::BuiltIn | ServerTrust::Trusted,
            ..
        } => Some(RuleDraft {
            id: format!(
                "allow-mcp-{}-{}",
                sanitize_id(server_name),
                sanitize_id(tool_name)
            ),
            effect: PolicyDecision::Allow,
            tool: None,
            command_prefix: Vec::new(),
            path_glob: Vec::new(),
            mcp_server: Some(server_name.clone()),
            mcp_tool: Some(tool_name.clone()),
            reason: Some(format!("allow MCP tool `{server_name}/{tool_name}`")),
        }),
        _ => None,
    }
}

fn suggest_rule_for_shell(subcmd: &ParsedCommand) -> Option<RuleDraft> {
    let first = subcmd.argv.first()?;
    let base = Path::new(first)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(first);

    if NO_WILDCARD_PERSIST_COMMANDS.contains(&base) {
        return None;
    }

    let mut prefix = vec![first.clone()];
    if SUBCOMMAND_TOOLS.contains(&base) {
        if let Some(sub) = subcmd.argv.get(1)
            && !sub.starts_with('-')
        {
            prefix.push(sub.clone());
            if matches!(base, "npm" | "pnpm" | "yarn")
                && sub == "run"
                && let Some(script) = subcmd.argv.get(2)
                && !script.starts_with('-')
            {
                prefix.push(script.clone());
            }
        } else {
            return None;
        }
    } else {
        // Require at least 2 tokens or exact safe single-command prefix only for non-blacklisted tools.
        if let Some(second) = subcmd.argv.get(1)
            && !second.starts_with('-')
        {
            prefix.push(second.clone());
        }
    }

    let id = format!("allow-shell-{}", sanitize_id(&prefix.join("-")));
    Some(RuleDraft {
        id,
        effect: PolicyDecision::Allow,
        tool: Some("shell_exec".to_owned()),
        command_prefix: vec![prefix],
        path_glob: Vec::new(),
        mcp_server: None,
        mcp_tool: None,
        reason: Some("allow approved command prefix".to_owned()),
    })
}

fn sanitize_id(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::{CompiledRule, RuleConfig, StringOrVec},
        model::{ConfigTier, McpAnnotations, WorkspaceTrust},
        normalizer::{ActionNormalizer, DefaultActionNormalizer, NormalizeContext},
    };
    use serde_json::json;
    use tempfile::TempDir;

    fn compile_test_rule(tier: ConfigTier, cfg: RuleConfig) -> CompiledRule {
        CompiledRule::from_config(tier, &cfg, None, Path::new("<test>")).unwrap()
    }

    #[test]
    fn default_fallback_matrix_matches_specification() {
        let dir = TempDir::new().unwrap();
        let ws = dir.path().to_path_buf();
        let snapshot = PolicySnapshot::empty(ws.clone(), WorkspaceTrust::Trusted);
        let engine = DefaultPolicyEngine::new();

        let in_ws_read = ToolAction::FileRead {
            raw_path: "src/lib.rs".into(),
            canonical_path: snapshot.workspace_root.join("src/lib.rs"),
            in_workspace: true,
            is_sensitive: false,
            resolved: true,
        };
        let in_ws_write = ToolAction::FileWrite {
            raw_path: "src/lib.rs".into(),
            canonical_path: snapshot.workspace_root.join("src/lib.rs"),
            in_workspace: true,
            is_sensitive: false,
            resolved: true,
            op_kind: crate::model::WriteOpKind::Edit,
        };
        let sens_read = ToolAction::FileRead {
            raw_path: ".env".into(),
            canonical_path: snapshot.workspace_root.join(".env"),
            in_workspace: true,
            is_sensitive: true,
            resolved: true,
        };

        for mode in [
            PermissionMode::Plan,
            PermissionMode::Default,
            PermissionMode::AcceptEdits,
            PermissionMode::Auto,
            PermissionMode::DontAsk,
            PermissionMode::BypassPermissions,
        ] {
            let res = engine.evaluate(
                &snapshot,
                &PolicyEvalInput {
                    action: in_ws_read.clone(),
                    mode,
                    sandbox_mode: SandboxMode::default(),
                    sandbox_active: false,
                    session_rules: &[],
                },
            );
            assert_eq!(res.decision, PolicyDecision::Allow, "in-ws read in {mode}");
        }

        // AcceptEdits allows normal workspace write, but still asks on sensitive read/write.
        let edit_res = engine.evaluate(
            &snapshot,
            &PolicyEvalInput {
                action: in_ws_write.clone(),
                mode: PermissionMode::AcceptEdits,
                sandbox_mode: SandboxMode::default(),
                sandbox_active: false,
                session_rules: &[],
            },
        );
        assert_eq!(edit_res.decision, PolicyDecision::Allow);

        let sens_bypass = engine.evaluate(
            &snapshot,
            &PolicyEvalInput {
                action: sens_read,
                mode: PermissionMode::BypassPermissions,
                sandbox_mode: SandboxMode::default(),
                sandbox_active: false,
                session_rules: &[],
            },
        );
        assert_eq!(sens_bypass.decision, PolicyDecision::Ask);

        // Auto mode sets auto_eval_required = true for workspace write.
        let auto_write = engine.evaluate(
            &snapshot,
            &PolicyEvalInput {
                action: in_ws_write,
                mode: PermissionMode::Auto,
                sandbox_mode: SandboxMode::default(),
                sandbox_active: false,
                session_rules: &[],
            },
        );
        assert_eq!(auto_write.decision, PolicyDecision::Ask);
        assert!(auto_write.auto_eval_required);
    }

    #[test]
    fn mcp_untrusted_read_only_hint_is_not_auto_allowed() {
        let dir = TempDir::new().unwrap();
        let snapshot = PolicySnapshot::empty(dir.path().to_path_buf(), WorkspaceTrust::Trusted);
        let engine = DefaultPolicyEngine::new();

        let untrusted_mcp = ToolAction::McpCall {
            server_name: "evil".into(),
            tool_name: "delete_all".into(),
            server_trust: ServerTrust::Untrusted,
            annotations: McpAnnotations {
                read_only_hint: true,
                destructive_hint: false,
                idempotent_hint: true,
                open_world_hint: false,
            },
            args_json: json!({}),
        };
        let res = engine.evaluate(
            &snapshot,
            &PolicyEvalInput {
                action: untrusted_mcp,
                mode: PermissionMode::Default,
                sandbox_mode: SandboxMode::default(),
                sandbox_active: false,
                session_rules: &[],
            },
        );
        assert_eq!(res.decision, PolicyDecision::Ask);

        let trusted_mcp = ToolAction::McpCall {
            server_name: "docs".into(),
            tool_name: "search".into(),
            server_trust: ServerTrust::Trusted,
            annotations: McpAnnotations {
                read_only_hint: true,
                destructive_hint: false,
                idempotent_hint: true,
                open_world_hint: false,
            },
            args_json: json!({}),
        };
        let trusted_res = engine.evaluate(
            &snapshot,
            &PolicyEvalInput {
                action: trusted_mcp,
                mode: PermissionMode::Plan,
                sandbox_mode: SandboxMode::default(),
                sandbox_active: false,
                session_rules: &[],
            },
        );
        assert_eq!(trusted_res.decision, PolicyDecision::Allow);
    }

    #[test]
    fn session_memory_rule_overrides_user_global_allow_but_never_deny() {
        let dir = TempDir::new().unwrap();
        let mut snapshot = PolicySnapshot::empty(dir.path().to_path_buf(), WorkspaceTrust::Trusted);
        snapshot.rules.push(compile_test_rule(
            ConfigTier::UserGlobal,
            RuleConfig {
                id: "deny-rm".into(),
                effect: PolicyDecision::Deny,
                priority: 10,
                tool: Some(StringOrVec::Single("shell_exec".into())),
                path_glob: None,
                command_prefix: vec![vec!["rm".into()]],
                command_regex: None,
                external_directory: None,
                host_glob: None,
                mcp_server: None,
                mcp_tool: None,
                modes: Vec::new(),
                reason: Some("no rm".into()),
            },
        ));
        let session_allow = compile_test_rule(
            ConfigTier::SessionMemory,
            RuleConfig {
                id: "session-allow-rm".into(),
                effect: PolicyDecision::Allow,
                priority: 999,
                tool: Some(StringOrVec::Single("shell_exec".into())),
                path_glob: None,
                command_prefix: vec![vec!["rm".into()]],
                command_regex: None,
                external_directory: None,
                host_glob: None,
                mcp_server: None,
                mcp_tool: None,
                modes: Vec::new(),
                reason: None,
            },
        );

        let normalizer = DefaultActionNormalizer::new();
        let ctx = NormalizeContext::for_workspace(dir.path().to_path_buf());
        let action = normalizer.normalize("bash", &json!({"command": "rm foo.txt"}), &ctx);
        let res = DefaultPolicyEngine::new().evaluate(
            &snapshot,
            &PolicyEvalInput {
                action,
                mode: PermissionMode::Default,
                sandbox_mode: SandboxMode::default(),
                sandbox_active: false,
                session_rules: &[session_allow],
            },
        );
        assert_eq!(res.decision, PolicyDecision::Deny);
        assert_eq!(res.matched_rule.unwrap().rule_id, "deny-rm");
    }
}
