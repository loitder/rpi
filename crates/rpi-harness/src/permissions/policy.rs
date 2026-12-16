use super::{PermissionEffect, PermissionOptions, Resource};
use rpi_policy::{
    ActionNormalizer, CompiledRule, DefaultActionNormalizer, DefaultPolicyEngine, EvaluationResult,
    McpAnnotations, NormalizeContext, PolicyDecision, PolicyEngine, PolicyEvalInput,
    PolicySnapshot, RiskLevel, RuleSuggester, SandboxMode, SuggestedApproval, ToolAction,
    compute_risk_badges,
};
use rpi_protocol::ToolOrigin;
use serde_json::{Map, Value};
use std::path::Path;

#[derive(Debug)]
pub(crate) struct Evaluation {
    pub effect: PermissionEffect,
    pub rule_id: Option<String>,
    pub reason: String,
    pub mandatory: bool,
    pub risk_level: RiskLevel,
    pub risk_badges: Vec<String>,
    pub suggested: SuggestedApproval,
    pub action: ToolAction,
    pub policy_eval: EvaluationResult,
}

fn to_permission_effect(decision: PolicyDecision) -> PermissionEffect {
    match decision {
        PolicyDecision::Allow => PermissionEffect::Allow,
        PolicyDecision::Ask => PermissionEffect::Ask,
        PolicyDecision::Deny => PermissionEffect::Deny,
    }
}

fn normalize_for_origin(
    name: &str,
    origin: &ToolOrigin,
    mcp_annotations: Option<McpAnnotations>,
    arguments: &Map<String, Value>,
    cwd: &Path,
    snapshot: &PolicySnapshot,
) -> ToolAction {
    let normalizer = DefaultActionNormalizer::new();
    let mut ctx = NormalizeContext::for_workspace(snapshot.workspace_root.clone());
    ctx.cwd = cwd.to_path_buf();
    ctx.mcp_trust = snapshot.mcp_trust_map();
    let args_value = Value::Object(arguments.clone());

    match origin {
        ToolOrigin::Builtin => normalizer.normalize(name, &args_value, &ctx),
        ToolOrigin::Mcp { server, tool, .. } => normalizer.normalize_mcp(
            server,
            tool,
            mcp_annotations.unwrap_or_default(),
            args_value,
            &ctx,
        ),
        ToolOrigin::Extension { .. } | ToolOrigin::Dynamic => ToolAction::GenericTool {
            tool_name: name.to_owned(),
            args_json: args_value,
        },
        _ => ToolAction::GenericTool {
            tool_name: name.to_owned(),
            args_json: args_value,
        },
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn evaluate(
    options: &PermissionOptions,
    snapshot: &PolicySnapshot,
    session_rules: &[CompiledRule],
    sandbox_mode: &SandboxMode,
    sandbox_active: bool,
    name: &str,
    origin: &ToolOrigin,
    mcp_annotations: Option<McpAnnotations>,
    arguments: &Map<String, Value>,
    resource: &Resource,
    cwd: &Path,
) -> Evaluation {
    let action = normalize_for_origin(name, origin, mcp_annotations, arguments, cwd, snapshot);
    let policy_mode = options.mode.to_policy_mode();
    let engine = DefaultPolicyEngine::new();
    let policy_eval = engine.evaluate(
        snapshot,
        &PolicyEvalInput {
            action: action.clone(),
            mode: policy_mode,
            sandbox_mode: sandbox_mode.clone(),
            sandbox_active,
            session_rules,
        },
    );

    let risk_badges = compute_risk_badges(&action, &policy_eval);
    let suggested = RuleSuggester::suggest_in_workspace(&action, &policy_eval, Some(cwd));

    // Step 1: Hard red-line explicit Deny from PolicySnapshot (including Managed/ProjectLocal/Subagent)
    // always outranks everything (Invariant 2 & 3).
    if policy_eval.decision == PolicyDecision::Deny && policy_eval.matched_rule.is_some() {
        return Evaluation {
            effect: PermissionEffect::Deny,
            rule_id: policy_eval.matched_rule.as_ref().map(|r| r.rule_id.clone()),
            reason: policy_eval.reason.clone(),
            mandatory: false,
            risk_level: policy_eval.risk_level,
            risk_badges,
            suggested,
            action,
            policy_eval,
        };
    }

    // Step 2: Explicit session PermissionRule evaluation (`Deny > Ask > Allow`).
    let mut matched = None;
    for rule in &options.rules {
        if !rule.tool.matches(name, origin) {
            continue;
        }
        if let Some(matcher) = &rule.resource
            && !resource.matches(matcher, cwd).await
        {
            continue;
        }
        let rank = |effect| match effect {
            PermissionEffect::Deny => 3,
            PermissionEffect::Ask => 2,
            PermissionEffect::Allow => 1,
        };
        if matched.is_none_or(|existing: &super::PermissionRule| {
            rank(rule.effect) > rank(existing.effect)
        }) {
            matched = Some(rule);
        }
    }
    if let Some(rule) = matched {
        return Evaluation {
            effect: rule.effect,
            rule_id: Some(rule.id.clone()),
            reason: format!("permission rule {}: {:?}", rule.id, rule.effect),
            mandatory: rule.effect == PermissionEffect::Ask,
            risk_level: if rule.effect == PermissionEffect::Deny {
                RiskLevel::Critical
            } else {
                policy_eval.risk_level
            },
            risk_badges,
            suggested,
            action,
            policy_eval,
        };
    }

    // Step 3: Explicit PolicySnapshot / SessionMemory rule (Allow or mandatory Ask).
    if let Some(rule_ref) = &policy_eval.matched_rule {
        let effect = to_permission_effect(policy_eval.decision);
        return Evaluation {
            effect,
            rule_id: Some(rule_ref.rule_id.clone()),
            reason: policy_eval.reason.clone(),
            mandatory: effect == PermissionEffect::Ask,
            risk_level: policy_eval.risk_level,
            risk_badges,
            suggested,
            action,
            policy_eval,
        };
    }

    // Step 4: Deterministic mode × action fallback from `rpi-policy`.
    // Preserve unresolved-resource fail-closed invariant.
    let mut effect = to_permission_effect(policy_eval.decision);
    let mut reason = policy_eval.reason.clone();
    if effect == PermissionEffect::Allow && !resource.resolved {
        effect = PermissionEffect::Ask;
        reason = "target cannot be resolved reliably; explicit approval required".to_owned();
    }

    Evaluation {
        effect,
        rule_id: None,
        reason,
        mandatory: false,
        risk_level: policy_eval.risk_level,
        risk_badges,
        suggested,
        action,
        policy_eval,
    }
}
