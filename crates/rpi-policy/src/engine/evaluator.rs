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
        let notes = Vec::new();
        match &req.action {
            ToolAction::ShellExec {
                raw_command,
                subcommands,
                synthetic_writes,
                parse_status,
                ..
            } => evaluate_shell_exec(
                snapshot,
                req.mode,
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
                req.mode,
                &req.sandbox_mode,
                req.session_rules,
                action,
                notes,
            ),
        }
    }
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
        let decision = winner.effect;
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
    let (decision, reason) =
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
        let (decision, risk_level, reason) = match parse_status {
            ParseStatus::Ambiguous { reason } => {
                let decision = fail_closed_for_mode(mode);
                notes.push(format!("ambiguous shell command: {reason}"));
                (
                    decision,
                    if decision == PolicyDecision::Allow {
                        RiskLevel::Medium
                    } else {
                        RiskLevel::High
                    },
                    if decision == PolicyDecision::Allow {
                        "shell command allowed in full_access mode".to_owned()
                    } else {
                        format!("ambiguous shell command cannot be auto-allowed: {reason}")
                    },
                )
            }
            ParseStatus::Exact => {
                let (decision, reason) = fallback_shell(mode, sandbox_mode, sandbox_active);
                notes.push(format!("empty shell command fallback: {decision}"));
                (decision, RiskLevel::Medium, reason)
            }
        };
        return EvaluationResult {
            decision,
            reason,
            risk_level,
            matched_rule: None,
            suggested_rule: None,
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

    // Fail-Closed ambiguity downgrade (except in FullAccess where only explicit Deny blocks).
    if let ParseStatus::Ambiguous { reason: amb_reason } = parse_status {
        notes.push(format!("shell parse status is Ambiguous: {amb_reason}"));
        if mode != PermissionMode::FullAccess {
            max_risk = max_risk.max(RiskLevel::High);
            if final_decision == PolicyDecision::Allow {
                final_decision = fail_closed_for_mode(mode);
                matched_rule = None;
                reason =
                    format!("ambiguous shell command downgraded to {final_decision}: {amb_reason}");
            }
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

    let mut is_readonly_safe = false;
    let (mut decision, mut matched_rule, mut reason) =
        if let Some(winner) = select_winning_rule(&matched) {
            let r = winner.reason.clone().unwrap_or_else(|| {
                format!(
                    "subcommand `{}` matched rule `{}` in tier `{}` ({})",
                    subcmd.raw, winner.id, winner.tier, winner.effect
                )
            });
            (
                winner.effect,
                Some(RuleRef {
                    tier: winner.tier,
                    rule_id: winner.id.clone(),
                }),
                r,
            )
        } else if is_safe_readonly_subcommand(subcmd) {
            is_readonly_safe = true;
            notes.push(format!(
                "shell subcommand `{}` matched built-in safe read-only allowlist",
                subcmd.raw
            ));
            (
                PolicyDecision::Allow,
                None,
                "safe read-only shell command allowed by default".to_owned(),
            )
        } else {
            let (d, r) = fallback_shell(mode, sandbox_mode, sandbox_active);
            notes.push(format!(
                "shell subcommand `{}` fallback: {d} ({r})",
                subcmd.raw
            ));
            (d, None, r)
        };

    // Dangerous flag cap (except in FullAccess where only explicit Deny rules block).
    if !subcmd.dangerous_flags.is_empty() && mode != PermissionMode::FullAccess {
        let joined = subcmd.dangerous_flags.join(", ");
        notes.push(format!("detected dangerous flags: {joined}"));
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
    } else if is_readonly_safe {
        RiskLevel::Low
    } else {
        RiskLevel::Medium
    };

    EvaluationResult {
        decision,
        reason,
        risk_level,
        matched_rule: matched_rule.clone(),
        suggested_rule: None,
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
    // 1. Higher tier rank wins (RuntimeCli 60 > SessionMemory 50 > WorkspaceLocal 40 > ProjectShared 30 > UserGlobal 20).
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

/// Returns `true` when `subcmd` is a strictly read-only, non-sensitive built-in shell command
/// safe to auto-allow across all permission modes (aligned with Claude Code / Codex CLI).
#[must_use]
pub fn is_safe_readonly_subcommand(subcmd: &ParsedCommand) -> bool {
    if !subcmd.dangerous_flags.is_empty() || subcmd.argv.is_empty() {
        return false;
    }
    let Some(first) = subcmd.argv.first() else {
        return false;
    };
    let base = Path::new(first)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(first.as_str());

    let args = &subcmd.argv[1..];
    if args.iter().any(|arg| arg_targets_sensitive_path(arg)) {
        return false;
    }

    match base {
        "ls" | "cat" | "head" | "tail" | "wc" | "echo" | "printf" | "pwd" | "which" | "type"
        | "stat" | "file" | "basename" | "dirname" | "realpath" | "rg" | "grep" | "egrep"
        | "fgrep" | "cut" | "sort" | "uniq" | "tr" | "diff" | "tree" | "uname" | "whoami"
        | "id" | "date" | "true" | "false" | "test" | "[" => true,
        "find" => !args.iter().any(|arg| {
            matches!(
                arg.as_str(),
                "-exec"
                    | "-execdir"
                    | "-ok"
                    | "-okdir"
                    | "-delete"
                    | "-fls"
                    | "-fprint"
                    | "-fprint0"
                    | "-fprintf"
            )
        }),
        "git" => is_safe_readonly_git(args),
        _ => false,
    }
}

fn arg_targets_sensitive_path(arg: &str) -> bool {
    if arg.starts_with('-') || arg == "/dev/null" {
        return false;
    }
    let lower = arg.to_ascii_lowercase();
    let sensitive_markers = [
        "/.ssh",
        ".ssh/",
        "/.aws",
        ".aws/",
        "/.gnupg",
        ".gnupg/",
        "id_rsa",
        "id_ed25519",
        ".netrc",
        ".npmrc",
        ".pypirc",
        "/etc/shadow",
        "/etc/passwd",
        ".kube/config",
        "credentials.json",
    ];
    if sensitive_markers.iter().any(|m| lower.contains(m)) {
        return true;
    }
    Path::new(arg)
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| {
            let name_lower = name.to_ascii_lowercase();
            name_lower == ".env" || name_lower.starts_with(".env.")
        })
}

fn is_safe_readonly_git(args: &[String]) -> bool {
    let mut idx = 0;
    while idx < args.len() {
        let arg = args[idx].as_str();
        if matches!(arg, "-C" | "--git-dir" | "--work-tree") {
            idx += 2;
            continue;
        }
        if arg.starts_with("--git-dir=")
            || arg.starts_with("--work-tree=")
            || matches!(arg, "--no-pager" | "-P" | "--bare" | "--no-optional-locks")
        {
            idx += 1;
            continue;
        }
        if arg.starts_with('-') {
            return false;
        }
        let rest = &args[idx + 1..];
        return match arg {
            "status" | "diff" | "log" | "show" | "rev-parse" | "ls-files" | "ls-tree"
            | "describe" | "blame" | "shortlog" | "grep" | "reflog" => true,
            "branch" => !rest.iter().any(|r| {
                matches!(
                    r.as_str(),
                    "-d" | "-D" | "-m" | "-M" | "-c" | "-C" | "--delete" | "--move" | "--copy"
                )
            }),
            "tag" => {
                rest.is_empty()
                    || rest
                        .iter()
                        .all(|r| r.starts_with('-') && matches!(r.as_str(), "-l" | "--list" | "-n"))
            }
            _ => false,
        };
    }
    false
}

fn fail_closed_for_mode(mode: PermissionMode) -> PolicyDecision {
    match mode {
        PermissionMode::ReadOnly => PolicyDecision::Deny,
        PermissionMode::Auto => PolicyDecision::Ask,
        PermissionMode::FullAccess => PolicyDecision::Allow,
    }
}

fn fallback_shell(
    mode: PermissionMode,
    sandbox_mode: &SandboxMode,
    sandbox_active: bool,
) -> (PolicyDecision, String) {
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
        PermissionMode::ReadOnly => (
            PolicyDecision::Deny,
            "mutating shell execution is denied in read_only mode".to_owned(),
        ),
        PermissionMode::Auto => {
            if is_network_isolated_sandbox {
                (
                    PolicyDecision::Allow,
                    "auto-allowed inside active network-isolated OS sandbox".to_owned(),
                )
            } else {
                (
                    PolicyDecision::Ask,
                    "shell execution requires approval without an active OS sandbox".to_owned(),
                )
            }
        }
        PermissionMode::FullAccess => (
            PolicyDecision::Allow,
            "shell execution allowed in full_access mode".to_owned(),
        ),
    }
}

fn fallback_non_shell(
    action: &ToolAction,
    mode: PermissionMode,
    sandbox_mode: &SandboxMode,
    workspace_root: &Path,
) -> (PolicyDecision, String) {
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
                    if d == PolicyDecision::Allow {
                        "file read allowed in full_access mode".to_owned()
                    } else {
                        "unresolved or dangling symlink path cannot be auto-allowed".to_owned()
                    },
                );
            }
            if *is_sensitive {
                return match mode {
                    PermissionMode::ReadOnly => (
                        PolicyDecision::Deny,
                        "sensitive file read is denied in read_only mode".to_owned(),
                    ),
                    PermissionMode::Auto => (
                        PolicyDecision::Ask,
                        "sensitive file read requires explicit approval".to_owned(),
                    ),
                    PermissionMode::FullAccess => (
                        PolicyDecision::Allow,
                        "sensitive file read allowed in full_access mode".to_owned(),
                    ),
                };
            }
            if *in_workspace {
                (
                    PolicyDecision::Allow,
                    "in-workspace non-sensitive file read is allowed by default".to_owned(),
                )
            } else {
                match mode {
                    PermissionMode::ReadOnly | PermissionMode::Auto => (
                        PolicyDecision::Ask,
                        "external directory file read requires approval".to_owned(),
                    ),
                    PermissionMode::FullAccess => (
                        PolicyDecision::Allow,
                        "external directory file read allowed in full_access mode".to_owned(),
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
                    if d == PolicyDecision::Allow {
                        "file write allowed in full_access mode".to_owned()
                    } else {
                        "unresolved or dangling symlink path cannot be written".to_owned()
                    },
                );
            }
            let effective_sensitive = *is_sensitive
                || is_sandbox_protected_readonly(canonical_path, workspace_root, sandbox_mode);

            if effective_sensitive {
                return match mode {
                    PermissionMode::ReadOnly => (
                        PolicyDecision::Deny,
                        "sensitive file write is denied in read_only mode".to_owned(),
                    ),
                    PermissionMode::Auto => (
                        PolicyDecision::Ask,
                        "sensitive file write requires explicit approval".to_owned(),
                    ),
                    PermissionMode::FullAccess => (
                        PolicyDecision::Allow,
                        "sensitive file write allowed in full_access mode".to_owned(),
                    ),
                };
            }

            if *in_workspace {
                match mode {
                    PermissionMode::ReadOnly => (
                        PolicyDecision::Deny,
                        "file write is denied in read_only mode".to_owned(),
                    ),
                    PermissionMode::Auto => (
                        PolicyDecision::Allow,
                        "workspace non-sensitive file write allowed in auto mode".to_owned(),
                    ),
                    PermissionMode::FullAccess => (
                        PolicyDecision::Allow,
                        "workspace file write allowed in full_access mode".to_owned(),
                    ),
                }
            } else {
                match mode {
                    PermissionMode::ReadOnly => (
                        PolicyDecision::Deny,
                        "external directory file write is denied in read_only mode".to_owned(),
                    ),
                    PermissionMode::Auto => (
                        PolicyDecision::Ask,
                        "external directory file write requires explicit approval".to_owned(),
                    ),
                    PermissionMode::FullAccess => (
                        PolicyDecision::Allow,
                        "external directory file write allowed in full_access mode".to_owned(),
                    ),
                }
            }
        }
        ToolAction::NetworkFetch { .. } => match mode {
            PermissionMode::ReadOnly => (
                PolicyDecision::Deny,
                "network fetch is denied in read_only mode".to_owned(),
            ),
            PermissionMode::Auto => (
                PolicyDecision::Ask,
                "network fetch requires approval".to_owned(),
            ),
            PermissionMode::FullAccess => (
                PolicyDecision::Allow,
                "network fetch allowed in full_access mode".to_owned(),
            ),
        },
        ToolAction::McpCall {
            server_trust,
            annotations,
            ..
        } => {
            // Hints != Permissions: `read_only_hint` only auto-allows when server is BuiltIn or Trusted.
            if matches!(server_trust, ServerTrust::BuiltIn | ServerTrust::Trusted)
                && annotations.read_only_hint
            {
                (
                    PolicyDecision::Allow,
                    "read-only call to trusted MCP server allowed by default".to_owned(),
                )
            } else {
                match mode {
                    PermissionMode::ReadOnly => (
                        PolicyDecision::Deny,
                        "untrusted or non-read-only MCP call is denied in read_only mode"
                            .to_owned(),
                    ),
                    PermissionMode::Auto => (
                        PolicyDecision::Ask,
                        "untrusted or mutating MCP call requires approval".to_owned(),
                    ),
                    PermissionMode::FullAccess => (
                        PolicyDecision::Allow,
                        "MCP call allowed in full_access mode".to_owned(),
                    ),
                }
            }
        }
        ToolAction::GenericTool { .. } => match mode {
            PermissionMode::ReadOnly => (
                PolicyDecision::Deny,
                "generic tool call is denied in read_only mode".to_owned(),
            ),
            PermissionMode::Auto => (
                PolicyDecision::Ask,
                "generic tool call requires approval".to_owned(),
            ),
            PermissionMode::FullAccess => (
                PolicyDecision::Allow,
                "generic tool call allowed in full_access mode".to_owned(),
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
            PermissionMode::ReadOnly,
            PermissionMode::Auto,
            PermissionMode::FullAccess,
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

        // Auto allows normal workspace write, denies in ReadOnly, asks on sensitive read.
        let edit_res = engine.evaluate(
            &snapshot,
            &PolicyEvalInput {
                action: in_ws_write.clone(),
                mode: PermissionMode::Auto,
                sandbox_mode: SandboxMode::default(),
                sandbox_active: true,
                session_rules: &[],
            },
        );
        assert_eq!(edit_res.decision, PolicyDecision::Allow);

        let ro_write = engine.evaluate(
            &snapshot,
            &PolicyEvalInput {
                action: in_ws_write,
                mode: PermissionMode::ReadOnly,
                sandbox_mode: SandboxMode::ReadOnly,
                sandbox_active: true,
                session_rules: &[],
            },
        );
        assert_eq!(ro_write.decision, PolicyDecision::Deny);

        let sens_auto = engine.evaluate(
            &snapshot,
            &PolicyEvalInput {
                action: sens_read.clone(),
                mode: PermissionMode::Auto,
                sandbox_mode: SandboxMode::default(),
                sandbox_active: true,
                session_rules: &[],
            },
        );
        assert_eq!(sens_auto.decision, PolicyDecision::Ask);

        // FullAccess allows everything not blocked by an explicit Deny rule.
        let sens_full = engine.evaluate(
            &snapshot,
            &PolicyEvalInput {
                action: sens_read,
                mode: PermissionMode::FullAccess,
                sandbox_mode: SandboxMode::Unrestricted,
                sandbox_active: false,
                session_rules: &[],
            },
        );
        assert_eq!(sens_full.decision, PolicyDecision::Allow);
    }

    #[test]
    fn safe_readonly_compound_shell_is_auto_allowed_across_all_modes() {
        let dir = TempDir::new().unwrap();
        let snapshot = PolicySnapshot::empty(dir.path().to_path_buf(), WorkspaceTrust::Untrusted);
        let normalizer = DefaultActionNormalizer::new();
        let ctx = NormalizeContext::for_workspace(dir.path().to_path_buf());
        let engine = DefaultPolicyEngine::new();

        let action = normalizer.normalize(
            "bash",
            &json!({"command": "ls -la && echo \"-----\" && cat AGENTS.md 2>/dev/null | head -100"}),
            &ctx,
        );
        for mode in [
            PermissionMode::ReadOnly,
            PermissionMode::Auto,
            PermissionMode::FullAccess,
        ] {
            let res = engine.evaluate(
                &snapshot,
                &PolicyEvalInput {
                    action: action.clone(),
                    mode,
                    sandbox_mode: mode.sandbox_mode(),
                    sandbox_active: false,
                    session_rules: &[],
                },
            );
            assert_eq!(
                res.decision,
                PolicyDecision::Allow,
                "readonly compound in {mode}"
            );
            assert_eq!(res.risk_level, RiskLevel::Low);
        }

        // Reading `.env` via cat is NOT treated as safe read-only!
        let env_cat = normalizer.normalize("bash", &json!({"command": "cat .env"}), &ctx);
        let env_res = engine.evaluate(
            &snapshot,
            &PolicyEvalInput {
                action: env_cat,
                mode: PermissionMode::Auto,
                sandbox_mode: SandboxMode::default(),
                sandbox_active: false,
                session_rules: &[],
            },
        );
        assert_eq!(env_res.decision, PolicyDecision::Ask);
    }

    #[test]
    fn auto_mode_allows_normal_shell_inside_active_sandbox_and_asks_without_sandbox() {
        let dir = TempDir::new().unwrap();
        let snapshot = PolicySnapshot::empty(dir.path().to_path_buf(), WorkspaceTrust::Untrusted);
        let normalizer = DefaultActionNormalizer::new();
        let ctx = NormalizeContext::for_workspace(dir.path().to_path_buf());
        let engine = DefaultPolicyEngine::new();

        let action = normalizer.normalize("bash", &json!({"command": "cargo test"}), &ctx);
        let sandboxed = engine.evaluate(
            &snapshot,
            &PolicyEvalInput {
                action: action.clone(),
                mode: PermissionMode::Auto,
                sandbox_mode: SandboxMode::default(),
                sandbox_active: true,
                session_rules: &[],
            },
        );
        assert_eq!(sandboxed.decision, PolicyDecision::Allow);

        let unsandboxed = engine.evaluate(
            &snapshot,
            &PolicyEvalInput {
                action,
                mode: PermissionMode::Auto,
                sandbox_mode: SandboxMode::default(),
                sandbox_active: false,
                session_rules: &[],
            },
        );
        assert_eq!(unsandboxed.decision, PolicyDecision::Ask);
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
                mode: PermissionMode::Auto,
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
                mode: PermissionMode::ReadOnly,
                sandbox_mode: SandboxMode::ReadOnly,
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
                mode: PermissionMode::FullAccess,
                sandbox_mode: SandboxMode::Unrestricted,
                sandbox_active: false,
                session_rules: &[session_allow],
            },
        );
        assert_eq!(res.decision, PolicyDecision::Deny);
        assert_eq!(res.matched_rule.unwrap().rule_id, "deny-rm");
    }
}
