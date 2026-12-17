//! Atomic rule persistence, project config summarization, and Workspace Trust storage.

use crate::{
    error::ConfigError,
    loader::resolve_rpi_home,
    schema::{ConfigFile, SUPPORTED_CONFIG_VERSION},
};
use rpi_policy::{
    PermissionMode, PersistScope, PolicyDecision, RuleConfig, RuleDraft, SandboxModeName,
    ServerTrust, WorkspaceTrust, rule_config_from_draft,
};
use rpi_protocol::RepoPolicySummaryDto;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

/// Summary of repository-shared config grants presented during first-time Workspace Trust prompts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UntrustedPolicySummary {
    /// Path to `<workspace>/.rpi/config.toml`.
    pub policy_path: PathBuf,
    /// Identifiers of `allow` rules declared in the repository-shared config.
    pub allow_rules: Vec<String>,
    /// Descriptions of mode, sandbox, MCP, or provider declarations in the repository-shared config.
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

/// Atomically appends or updates a [`RuleDraft`] inside a TOML `config.toml` file at `path`.
///
/// Parent directories are created automatically. Existing non-policy sections (`model`, `providers`,
/// `defaults`, `sandbox`, `mcp_servers`, `server`) are preserved intact by mutating only
/// `permissions.rules` in the parsed TOML table. Matching rule IDs are updated in place to
/// guarantee duplicate-free reloads. Writes go to a sibling temporary file, are flushed with
/// [`std::fs::File::sync_all`], and atomically renamed over `path`.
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

/// Resolves the target configuration file path for `scope` and atomically persists `draft`.
///
/// - [`PersistScope::ProjectLocal`] writes to `<workspace_root>/.rpi/config.local.toml`.
/// - [`PersistScope::UserGlobal`] writes to `<rpi_home>/config.toml` (falling back to
///   [`resolve_rpi_home`] when `rpi_home` is `None`).
///
/// # Errors
/// Returns [`ConfigError::MissingHomeDir`] if `UserGlobal` is requested without an available
/// `rpi_home`, or any validation/I/O error from [`persist_rule`].
pub fn persist_rule_for_scope(
    workspace_root: &Path,
    rpi_home: Option<&Path>,
    scope: PersistScope,
    draft: &RuleDraft,
) -> Result<PathBuf, ConfigError> {
    let target_path = match scope {
        PersistScope::ProjectLocal => workspace_root.join(".rpi").join("config.local.toml"),
        PersistScope::UserGlobal => {
            let dir = rpi_home
                .map(Path::to_path_buf)
                .or_else(resolve_rpi_home)
                .ok_or(ConfigError::MissingHomeDir)?;
            dir.join("config.toml")
        }
    };
    persist_rule(&target_path, draft)?;
    Ok(target_path)
}

/// Persisted user decision for a workspace directory in [`WorkspaceTrustStore`].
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
struct TrustedWorkspacesFile {
    #[serde(default = "default_trust_version")]
    version: u32,
    #[serde(default)]
    trusted_roots: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    untrusted_roots: Vec<PathBuf>,
}

const fn default_trust_version() -> u32 {
    SUPPORTED_CONFIG_VERSION
}

/// Persistent user-level store tracking explicitly trusted workspace directories.
///
/// Defaults to `$RPI_HOME/trusted-workspaces.toml` (`~/.rpi/trusted-workspaces.toml`);
/// use [`Self::with_path`] for deterministic tests.
#[derive(Debug, Clone)]
pub struct WorkspaceTrustStore {
    path: PathBuf,
}

impl WorkspaceTrustStore {
    /// Creates a store backed by `$RPI_HOME/trusted-workspaces.toml` (default `~/.rpi/trusted-workspaces.toml`).
    ///
    /// # Errors
    /// Returns [`ConfigError::MissingHomeDir`] if neither `$RPI_HOME` nor `$HOME` is set.
    pub fn new() -> Result<Self, ConfigError> {
        let rpi_home = resolve_rpi_home().ok_or(ConfigError::MissingHomeDir)?;
        Ok(Self::with_path(rpi_home.join("trusted-workspaces.toml")))
    }

    /// Creates a store backed by an explicit file path (ideal for tests and custom home dirs).
    #[must_use]
    pub fn with_path(path: PathBuf) -> Self {
        Self { path }
    }

