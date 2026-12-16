//! Policy introspection diagnostics: merged rule precedence sorting and shadowed-rule detection.

use crate::{
    audit::logger::PermissionAuditEvent,
    broker::SessionRuleEntry,
    config::{CompiledRule, GovernancePolicy, PolicySnapshot},
    model::{
        ConfigTier, IgnoredRuleEntry, PermissionMode, PolicyDecision, RuleRef, SandboxMode,
        WorkspaceTrust,
    },
    sandbox::{SandboxAvailability, default_sandbox_runtime},
};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use time::format_description::well_known::Rfc3339;

/// Warning reporting that a lower-precedence rule is completely shadowed by a higher-precedence rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShadowedRuleWarning {
    /// Rule that cannot take effect because a higher-precedence rule covers its match surface.
    pub shadowed: RuleRef,
    /// Higher-precedence rule that shadows `shadowed`.
    pub shadowed_by: RuleRef,
    /// Human-readable explanation of why the conflict occurs.
    pub reason: String,
}

/// One merged effective rule presented in exact evaluation precedence order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveRuleSummary {
    /// Owning configuration tier.
    pub tier: ConfigTier,
    /// Rule identifier within its tier.
    pub rule_id: String,
    /// Rule verdict effect (`allow`, `ask`, or `deny`).
    pub effect: PolicyDecision,
    /// Numeric priority within its tier.
    pub priority: i32,
    /// Concise human-readable match selector summary.
    pub summary: String,
    /// Higher-precedence rule shadowing this rule, if detected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadowed_by: Option<RuleRef>,
}

/// Concise summary of a live session grant stored in [`crate::SessionRuleStore`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionGrantSummary {
    /// Session rule identifier.
    pub id: String,
    /// Human-readable selector summary.
    pub summary: String,
    /// RFC3339 UTC creation timestamp.
    pub created_at: String,
}

/// Complete offline or runtime policy introspection report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PermissionsDiagnosticView {
    /// Active effective [`PermissionMode`].
    pub permission_mode: PermissionMode,
    /// Active [`SandboxMode`].
    pub sandbox_mode: SandboxMode,
    /// Host OS sandbox runtime capability probe result.
    pub sandbox_availability: SandboxAvailability,
    /// Active [`WorkspaceTrust`] state.
    pub workspace_trust: WorkspaceTrust,
    /// Active enterprise Managed governance locks.
    pub governance: GovernancePolicy,
    /// All merged effective rules sorted in exact evaluation precedence order.
    pub effective_rules: Vec<EffectiveRuleSummary>,
    /// Detected shadowed-rule conflicts (for example an `allow` rule covered by a `deny` rule).
    pub shadowed_warnings: Vec<ShadowedRuleWarning>,
    /// Rules or settings stripped due to `WorkspaceTrust::Untrusted` or governance locks.
    pub ignored_untrusted: Vec<IgnoredRuleEntry>,
    /// Live in-memory session grants.
    pub session_grants: Vec<SessionGrantSummary>,
    /// Recent authorization audit decisions.
    pub recent_decisions: Vec<PermissionAuditEvent>,
}

/// Formats a concise human-readable selector summary for a [`CompiledRule`].
#[must_use]
pub fn summarize_compiled_rule(rule: &CompiledRule) -> String {
    let mut parts = Vec::new();
    if !rule.tools.is_empty() {
        parts.push(format!("tool=[{}]", rule.tools.join(", ")));
    }
    if !rule.command_prefixes.is_empty() {
        let prefixes: Vec<String> = rule
            .command_prefixes
            .iter()
            .map(|p| format!("\"{}\"", p.join(" ")))
            .collect();
        parts.push(format!("cmd_prefix=[{}]", prefixes.join(", ")));
    }
    if let Some(regex) = &rule.command_regex_raw {
        parts.push(format!("cmd_regex=/{regex}/"));
    }
    if !rule.path_globs.is_empty() {
        let globs: Vec<&str> = rule.path_globs.iter().map(|g| g.raw.as_str()).collect();
        parts.push(format!("path=[{}]", globs.join(", ")));
    }
    if let Some(ext) = rule.external_directory {
        parts.push(format!("external_dir={ext}"));
    }
    if !rule.host_globs.is_empty() {
        let hosts: Vec<&str> = rule.host_globs.iter().map(|g| g.raw.as_str()).collect();
        parts.push(format!("host=[{}]", hosts.join(", ")));
    }
    if let Some(server) = &rule.mcp_server {
        parts.push(format!("mcp_server={}", server.raw));
    }
    if !rule.mcp_tools.is_empty() {
        let tools: Vec<&str> = rule.mcp_tools.iter().map(|g| g.raw.as_str()).collect();
        parts.push(format!("mcp_tool=[{}]", tools.join(", ")));
    }
    if !rule.modes.is_empty() {
        let modes: Vec<&str> = rule.modes.iter().map(|m| m.as_str()).collect();
        parts.push(format!("modes=[{}]", modes.join(", ")));
    }
    if parts.is_empty() {
        "any".to_owned()
    } else {
        parts.join(" ")
    }
}

