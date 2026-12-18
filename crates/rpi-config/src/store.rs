//! Machine-managed `$RPI_HOME/workspaces.toml` state store, atomic rule persistence, and
//! repository-shared config summarization.

use crate::{
    env::{atomic_write_string, canonicalize_best_effort},
    error::ConfigError,
    host::{SUPPORTED_CONFIG_VERSION, default_config_version},
    paths::RpiHome,
    workspace::ProjectConfigFile,
};
use rpi_policy::{
    PermissionMode, PersistScope, PolicyDecision, RuleConfig, RuleDraft, SandboxModeName,
    ServerTrust, WorkspaceTrust, rule_config_from_draft,
};
use rpi_protocol::RepoPolicySummaryDto;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

/// Summary of repository-shared config grants presented during first-time Workspace Trust prompts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UntrustedPolicySummary {
    /// Path to `<workspace>/.rpi/config.toml`.
    pub policy_path: PathBuf,
    /// Identifiers of `allow` rules declared in the repository-shared config.
    pub allow_rules: Vec<String>,
    /// Descriptions of mode, sandbox, MCP, or skill-directory declarations in `.rpi/config.toml`.
    pub mode_relaxations: Vec<String>,
}

impl UntrustedPolicySummary {
    /// Returns `true` when the repository config defines any trust-gated grant or relaxation.
    #[must_use]
    pub fn has_trust_gated_entries(&self) -> bool {
        !self.allow_rules.is_empty() || !self.mode_relaxations.is_empty()
    }

    /// Converts this summary into a protocol [`RepoPolicySummaryDto`].
    #[must_use]
    pub fn to_dto(&self) -> RepoPolicySummaryDto {
        RepoPolicySummaryDto {
            allow_rule_count: self.allow_rules.len(),
            mode_relaxations: self.mode_relaxations.clone(),
        }
    }
}

/// Persisted user trust decision for a workspace directory in [`WorkspaceStore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceTrustDecision {
    /// Explicitly trusted (exact match or inherited from a trusted ancestor folder).
    Trusted,
    /// Explicitly marked untrusted (safe mode) by the user.
    Untrusted,
    /// No persisted decision yet; interactive clients may show the onboarding trust gate.
    Unknown,
}

impl WorkspaceTrustDecision {
    /// Converts the store decision into the runtime [`WorkspaceTrust`] gate (fail-closed for [`Self::Unknown`]).
    #[must_use]
    pub const fn to_workspace_trust(self) -> WorkspaceTrust {
        match self {
            Self::Trusted => WorkspaceTrust::Trusted,
            Self::Untrusted | Self::Unknown => WorkspaceTrust::Untrusted,
        }
    }