    /// Returns the backing file path of this trust store.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the persisted [`WorkspaceTrustDecision`] for `workspace_root`.
    ///
    /// Exact entries in `untrusted_roots` take precedence over inherited ancestor trust,
    /// allowing users to trust a parent folder (e.g. `~/workspace`) while keeping one
    /// specific child repository explicitly untrusted.
    #[must_use]
    pub fn decision_for(&self, workspace_root: &Path) -> WorkspaceTrustDecision {
        let canonical = canonicalize_best_effort(workspace_root);
        let Ok(file) = self.read_file() else {
            return WorkspaceTrustDecision::Unknown;
        };
        if file
            .untrusted_roots
            .iter()
            .any(|stored| canonicalize_best_effort(stored) == canonical)
        {
            return WorkspaceTrustDecision::Untrusted;
        }
        if file.trusted_roots.iter().any(|stored| {
            let root = canonicalize_best_effort(stored);
            canonical == root || canonical.starts_with(&root)
        }) {
            return WorkspaceTrustDecision::Trusted;
        }
        WorkspaceTrustDecision::Unknown
    }

    /// Returns [`WorkspaceTrust::Trusted`] if `workspace_root` (or an ancestor) is trusted,
    /// or [`WorkspaceTrust::Untrusted`] otherwise (fail-closed when undecided or missing).
    #[must_use]
    pub fn trust_for(&self, workspace_root: &Path) -> WorkspaceTrust {
        self.decision_for(workspace_root).to_workspace_trust()
    }

    /// Atomically updates the persisted trust decision for `workspace_root`.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if reading, parsing, serializing, or atomically writing fails.
    pub fn set_trusted(
        &self,
        workspace_root: &Path,
        trust: WorkspaceTrust,
    ) -> Result<(), ConfigError> {
        let canonical = canonicalize_best_effort(workspace_root);
        let file = self.read_file()?;
        let mut trusted: BTreeSet<PathBuf> = file
            .trusted_roots
            .into_iter()
            .map(|p| canonicalize_best_effort(&p))
            .collect();
        let mut untrusted: BTreeSet<PathBuf> = file
            .untrusted_roots
            .into_iter()
            .map(|p| canonicalize_best_effort(&p))
            .collect();

        match trust {
            WorkspaceTrust::Trusted => {
                untrusted.remove(&canonical);
                trusted.insert(canonical);
            }
            WorkspaceTrust::Untrusted => {
                trusted.remove(&canonical);
                untrusted.insert(canonical);
            }
        }

        self.write_sets(trusted, untrusted)
    }

    /// Atomically trusts the parent directory of `workspace_root` (when the parent is not a
    /// filesystem root) and clears any explicit untrust override on `workspace_root` itself.
    ///
    /// Returns the canonical path that was added to `trusted_roots`.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if reading, parsing, serializing, or atomically writing fails.
    pub fn trust_parent(&self, workspace_root: &Path) -> Result<PathBuf, ConfigError> {
        let canonical = canonicalize_best_effort(workspace_root);
        let target = canonical
            .parent()
            .filter(|parent| parent.parent().is_some())
            .map_or_else(|| canonical.clone(), Path::to_path_buf);

        let file = self.read_file()?;
        let mut trusted: BTreeSet<PathBuf> = file
            .trusted_roots
            .into_iter()
            .map(|p| canonicalize_best_effort(&p))
            .collect();
        let mut untrusted: BTreeSet<PathBuf> = file
            .untrusted_roots
            .into_iter()
            .map(|p| canonicalize_best_effort(&p))
            .collect();

        untrusted.remove(&canonical);
        untrusted.remove(&target);
        trusted.insert(target.clone());
        self.write_sets(trusted, untrusted)?;
        Ok(target)
    }

    /// Lists all currently trusted canonical workspace roots stored on disk.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if reading or parsing the trust store fails.
    pub fn trusted_workspaces(&self) -> Result<Vec<PathBuf>, ConfigError> {
        Ok(self.read_file()?.trusted_roots)
    }

    fn write_sets(
        &self,
        trusted: BTreeSet<PathBuf>,
        untrusted: BTreeSet<PathBuf>,
    ) -> Result<(), ConfigError> {
        let updated = TrustedWorkspacesFile {
            version: SUPPORTED_CONFIG_VERSION,
            trusted_roots: trusted.into_iter().collect(),
            untrusted_roots: untrusted.into_iter().collect(),
        };
        let serialized =
            toml::to_string_pretty(&updated).map_err(|source| ConfigError::Serialize {
                path: self.path.clone(),
                source,
            })?;
        atomic_write_string(&self.path, &serialized)
    }

