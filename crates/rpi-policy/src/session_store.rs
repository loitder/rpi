//! Session-scoped in-memory rule store (`SessionRuleStore`).

use crate::{
    config::{CompiledRule, rule_config_from_draft},
    error::PolicyConfigError,
    model::{ConfigTier, RuleDraft},
};
use std::path::Path;
use time::OffsetDateTime;

/// A single live session rule entry stored inside [`SessionRuleStore`].
#[derive(Debug, Clone)]
pub struct SessionRuleEntry {
    /// Unique identifier of this session rule.
    pub id: String,
    /// Original [`RuleDraft`] approved by the user.
    pub draft: RuleDraft,
    /// Pre-compiled rule evaluated at [`ConfigTier::SessionMemory`].
    pub compiled: CompiledRule,
    /// UTC timestamp when the rule was installed.
    pub created_at: OffsetDateTime,
}

/// Live in-memory rule store bound to a single `session_id`.
///
/// Entries live only for the lifetime of the session, are evaluated at
/// [`ConfigTier::SessionMemory`], and can be individually revoked or cleared.
#[derive(Debug, Clone)]
pub struct SessionRuleStore {
    session_id: String,
    entries: Vec<SessionRuleEntry>,
}

impl SessionRuleStore {
    /// Creates an empty [`SessionRuleStore`] bound to `session_id`.
    #[must_use]
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            entries: Vec::new(),
        }
    }

    /// Returns the owning session identifier.
    #[must_use]
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Compiles and inserts (or replaces by ID) a session-scoped rule from `draft`.
    pub fn add(&mut self, draft: RuleDraft) -> Result<CompiledRule, PolicyConfigError> {
        let rule_cfg =
            rule_config_from_draft(&draft).map_err(|err| PolicyConfigError::InvalidRule {
                path: Path::new("<session>").to_path_buf(),
                rule_id: draft.id.clone(),
                message: err.to_string(),
            })?;
        let compiled = CompiledRule::from_config(
            ConfigTier::SessionMemory,
            &rule_cfg,
            std::env::var_os("HOME")
                .map(std::path::PathBuf::from)
                .as_deref(),
            Path::new("<session>"),
        )?;

        let id = compiled.id.clone();
        let entry = SessionRuleEntry {
            id: id.clone(),
            draft,
            compiled: compiled.clone(),
            created_at: OffsetDateTime::now_utc(),
        };

        if let Some(existing) = self.entries.iter_mut().find(|e| e.id == id) {
            *existing = entry;
        } else {
            self.entries.push(entry);
        }

        Ok(compiled)
    }

    /// Returns all active session rule entries in insertion order.
    #[must_use]
    pub fn list(&self) -> &[SessionRuleEntry] {
        &self.entries
    }

    /// Returns a cloned vector of pre-compiled rules ready for [`crate::PolicyEvalInput`].
    #[must_use]
    pub fn compiled_rules(&self) -> Vec<CompiledRule> {
        self.entries.iter().map(|e| e.compiled.clone()).collect()
    }

    /// Revokes a session rule by `rule_id`, returning `true` if a rule was removed.
    pub fn revoke(&mut self, rule_id: &str) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e.id != rule_id);
        self.entries.len() != before
    }

    /// Removes all session-scoped rules.
    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::PolicyDecision;

    #[test]
    fn add_list_revoke_and_clear_session_rules() {
        let mut store = SessionRuleStore::new("ses_test");
        assert_eq!(store.session_id(), "ses_test");
        assert!(store.list().is_empty());

        let draft = RuleDraft {
            id: "session-cargo-test".into(),
            effect: PolicyDecision::Allow,
            tool: Some("shell_exec".into()),
            command_prefix: vec![vec!["cargo".into(), "test".into()]],
            path_glob: Vec::new(),
            mcp_server: None,
            mcp_tool: None,
            reason: None,
        };
        let compiled = store.add(draft).unwrap();
        assert_eq!(compiled.tier, ConfigTier::SessionMemory);
        assert_eq!(store.list().len(), 1);
        assert_eq!(store.compiled_rules().len(), 1);

        assert!(store.revoke("session-cargo-test"));
        assert!(!store.revoke("session-cargo-test"));
        assert!(store.list().is_empty());

        store
            .add(RuleDraft {
                id: "r1".into(),
                effect: PolicyDecision::Allow,
                tool: Some("shell_exec".into()),
                command_prefix: vec![vec!["git".into(), "status".into()]],
                path_glob: Vec::new(),
                mcp_server: None,
                mcp_tool: None,
                reason: None,
            })
            .unwrap();
        store.clear();
        assert!(store.list().is_empty());
    }
}