/// Inspects a [`PolicySnapshot`] together with runtime mode, sandbox mode, live session rules,
/// and recent audit decisions, returning a sorted [`PermissionsDiagnosticView`] with shadowed-rule
/// conflict warnings.
#[must_use]
pub fn inspect_policy_snapshot(
    snapshot: &PolicySnapshot,
    mode: PermissionMode,
    sandbox_mode: SandboxMode,
    session_rules: &[SessionRuleEntry],
    recent_decisions: &[PermissionAuditEvent],
) -> PermissionsDiagnosticView {
    let mut combined: Vec<&CompiledRule> = snapshot.rules.iter().collect();
    for entry in session_rules {
        combined.push(&entry.compiled);
    }

    // Exact evaluation precedence order:
    // 1. Explicit `Deny` rules first (sorted by tier.rank() DESC, priority DESC, id ASC).
    // 2. Explicit `Ask` / `Allow` rules next (sorted by tier.rank() DESC, priority DESC, Ask > Allow, id ASC).
    combined.sort_by(|a, b| compare_rule_precedence(a, b));

    let mut shadowed_warnings = Vec::new();
    let mut effective_rules = Vec::with_capacity(combined.len());

    for (idx, rule) in combined.iter().enumerate() {
        let mut shadowed_by: Option<RuleRef> = None;
        for higher in &combined[..idx] {
            if rule_shadows(higher, rule) {
                let higher_ref = RuleRef {
                    tier: higher.tier,
                    rule_id: higher.id.clone(),
                };
                let shadowed_ref = RuleRef {
                    tier: rule.tier,
                    rule_id: rule.id.clone(),
                };
                let reason = format!(
                    "`{}` ({}, {}) is shadowed by higher-precedence `{}` ({}, {})",
                    rule.id, rule.tier, rule.effect, higher.id, higher.tier, higher.effect
                );
                shadowed_warnings.push(ShadowedRuleWarning {
                    shadowed: shadowed_ref,
                    shadowed_by: higher_ref.clone(),
                    reason,
                });
                shadowed_by = Some(higher_ref);
                break;
            }
        }

        effective_rules.push(EffectiveRuleSummary {
            tier: rule.tier,
            rule_id: rule.id.clone(),
            effect: rule.effect,
            priority: rule.priority,
            summary: summarize_compiled_rule(rule),
            shadowed_by,
        });
    }

    let session_grants = session_rules
        .iter()
        .map(|entry| SessionGrantSummary {
            id: entry.id.clone(),
            summary: summarize_compiled_rule(&entry.compiled),
            created_at: entry
                .created_at
                .format(&Rfc3339)
                .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_owned()),
        })
        .collect();

    let sandbox_availability = default_sandbox_runtime().probe_capabilities();

    let mut ignored_untrusted = snapshot.ignored_untrusted.clone();
    ignored_untrusted.extend(snapshot.ignored_hooks.iter().cloned());

    PermissionsDiagnosticView {
        permission_mode: mode,
        sandbox_mode,
        sandbox_availability,
        workspace_trust: snapshot.workspace_trust,
        governance: snapshot.governance,
        effective_rules,
        shadowed_warnings,
        ignored_untrusted,
        session_grants,
        recent_decisions: recent_decisions.to_vec(),
    }
}