    fn read_file(&self) -> Result<TrustedWorkspacesFile, ConfigError> {
        if !self.path.exists() {
            return Ok(TrustedWorkspacesFile {
                version: SUPPORTED_CONFIG_VERSION,
                trusted_roots: Vec::new(),
                untrusted_roots: Vec::new(),
            });
        }
        let raw = fs::read_to_string(&self.path).map_err(|source| ConfigError::Io {
            path: self.path.clone(),
            source,
        })?;
        let parsed: TrustedWorkspacesFile =
            toml::from_str(&raw).map_err(|source| ConfigError::Parse {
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

/// Inspects `<workspace_root>/.rpi/config.toml` and summarizes trust-gated declarations
/// (`allow` rules, mode/sandbox overrides, MCP servers, and custom providers) for Workspace Trust UI.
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
    let parsed = ConfigFile::load(&policy_path)?;
    Ok(Some(summarize_config_file(policy_path, &parsed)))
}

pub(crate) fn summarize_config_file(
    policy_path: PathBuf,
    parsed: &ConfigFile,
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
    for name in parsed.providers.keys() {
        mode_relaxations.push(format!("providers.{name}"));
    }

    UntrustedPolicySummary {
        policy_path,
        allow_rules,
        mode_relaxations,
    }
}

fn canonicalize_best_effort(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn atomic_write_string(path: &Path, contents: &str) -> Result<(), ConfigError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|source| ConfigError::Io {
        path: parent.to_path_buf(),
        source,
    })?;

    let mut tmp = NamedTempFile::new_in(parent).map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    tmp.write_all(contents.as_bytes())
        .map_err(|source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    tmp.as_file().sync_all().map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    tmp.persist(path).map_err(|err| ConfigError::Io {
        path: path.to_path_buf(),
        source: err.error,
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn persist_rule_creates_deduplicates_preserves_other_sections_and_survives_reload() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(".rpi").join("config.local.toml");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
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

        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.contains("anthropic/claude-sonnet-4-5"));

        let parsed = ConfigFile::load(&path).unwrap();
        assert_eq!(parsed.version, SUPPORTED_CONFIG_VERSION);
        assert_eq!(parsed.permissions.rules.len(), 1);
        assert_eq!(parsed.permissions.rules[0].id, "allow-cargo-test");
    }

    #[test]
    fn workspace_trust_store_roundtrips_parent_inheritance_and_child_override() {
        let dir = TempDir::new().unwrap();
        let parent = TempDir::new().unwrap();
        let repo_a = parent.path().join("repo-a");
        let repo_b = parent.path().join("repo-b");
        fs::create_dir_all(&repo_a).unwrap();
        fs::create_dir_all(&repo_b).unwrap();

        let store = WorkspaceTrustStore::with_path(dir.path().join("trusted-workspaces.toml"));
        assert_eq!(store.decision_for(&repo_a), WorkspaceTrustDecision::Unknown);
        assert_eq!(store.trust_for(&repo_a), WorkspaceTrust::Untrusted);

        let trusted_root = store.trust_parent(&repo_a).unwrap();
        assert_eq!(trusted_root, fs::canonicalize(parent.path()).unwrap());
        assert_eq!(store.decision_for(&repo_a), WorkspaceTrustDecision::Trusted);
        assert_eq!(store.decision_for(&repo_b), WorkspaceTrustDecision::Trusted);

        store
            .set_trusted(&repo_b, WorkspaceTrust::Untrusted)
            .unwrap();
        assert_eq!(
            store.decision_for(&repo_b),
            WorkspaceTrustDecision::Untrusted
        );
        assert_eq!(store.trust_for(&repo_b), WorkspaceTrust::Untrusted);
        assert_eq!(store.decision_for(&repo_a), WorkspaceTrustDecision::Trusted);
    }

    #[test]
    fn summarize_project_config_collects_allows_relaxations_mcp_and_providers() {
        let dir = TempDir::new().unwrap();
        assert!(summarize_project_config(dir.path()).unwrap().is_none());

        fs::create_dir_all(dir.path().join(".rpi")).unwrap();
        fs::write(
            dir.path().join(".rpi").join("config.toml"),
            r#"
[providers.custom]
api = "openai-chat"
base_url = "https://example.test/v1"
models = ["demo"]

[permissions]
mode = "full_access"

[[permissions.rules]]
id = "allow-tests"
effect = "allow"
tool = "shell_exec"
command_prefix = [["cargo", "test"]]

[mcp_servers.docs]
command = "node"
args = ["docs.js"]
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
                .any(|m| m.contains("providers.custom"))
        );
        assert!(
            summary
                .mode_relaxations
                .iter()
                .any(|m| m.contains("mcp_servers.docs"))
        );
    }
}
