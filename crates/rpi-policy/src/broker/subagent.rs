//! Subagent monotonic privilege-attenuation derivation (`SubagentProfile`, `SubagentPolicyScope`).

use crate::{
    config::CompiledRule,
    model::{PermissionMode, PolicyDecision, SandboxMode},
};

/// Requested capability profile for spawning a foreground or background subagent.
#[derive(Debug, Clone)]
pub struct SubagentProfile {
    /// Human-readable role label (for example `"reviewer"`, `"searcher"`, `"test-runner"`).
    pub role: String,
    /// Permission mode requested by the subagent definition (always clamped to parent or stricter).
    pub requested_mode: PermissionMode,
    /// Sandbox mode requested by the subagent definition (always clamped to parent or stricter).
    pub requested_sandbox: SandboxMode,
    /// Additional `Deny` rules enforced exclusively for this subagent.
    ///
    /// Non-`Deny` rules supplied here are ignored so a subagent can never inject `Allow` overrides.
    pub extra_denies: Vec<CompiledRule>,
    /// Optional allowlist of tool names permitted for this subagent (`None` inherits parent tools).
    pub allowed_tools: Option<Vec<String>>,
    /// When `true`, the subagent runs in the background and is forced to [`PermissionMode::DontAsk`].
    pub is_background: bool,
}

impl SubagentProfile {
    /// Creates a foreground subagent profile requesting `requested_mode` and default sandbox.
    #[must_use]
    pub fn foreground(role: impl Into<String>, requested_mode: PermissionMode) -> Self {
        Self {
            role: role.into(),
            requested_mode,
            requested_sandbox: SandboxMode::default(),
            extra_denies: Vec::new(),
            allowed_tools: None,
            is_background: false,
        }
    }

    /// Creates a background subagent profile (automatically forced to [`PermissionMode::DontAsk`]).
    #[must_use]
    pub fn background(role: impl Into<String>) -> Self {
        Self {
            role: role.into(),
            requested_mode: PermissionMode::DontAsk,
            requested_sandbox: SandboxMode::default(),
            extra_denies: Vec::new(),
            allowed_tools: None,
            is_background: true,
        }
    }
}

/// Effective monotonically-restricted policy scope derived for a subagent.
#[derive(Debug, Clone)]
pub struct SubagentPolicyScope {
    /// Role name of the subagent.
    pub role: String,
    /// Standardized UI prefix label (`"[Subagent: <role>]"`).
    pub agent_label: String,
    /// Parent session's effective [`PermissionMode`] at derivation time.
    pub parent_mode: PermissionMode,
    /// Effective [`PermissionMode`] (`DontAsk` if background; otherwise `parent_mode.stricter(requested)`).
    pub effective_mode: PermissionMode,
    /// Effective [`SandboxMode`] (`parent_sandbox.stricter(requested_sandbox)`).
    pub effective_sandbox: SandboxMode,
    /// Validated `Deny`-only rules unioned with the parent's policy snapshot.
    pub extra_denies: Vec<CompiledRule>,
    /// Optional restricted tool allowlist.
    pub allowed_tools: Option<Vec<String>>,
    /// Whether this subagent executes in the background without interactive prompts.
    pub is_background: bool,
}

/// Derives a monotonically tightened [`SubagentPolicyScope`] from parent permissions and `profile`.
///
/// Enforces System Invariant 5 (Monotonic Privilege Attenuation):
/// - `effective_mode = if is_background { PermissionMode::DontAsk } else { parent_mode.stricter(requested_mode) }`
/// - `effective_sandbox = parent_sandbox.stricter(requested_sandbox)`
/// - `extra_denies` retains only [`PolicyDecision::Deny`] rules and never removes parent denies.
#[must_use]
pub fn derive_subagent_policy(
    parent_mode: PermissionMode,
    parent_sandbox: &SandboxMode,
    profile: &SubagentProfile,
) -> SubagentPolicyScope {
    let effective_mode = if profile.is_background {
        PermissionMode::DontAsk
    } else {
        parent_mode.stricter(profile.requested_mode)
    };

    let effective_sandbox = parent_sandbox
        .clone()
        .stricter(profile.requested_sandbox.clone());

    let extra_denies = profile
        .extra_denies
        .iter()
        .filter(|rule| rule.effect == PolicyDecision::Deny)
        .cloned()
        .collect();

    SubagentPolicyScope {
        role: profile.role.clone(),
        agent_label: format!("[Subagent: {}]", profile.role),
        parent_mode,
        effective_mode,
        effective_sandbox,
        extra_denies,
        allowed_tools: profile.allowed_tools.clone(),
        is_background: profile.is_background,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subagent_cannot_escalate_mode_or_sandbox_and_background_forces_dont_ask() {
        let mut req = SubagentProfile::foreground("editor", PermissionMode::BypassPermissions);
        req.requested_sandbox = SandboxMode::Unrestricted;

        let derived = derive_subagent_policy(PermissionMode::Default, &SandboxMode::ReadOnly, &req);
        assert_eq!(derived.effective_mode, PermissionMode::Default);
        assert_eq!(derived.effective_sandbox, SandboxMode::ReadOnly);
        assert_eq!(derived.agent_label, "[Subagent: editor]");

        let plan_derived =
            derive_subagent_policy(PermissionMode::Plan, &SandboxMode::default(), &req);
        assert_eq!(plan_derived.effective_mode, PermissionMode::Plan);

        let bg = SubagentProfile {
            role: "indexer".into(),
            requested_mode: PermissionMode::BypassPermissions,
            requested_sandbox: SandboxMode::Unrestricted,
            extra_denies: Vec::new(),
            allowed_tools: None,
            is_background: true,
        };
        let bg_derived = derive_subagent_policy(
            PermissionMode::BypassPermissions,
            &SandboxMode::default(),
            &bg,
        );
        assert_eq!(bg_derived.effective_mode, PermissionMode::DontAsk);
        assert!(bg_derived.is_background);
    }
}