fn compare_rule_precedence(a: &CompiledRule, b: &CompiledRule) -> Ordering {
    let a_is_deny = a.effect == PolicyDecision::Deny;
    let b_is_deny = b.effect == PolicyDecision::Deny;
    b_is_deny
        .cmp(&a_is_deny)
        .then_with(|| b.tier.rank().cmp(&a.tier.rank()))
        .then_with(|| b.priority.cmp(&a.priority))
        .then_with(|| b.effect.severity_rank().cmp(&a.effect.severity_rank()))
        .then_with(|| a.id.cmp(&b.id))
}

/// Returns `true` when `higher` strictly covers `lower`'s match domain and changes its effect
/// (for example a higher-precedence `deny` covering an `allow`/`ask`, or a higher-precedence
/// `ask` covering an `allow`).
fn rule_shadows(higher: &CompiledRule, lower: &CompiledRule) -> bool {
    // Only flag shadowing when the higher rule actually overrides/blocks a more permissive effect
    // (or exact duplicate-domain conflict with different effect).
    if higher.effect == lower.effect {
        return false;
    }
    if higher.effect.severity_rank() < lower.effect.severity_rank()
        && higher.tier.rank() == lower.tier.rank()
        && higher.priority == lower.priority
    {
        return false;
    }

    modes_cover(&higher.modes, &lower.modes)
        && tools_cover(higher, lower)
        && external_dir_covers(higher.external_directory, lower.external_directory)
        && path_globs_cover(&higher.path_globs, &lower.path_globs)
        && command_selectors_cover(higher, lower)
        && host_globs_cover(&higher.host_globs, &lower.host_globs)
        && mcp_covers(higher, lower)
}

fn modes_cover(higher: &[PermissionMode], lower: &[PermissionMode]) -> bool {
    if higher.is_empty() {
        return true;
    }
    if lower.is_empty() {
        return false;
    }
    lower.iter().all(|m| higher.contains(m))
}

fn tools_cover(higher: &CompiledRule, lower: &CompiledRule) -> bool {
    if higher.tools.iter().any(|t| t == "*") {
        return true;
    }
    if higher.tools.is_empty() && lower.tools.is_empty() {
        return true;
    }
    if higher.tools.is_empty() || lower.tools.is_empty() {
        return false;
    }
    lower.tools.iter().all(|lt| {
        higher
            .tools
            .iter()
            .any(|ht| canonical_tool_group(ht) == canonical_tool_group(lt))
    })
}

fn canonical_tool_group(tool: &str) -> &str {
    match tool {
        "read" | "file_read" | "grep" | "find" | "ls" => "file_read",
        "write" | "edit" | "file_write" => "file_write",
        "bash" | "shell" | "shell_exec" => "shell_exec",
        "fetch" | "web_fetch" | "network_fetch" => "network_fetch",
        "mcp" | "mcp_call" => "mcp_call",
        other => other,
    }
}

fn external_dir_covers(higher: Option<bool>, lower: Option<bool>) -> bool {
    match higher {
        None => true,
        Some(h) => lower == Some(h),
    }
}

fn path_globs_cover(
    higher: &[crate::config::CompiledGlob],
    lower: &[crate::config::CompiledGlob],
) -> bool {
    if higher.is_empty() {
        return true;
    }
    if lower.is_empty() {
        return false;
    }
    lower.iter().all(|lg| {
        higher
            .iter()
            .any(|hg| hg.raw == lg.raw || hg.raw == "**" || hg.raw == "/**" || hg.is_match(&lg.raw))
    })
}

