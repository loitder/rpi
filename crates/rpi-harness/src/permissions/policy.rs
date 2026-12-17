use super::{PermissionOptions, Resource};
use rpi_policy::{
    ActionNormalizer, CompiledRule, DefaultActionNormalizer, DefaultPolicyEngine, McpAnnotations,
    NormalizeContext, PolicyDecision, PolicyEngine, PolicyEvalInput, PolicySnapshot, RiskLevel,
    RuleSuggester, SandboxMode, SuggestedApproval, ToolAction, compute_risk_badges,
};
use rpi_protocol::ToolOrigin;
use serde_json::{Map, Value};
use std::path::Path;

#[derive(Debug)]
pub(crate) struct Evaluation {
    pub effect: PolicyDecision,
    pub rule_id: Option<String>,
    pub reason: String,
    pub mandatory: bool,
    pub risk_level: RiskLevel,
    pub risk_badges: Vec<String>,
    pub suggested: SuggestedApproval,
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

    // All rules (config tiers, server ceiling, session request, and session memory) are evaluated
    // by the single unified `DefaultPolicyEngine` with strict `Deny > (tier, priority, Ask > Allow)`.
    if let Some(rule_ref) = &policy_eval.matched_rule {
        let effect = policy_eval.decision;
        return Evaluation {
            effect,
            rule_id: Some(rule_ref.rule_id.clone()),
            reason: policy_eval.reason.clone(),
            mandatory: effect == PolicyDecision::Ask,
            risk_level: policy_eval.risk_level,
            risk_badges,
            suggested,
        };
    }

    // Deterministic mode × action fallback from `rpi-policy`.
    // Preserve unresolved-resource fail-closed invariant.
    let mut effect = policy_eval.decision;
    let mut reason = policy_eval.reason.clone();
    if effect == PolicyDecision::Allow && !resource.resolved {
        effect = PolicyDecision::Ask;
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
    }
}