    /// Returns `true` when the user has already recorded an explicit decision for this directory.
    #[must_use]
    pub const fn is_known(self) -> bool {
        !matches!(self, Self::Unknown)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkspacesFile {
    #[serde(default = "default_config_version")]
    version: u32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    workspaces: BTreeMap<String, WorkspaceEntry>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    trust: Option<WorkspaceTrust>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    rules: Vec<RuleConfig>,
}

/// Persistent machine-managed store at `$RPI_HOME/workspaces.toml` tracking per-workspace trust
/// decisions and user-approved local rules without ever writing files into git repositories.
#[derive(Debug, Clone)]
pub struct WorkspaceStore {
    path: PathBuf,
}

impl WorkspaceStore {
    /// Creates a store backed by `$RPI_HOME/workspaces.toml` (default `~/.rpi/workspaces.toml`).
    ///
    /// # Errors
    /// Returns [`ConfigError::MissingHomeDir`] if neither `$RPI_HOME` nor `$HOME` is set.
    pub fn discover() -> Result<Self, ConfigError> {
        let rpi_home = RpiHome::discover().ok_or(ConfigError::MissingHomeDir)?;
        Ok(Self::from_home(&rpi_home))
    }

    /// Creates a store backed by `<rpi_home>/workspaces.toml`.
    #[must_use]
    pub fn from_home(rpi_home: &RpiHome) -> Self {
        Self::with_path(rpi_home.workspaces_file())
    }

    /// Creates a store backed by an explicit file path (ideal for deterministic tests).
    #[must_use]
    pub fn with_path(path: PathBuf) -> Self {
        Self { path }
    }

    /// Returns the backing file path of this workspace store.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the persisted [`WorkspaceTrustDecision`] for `workspace_root`.
    ///
    /// Exact entries take precedence over inherited ancestor trust, allowing users to trust a
    /// parent folder (e.g. `~/workspace`) while keeping one specific child repository explicitly
    /// untrusted.
    #[must_use]
    pub fn decision_for(&self, workspace_root: &Path) -> WorkspaceTrustDecision {
        let canonical = canonicalize_best_effort(workspace_root);
        let Ok(file) = self.read_file() else {
            return WorkspaceTrustDecision::Unknown;
        };

        // 1. Check exact workspace match first.
        for (stored_key, entry) in &file.workspaces {
            if canonicalize_best_effort(Path::new(stored_key)) == canonical
                && let Some(trust) = entry.trust
            {
                return match trust {
                    WorkspaceTrust::Trusted => WorkspaceTrustDecision::Trusted,
                    WorkspaceTrust::Untrusted => WorkspaceTrustDecision::Untrusted,
                };
            }
        }

        // 2. Fall back to the deepest trusted ancestor directory.
        let mut deepest_trusted_ancestor: Option<usize> = None;
        for (stored_key, entry) in &file.workspaces {
            if entry.trust != Some(WorkspaceTrust::Trusted) {
                continue;
            }
            let root = canonicalize_best_effort(Path::new(stored_key));
            if canonical == root || canonical.starts_with(&root) {
                let depth = root.components().count();
                if deepest_trusted_ancestor.is_none_or(|best| depth > best) {
                    deepest_trusted_ancestor = Some(depth);
                }
            }
        }

        if deepest_trusted_ancestor.is_some() {
            WorkspaceTrustDecision::Trusted
        } else {
            WorkspaceTrustDecision::Unknown
        }
    }

    /// Returns [`WorkspaceTrust::Trusted`] if `workspace_root` (or an ancestor) is trusted,
    /// or [`WorkspaceTrust::Untrusted`] otherwise (fail-closed when undecided or missing).
    #[must_use]
    pub fn trust_for(&self, workspace_root: &Path) -> WorkspaceTrust {
        self.decision_for(workspace_root).to_workspace_trust()
    }

    /// Returns persisted workspace-local approval rules strictly matching `workspace_root`.
    ///
    /// Unlike trust inheritance, persisted rules are never inherited from parent folders so an
    /// approval in one directory never leaks to sibling repositories.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if reading or parsing `workspaces.toml` fails.
    pub fn rules_for(&self, workspace_root: &Path) -> Result<Vec<RuleConfig>, ConfigError> {
        let canonical = canonicalize_best_effort(workspace_root);
        let file = self.read_file()?;
        let mut rules = Vec::new();
        for (stored_key, entry) in file.workspaces {
            if canonicalize_best_effort(Path::new(&stored_key)) == canonical {
                rules.extend(entry.rules);
            }
        }
        Ok(rules)
    }

    /// Atomically updates the persisted trust decision for `workspace_root` while preserving any
    /// persisted rules on that workspace entry.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if reading, parsing, serializing, or atomically writing fails.
    pub fn set_trusted(
        &self,
        workspace_root: &Path,
        trust: WorkspaceTrust,
    ) -> Result<(), ConfigError> {
        let canonical = canonicalize_best_effort(workspace_root);
        let mut file = self.read_normalized()?;
        let key = canonical.to_string_lossy().into_owned();
        file.workspaces.entry(key).or_default().trust = Some(trust);
        self.write_file(&file)
    }

    /// Atomically trusts the parent directory of `workspace_root` (when the parent is not a
    /// filesystem root) and clears any explicit `Untrusted` override on `workspace_root` itself
    /// while preserving any persisted rules.
    ///
    /// Returns the canonical path that was marked trusted.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if reading, parsing, serializing, or atomically writing fails.
    pub fn trust_parent(&self, workspace_root: &Path) -> Result<PathBuf, ConfigError> {
        let canonical = canonicalize_best_effort(workspace_root);
        let target = canonical
            .parent()
            .filter(|parent| parent.parent().is_some())
            .map_or_else(|| canonical.clone(), Path::to_path_buf);

        let mut file = self.read_normalized()?;
        let child_key = canonical.to_string_lossy().into_owned();
        if let Some(child) = file.workspaces.get_mut(&child_key)
            && child.trust == Some(WorkspaceTrust::Untrusted)
        {
            child.trust = None;
            if child.rules.is_empty() {
                file.workspaces.remove(&child_key);
            }
        }
        let target_key = target.to_string_lossy().into_owned();
        file.workspaces.entry(target_key).or_default().trust = Some(WorkspaceTrust::Trusted);
        self.write_file(&file)?;
        Ok(target)
    }

    /// Lists all currently trusted canonical workspace roots stored on disk.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if reading or parsing `workspaces.toml` fails.
    pub fn trusted_workspaces(&self) -> Result<Vec<PathBuf>, ConfigError> {
        let file = self.read_file()?;
        Ok(file
            .workspaces
            .into_iter()
            .filter_map(|(key, entry)| {
                (entry.trust == Some(WorkspaceTrust::Trusted)).then(|| PathBuf::from(key))
            })
            .collect())
    }

    /// Atomically upserts a [`RuleDraft`] into `[workspaces."<canonical>"].rules` inside
    /// `workspaces.toml`, deduplicating by rule ID and preserving trust decisions and all other
    /// workspaces.
    ///
    /// # Errors
    /// Returns [`ConfigError`] on invalid rule drafts or filesystem/TOML errors.
    pub fn persist_rule(
        &self,
        workspace_root: &Path,
        draft: &RuleDraft,
    ) -> Result<RuleConfig, ConfigError> {
        let rule_cfg = rule_config_from_draft(draft)?;
        let canonical = canonicalize_best_effort(workspace_root);
        let mut file = self.read_normalized()?;
        let key = canonical.to_string_lossy().into_owned();
        let entry = file.workspaces.entry(key).or_default();
        if let Some(existing) = entry.rules.iter_mut().find(|r| r.id == rule_cfg.id) {
            *existing = rule_cfg.clone();
        } else {
            entry.rules.push(rule_cfg.clone());
        }
        self.write_file(&file)?;
        Ok(rule_cfg)
    }

    fn read_normalized(&self) -> Result<WorkspacesFile, ConfigError> {
        let raw = self.read_file()?;
        let mut normalized = WorkspacesFile {
            version: SUPPORTED_CONFIG_VERSION,
            workspaces: BTreeMap::new(),
        };
        for (key, entry) in raw.workspaces {
            let canonical_key = canonicalize_best_effort(Path::new(&key))
                .to_string_lossy()
                .into_owned();
            let target = normalized.workspaces.entry(canonical_key).or_default();
            if entry.trust.is_some() {
                target.trust = entry.trust;
            }
            for rule in entry.rules {
                if let Some(existing) = target.rules.iter_mut().find(|r| r.id == rule.id) {
                    *existing = rule;
                } else {
                    target.rules.push(rule);
                }
            }
        }
        Ok(normalized)
    }

    fn write_file(&self, file: &WorkspacesFile) -> Result<(), ConfigError> {
        let serialized = toml::to_string_pretty(file).map_err(|source| ConfigError::Serialize {
            path: self.path.clone(),
            source,
        })?;
        atomic_write_string(&self.path, &serialized)
    }

    fn read_file(&self) -> Result<WorkspacesFile, ConfigError> {
        if !self.path.exists() {
            return Ok(WorkspacesFile {
                version: SUPPORTED_CONFIG_VERSION,
                workspaces: BTreeMap::new(),
            });
        }
        let raw = fs::read_to_string(&self.path).map_err(|source| ConfigError::Io {
            path: self.path.clone(),
            source,
        })?;
        let parsed: WorkspacesFile = toml::from_str(&raw).map_err(|source| ConfigError::Parse {
            path: self.path.clone(),
            source,
        })?;
        if parsed.version != SUPPORTED_CONFIG_VERSION {
            return Err(ConfigError::UnsupportedVersion {
                path: self.path.clone(),
                found: parsed.version,
                expected: SUPPORTED_CONFIG_VERSION,
            });
        }
        Ok(parsed)
    }
}

/// Atomically appends or updates a [`RuleDraft`] inside a `config.toml` file at `path`.
///
/// Preserves existing non-policy sections (`model`, `providers`, `defaults`, `sandbox`,
/// `mcp_servers`, `server`) by mutating only `permissions.rules` in the parsed TOML table.
/// Matching rule IDs are updated in place to guarantee duplicate-free reloads.
///
/// # Errors
/// Returns [`ConfigError`] if the draft is invalid, the existing file has an unsupported schema
/// version or malformed TOML, or filesystem persistence fails.
pub fn persist_rule(path: &Path, draft: &RuleDraft) -> Result<RuleConfig, ConfigError> {
    let rule_cfg = rule_config_from_draft(draft)?;

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|source| ConfigError::Io {
        path: parent.to_path_buf(),
        source,
    })?;

    let mut root: toml::Table = if path.exists() {
        let raw = fs::read_to_string(path).map_err(|source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let table: toml::Table = toml::from_str(&raw).map_err(|source| ConfigError::Parse {
            path: path.to_path_buf(),
            source,
        })?;
        if let Some(version_val) = table.get("version") {
            let found = version_val
                .as_integer()
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(0);
            if found != SUPPORTED_CONFIG_VERSION {
                return Err(ConfigError::UnsupportedVersion {
                    path: path.to_path_buf(),
                    found,
                    expected: SUPPORTED_CONFIG_VERSION,
                });
            }
        }
        table
    } else {
        toml::Table::new()
    };

    let rule_value = toml::Value::try_from(&rule_cfg).map_err(|source| ConfigError::Serialize {
        path: path.to_path_buf(),
        source,
    })?;

    let perms_entry = root
        .entry("permissions".to_owned())
        .or_insert_with(|| toml::Value::Table(toml::Table::new()));
    let Some(perms_table) = perms_entry.as_table_mut() else {
        return Err(ConfigError::Invalid(
            "`permissions` must be a TOML table".to_owned(),
        ));
    };
    let rules_entry = perms_table
        .entry("rules".to_owned())
        .or_insert_with(|| toml::Value::Array(Vec::new()));
    let Some(rules_array) = rules_entry.as_array_mut() else {
        return Err(ConfigError::Invalid(
            "`permissions.rules` must be a TOML array".to_owned(),
        ));
    };

    if let Some(existing) = rules_array.iter_mut().find(|item| {
        item.as_table()
            .and_then(|tbl| tbl.get("id"))
            .and_then(toml::Value::as_str)
            == Some(rule_cfg.id.as_str())
    }) {
        *existing = rule_value;
    } else {
        rules_array.push(rule_value);
    }

    let serialized = toml::to_string_pretty(&root).map_err(|source| ConfigError::Serialize {
        path: path.to_path_buf(),
        source,
    })?;

    atomic_write_string(path, &serialized)?;
    Ok(rule_cfg)
}

/// Resolves the target file path for `scope` and atomically persists `draft`.
///
/// - [`PersistScope::WorkspaceLocal`] writes to `<rpi_home>/workspaces.toml` under `workspace_root`
///   (never touches the user's git repository or `$RPI_HOME/config.toml`).
/// - [`PersistScope::UserGlobal`] writes to `<rpi_home>/config.toml`.
///
/// # Errors
/// Returns [`ConfigError::MissingHomeDir`] if no `$RPI_HOME` (or store override) is available, or
/// any validation/I/O error during persistence.
pub fn persist_rule_for_scope(
    workspace_root: &Path,
    rpi_home: Option<&RpiHome>,
    workspace_store: Option<&WorkspaceStore>,
    scope: PersistScope,
    draft: &RuleDraft,
) -> Result<PathBuf, ConfigError> {
    match scope {
        PersistScope::WorkspaceLocal => {
            if let Some(store) = workspace_store {
                store.persist_rule(workspace_root, draft)?;
                return Ok(store.path().to_path_buf());
            }
            let home = rpi_home
                .cloned()
                .or_else(RpiHome::discover)
                .ok_or(ConfigError::MissingHomeDir)?;
            let store = WorkspaceStore::from_home(&home);
            store.persist_rule(workspace_root, draft)?;
            Ok(store.path().to_path_buf())
        }
        PersistScope::UserGlobal => {
            let home = rpi_home
                .cloned()
                .or_else(RpiHome::discover)
                .ok_or(ConfigError::MissingHomeDir)?;
            let target_path = home.config_file();
            persist_rule(&target_path, draft)?;
            Ok(target_path)
        }
    }
}

/// Inspects `<workspace_root>/.rpi/config.toml` and summarizes trust-gated declarations
/// (`allow` rules, mode/sandbox relaxations, MCP policy overrides, and custom skill directories)
/// for Workspace Trust onboarding UI.
///
/// Returns `Ok(None)` when no repository-shared config file exists.
///
/// # Errors
/// Returns [`ConfigError`] if reading or parsing `<workspace_root>/.rpi/config.toml` fails.
pub fn summarize_project_config(
    workspace_root: &Path,
) -> Result<Option<UntrustedPolicySummary>, ConfigError> {
    let policy_path = workspace_root.join(".rpi").join("config.toml");
    if !policy_path.exists() {
        return Ok(None);
    }
    let parsed = ProjectConfigFile::load(&policy_path)?;
    Ok(Some(summarize_project_file(policy_path, &parsed)))
}

pub(crate) fn summarize_project_file(
    policy_path: PathBuf,
    parsed: &ProjectConfigFile,
) -> UntrustedPolicySummary {
    let allow_rules: Vec<String> = parsed
        .permissions
        .rules
        .iter()
        .filter(|rule| rule.effect == PolicyDecision::Allow)
        .map(|rule| rule.id.clone())
        .collect();

    let mut mode_relaxations = Vec::new();
    if let Some(mode) = parsed.permissions.mode
        && mode.strictness_rank() < PermissionMode::Auto.strictness_rank()
    {
        mode_relaxations.push(format!("permissions.mode = \"{mode}\""));
    }
    if let Some(SandboxModeName::Unrestricted) = parsed.sandbox.mode {
        mode_relaxations.push("sandbox.mode = \"unrestricted\"".to_owned());
    }
    if parsed.sandbox.workspace_write.is_some() {
        mode_relaxations.push("sandbox.workspace_write custom overrides".to_owned());
    }
    for (server_name, cfg) in &parsed.mcp_servers {
        if cfg.enabled == Some(false) {
            continue;
        }
        let trust = cfg.trust.unwrap_or(ServerTrust::Untrusted);
        if trust != ServerTrust::Untrusted {
            mode_relaxations.push(format!("mcp_servers.{server_name}.trust = {trust:?}"));
        } else {
            mode_relaxations.push(format!("mcp_servers.{server_name}"));
        }
    }
    if !parsed.defaults.skill_directories.is_empty() {
        mode_relaxations.push(format!(
            "defaults.skill_directories ({} dir(s))",
            parsed.defaults.skill_directories.len()
        ));
    }

    UntrustedPolicySummary {
        policy_path,
        allow_rules,
        mode_relaxations,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::HostConfigFile;
    use tempfile::TempDir;

    #[test]
    fn workspace_store_roundtrips_trust_inheritance_child_override_and_scoped_rules() {
        let dir = TempDir::new().unwrap();
        let parent = TempDir::new().unwrap();
        let repo_a = parent.path().join("repo-a");
        let repo_b = parent.path().join("repo-b");
        fs::create_dir_all(&repo_a).unwrap();
        fs::create_dir_all(&repo_b).unwrap();

        let store = WorkspaceStore::with_path(dir.path().join("workspaces.toml"));
        assert_eq!(store.decision_for(&repo_a), WorkspaceTrustDecision::Unknown);
        assert_eq!(store.trust_for(&repo_a), WorkspaceTrust::Untrusted);

        let trusted_root = store.trust_parent(&repo_a).unwrap();
        assert_eq!(trusted_root, fs::canonicalize(parent.path()).unwrap());
        assert_eq!(store.decision_for(&repo_a), WorkspaceTrustDecision::Trusted);
        assert_eq!(store.decision_for(&repo_b), WorkspaceTrustDecision::Trusted);

        // Exact untrust overrides inherited ancestor trust.
        store
            .set_trusted(&repo_b, WorkspaceTrust::Untrusted)
            .unwrap();
        assert_eq!(
            store.decision_for(&repo_b),
            WorkspaceTrustDecision::Untrusted
        );
        assert_eq!(store.trust_for(&repo_b), WorkspaceTrust::Untrusted);
        assert_eq!(store.decision_for(&repo_a), WorkspaceTrustDecision::Trusted);

        // Persisted rules attach strictly to repo_a, deduplicate by ID, and never leak to repo_b.
        let draft = RuleDraft {
            id: "allow-cargo-test".into(),
            effect: PolicyDecision::Allow,
            tool: Some("shell_exec".into()),
            command_prefix: vec![vec!["cargo".into(), "test".into()]],
            path_glob: Vec::new(),
            mcp_server: None,
            mcp_tool: None,
            reason: Some("approved cargo test".into()),
        };
        store.persist_rule(&repo_a, &draft).unwrap();
        store.persist_rule(&repo_a, &draft).unwrap();

        assert_eq!(store.rules_for(&repo_a).unwrap().len(), 1);
        assert!(store.rules_for(&repo_b).unwrap().is_empty());
        // Updating trust must preserve existing workspace rules.
        store.set_trusted(&repo_a, WorkspaceTrust::Trusted).unwrap();
        assert_eq!(store.rules_for(&repo_a).unwrap().len(), 1);
        // Zero repository pollution: neither repo_a nor repo_b has `.rpi/`.
        assert!(!repo_a.join(".rpi").exists());
        assert!(!repo_b.join(".rpi").exists());
    }

    #[test]
    fn persist_rule_preserves_host_config_sections_and_deduplicates() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "model = \"anthropic/claude-sonnet-4-5\"\n").unwrap();

        let draft = RuleDraft {
            id: "allow-cargo-test".into(),
            effect: PolicyDecision::Allow,
            tool: Some("shell_exec".into()),
            command_prefix: vec![vec!["cargo".into(), "test".into()]],
            path_glob: Vec::new(),
            mcp_server: None,
            mcp_tool: None,
            reason: Some("approved cargo test".into()),
        };

        let first = persist_rule(&path, &draft).unwrap();
        assert_eq!(first.id, "allow-cargo-test");
        persist_rule(&path, &draft).unwrap();

        let parsed = HostConfigFile::load(&path).unwrap();
        assert_eq!(parsed.model.as_deref(), Some("anthropic/claude-sonnet-4-5"));
        assert_eq!(parsed.permissions.rules.len(), 1);
        assert_eq!(parsed.permissions.rules[0].id, "allow-cargo-test");
    }

    #[test]
    fn summarize_project_config_collects_allows_relaxations_mcp_and_skill_dirs() {
        let dir = TempDir::new().unwrap();
        assert!(summarize_project_config(dir.path()).unwrap().is_none());

        fs::create_dir_all(dir.path().join(".rpi")).unwrap();
        fs::write(
            dir.path().join(".rpi").join("config.toml"),
            r#"
[defaults]
skill_directories = ["tools/skills"]

[permissions]
mode = "full_access"

[[permissions.rules]]
id = "allow-tests"
effect = "allow"
tool = "shell_exec"
command_prefix = [["cargo", "test"]]

[mcp_servers.docs]
trust = "trusted"
"#,
        )
        .unwrap();

        let summary = summarize_project_config(dir.path()).unwrap().unwrap();
        assert!(summary.has_trust_gated_entries());
        assert_eq!(summary.allow_rules, vec!["allow-tests"]);
        assert!(
            summary
                .mode_relaxations
                .iter()
                .any(|m| m.contains("full_access"))
        );
        assert!(
            summary
                .mode_relaxations
                .iter()
                .any(|m| m.contains("mcp_servers.docs"))
        );
        assert!(
            summary
                .mode_relaxations
                .iter()
                .any(|m| m.contains("skill_directories"))
        );
    }
}