fn command_selectors_cover(higher: &CompiledRule, lower: &CompiledRule) -> bool {
    let higher_has_prefix = !higher.command_prefixes.is_empty();
    let higher_has_regex = higher.command_regex.is_some();
    if !higher_has_prefix && !higher_has_regex {
        return true;
    }

    if lower.command_prefixes.is_empty() && lower.command_regex_raw.is_none() {
        return false;
    }

    if !lower.command_prefixes.is_empty() {
        let all_prefixes_covered = lower.command_prefixes.iter().all(|lp| {
            let covered_by_prefix = higher
                .command_prefixes
                .iter()
                .any(|hp| hp.len() <= lp.len() && lp[..hp.len()] == hp[..]);
            let covered_by_regex = higher
                .command_regex
                .as_ref()
                .is_some_and(|re| re.is_match(&lp.join(" ")));
            covered_by_prefix || covered_by_regex
        });
        if !all_prefixes_covered {
            return false;
        }
    }

    if let Some(lower_re) = &lower.command_regex_raw {
        let covered = higher.command_regex_raw.as_deref() == Some(lower_re.as_str());
        if !covered {
            return false;
        }
    }

    true
}

fn host_globs_cover(
    higher: &[crate::config::CompiledGlob],
    lower: &[crate::config::CompiledGlob],
) -> bool {
    if higher.is_empty() {
        return true;
    }
    if lower.is_empty() {
        return false;
    }
    lower.iter().all(|lg| {
        higher
            .iter()
            .any(|hg| hg.raw == lg.raw || hg.raw == "*" || hg.is_match(&lg.raw))
    })
}

fn mcp_covers(higher: &CompiledRule, lower: &CompiledRule) -> bool {
    let server_ok = match &higher.mcp_server {
        None => true,
        Some(hs) => lower
            .mcp_server
            .as_ref()
            .is_some_and(|ls| hs.raw == ls.raw || hs.raw == "*" || hs.is_match(&ls.raw)),
    };
    if !server_ok {
        return false;
    }
    if higher.mcp_tools.is_empty() {
        return true;
    }
    if lower.mcp_tools.is_empty() {
        return false;
    }
    lower.mcp_tools.iter().all(|lt| {
        higher
            .mcp_tools
            .iter()
            .any(|ht| ht.raw == lt.raw || ht.raw == "*" || ht.is_match(&lt.raw))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{RuleConfig, StringOrVec};
    use std::path::Path;

    #[test]
    fn detects_allow_rule_shadowed_by_higher_priority_deny() {
        let mut snap = PolicySnapshot::empty("/repo".into(), WorkspaceTrust::Trusted);
        let deny = CompiledRule::from_config(
            ConfigTier::Managed,
            &RuleConfig {
                id: "managed-deny-env".into(),
                effect: PolicyDecision::Deny,
                priority: 100,
                tool: Some(StringOrVec::Single("file_read".into())),
                path_glob: Some(StringOrVec::Single("**/.env*".into())),
                command_prefix: vec![],
                command_regex: None,
                external_directory: None,
                host_glob: None,
                mcp_server: None,
                mcp_tool: None,
                modes: vec![],
                reason: Some("no secrets".into()),
            },
            None,
            Path::new("<test>"),
        )
        .unwrap();
        let allow = CompiledRule::from_config(
            ConfigTier::ProjectLocal,
            &RuleConfig {
                id: "local-allow-env".into(),
                effect: PolicyDecision::Allow,
                priority: 10,
                tool: Some(StringOrVec::Single("read".into())),
                path_glob: Some(StringOrVec::Single("app/.env".into())),
                command_prefix: vec![],
                command_regex: None,
                external_directory: None,
                host_glob: None,
                mcp_server: None,
                mcp_tool: None,
                modes: vec![],
                reason: None,
            },
            None,
            Path::new("<test>"),
        )
        .unwrap();
        snap.rules.push(allow);
        snap.rules.push(deny);

        let view = inspect_policy_snapshot(
            &snap,
            PermissionMode::Default,
            SandboxMode::default(),
            &[],
            &[],
        );
        assert_eq!(view.effective_rules.len(), 2);
        assert_eq!(view.effective_rules[0].rule_id, "managed-deny-env");
        assert_eq!(view.effective_rules[1].rule_id, "local-allow-env");
        assert_eq!(
            view.effective_rules[1]
                .shadowed_by
                .as_ref()
                .map(|r| r.rule_id.as_str()),
            Some("managed-deny-env")
        );
        assert_eq!(view.shadowed_warnings.len(), 1);
    }
}
