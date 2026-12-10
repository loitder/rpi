use super::{ApprovalMode, PermissionEffect, PermissionOptions, Resource};
use rpi_protocol::ToolOrigin;
use std::path::Path;

#[derive(Debug)]
pub(crate) struct Evaluation {
    pub effect: PermissionEffect,
    pub rule_id: Option<String>,
    pub reason: String,
    pub mandatory: bool,
}
pub(crate) async fn evaluate(
    options: &PermissionOptions,
    name: &str,
    origin: &ToolOrigin,
    resource: &Resource,
    cwd: &Path,
) -> Evaluation {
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
        };
    }
    let effect = if resource.resolved
        && ((resource.readable && resource.inside) || options.mode == ApprovalMode::AutoApprove)
    {
        PermissionEffect::Allow
    } else {
        PermissionEffect::Ask
    };
    Evaluation {
        effect,
        rule_id: None,
        reason: if effect == PermissionEffect::Allow && !(resource.readable && resource.inside) {
            "explicit auto-approve mode allows this call"
        } else if effect == PermissionEffect::Allow {
            "default workspace-read policy allows this call"
        } else {
            "this action requires approval"
        }
        .into(),
        mandatory: false,
    }
}
