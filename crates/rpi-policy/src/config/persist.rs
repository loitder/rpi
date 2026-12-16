//! Atomic rule persistence, `.gitignore` hygiene checks, and Workspace Trust storage.

use crate::{
    config::{
        loader::read_and_parse_policy_file,
        schema::{
            DefaultsConfig, GovernanceConfig, PolicyFile, RuleConfig, SUPPORTED_POLICY_VERSION,
            SandboxConfig, SandboxModeName, StringOrVec,
        },
    },
    error::{PersistError, PolicyConfigError},
    model::{PermissionMode, PersistScope, PolicyDecision, RuleDraft, ServerTrust, WorkspaceTrust},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;
use uuid::Uuid;

/// Result of inspecting `.gitignore` for `.rpi/policy.local.toml` coverage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitignoreStatus {
    /// Local policy file is covered by a matching `.gitignore` rule.
    Ignored,
    /// A `.gitignore` file exists, but does not currently ignore `.rpi/policy.local.toml`.
    NotIgnored,
    /// Neither `<workspace>/.gitignore` nor `<workspace>/.rpi/.gitignore` exists.
    NoGitignore,
}

/// Summary of repository-shared policy grants presented during first-time Workspace Trust prompts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UntrustedPolicySummary {
    /// Path to `<workspace>/.rpi/policy.toml`.
    pub policy_path: PathBuf,
    /// Identifiers of `allow` rules declared in the repository-shared policy.
    pub allow_rules: Vec<String>,
    /// Descriptions of `[[hooks]]` entries declared in the repository-shared policy.
    pub hooks: Vec<String>,
    /// Descriptions of mode/sandbox/MCP relaxations declared in the repository-shared policy.
    pub mode_relaxations: Vec<String>,
}

impl UntrustedPolicySummary {
    /// Returns `true` when the repository policy defines any grant, hook, or relaxation
    /// that requires explicit Workspace Trust before taking effect.
    #[must_use]
    pub fn has_trust_gated_entries(&self) -> bool {
        !self.allow_rules.is_empty() || !self.hooks.is_empty() || !self.mode_relaxations.is_empty()
    }
}

/// Converts a [`RuleDraft`] into a validated [`RuleConfig`] ready for TOML serialization or compilation.
pub fn rule_config_from_draft(draft: &RuleDraft) -> Result<RuleConfig, PersistError> {
    let trimmed_id = draft.id.trim();
    let id = if trimmed_id.is_empty() {
        format!("rule-{}", Uuid::new_v4().simple())
    } else {
        trimmed_id.to_owned()
    };

    let has_tool = draft
        .tool
        .as_deref()
        .is_some_and(|tool| !tool.trim().is_empty());
    let has_mcp = draft.mcp_server.is_some() || draft.mcp_tool.is_some();
    if !has_tool && !has_mcp {
        return Err(PersistError::InvalidRule {
            rule_id: id,
            message: "rule draft must specify `tool` or `mcp_server`/`mcp_tool`".to_owned(),
        });
    }

    for prefix in &draft.command_prefix {
        if prefix.is_empty() || prefix.iter().any(|tok| tok.is_empty()) {
            return Err(PersistError::InvalidRule {
                rule_id: id,
                message: "command_prefix entries must be non-empty token arrays".to_owned(),
            });
        }
    }

    let path_glob = if draft.path_glob.is_empty() {
        None
    } else if draft.path_glob.len() == 1 {
        Some(StringOrVec::Single(draft.path_glob[0].clone()))
    } else {
        Some(StringOrVec::Many(draft.path_glob.clone()))
    };

    Ok(RuleConfig {
        id,
        effect: draft.effect,
        priority: 100,
        tool: draft.tool.clone().map(StringOrVec::Single),
        path_glob,
        command_prefix: draft.command_prefix.clone(),
        command_regex: None,
        external_directory: None,
        host_glob: None,
        mcp_server: draft.mcp_server.clone(),
        mcp_tool: draft.mcp_tool.clone().map(StringOrVec::Single),
        modes: Vec::new(),
        reason: draft.reason.clone(),
    })
}

/// Atomically appends or updates a [`RuleDraft`] inside a TOML policy file at `path`.
///
/// Parent directories are created automatically. Existing files are parsed and validated
/// against [`SUPPORTED_POLICY_VERSION`]; matching rule IDs are updated in place to guarantee
/// duplicate-free reloads. Writes go to a sibling temporary file, are flushed with
/// [`std::fs::File::sync_all`], and atomically renamed over `path`.
pub fn persist_rule(path: &Path, draft: &RuleDraft) -> Result<RuleConfig, PersistError> {
    let rule_cfg = rule_config_from_draft(draft)?;

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|source| PersistError::Io {
        path: parent.to_path_buf(),
        source,
    })?;

    let mut policy_file = if path.exists() {
        let raw = fs::read_to_string(path).map_err(|source| PersistError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let parsed: PolicyFile =
            toml::from_str(&raw).map_err(|source| PersistError::TomlParse {
                path: path.to_path_buf(),
                source,
            })?;
        if parsed.version != SUPPORTED_POLICY_VERSION {
            return Err(PersistError::UnsupportedVersion {
                path: path.to_path_buf(),
                found: parsed.version,
                expected: SUPPORTED_POLICY_VERSION,
            });
        }
        parsed
    } else {
        PolicyFile {
            version: SUPPORTED_POLICY_VERSION,
            defaults: DefaultsConfig::default(),
            sandbox: SandboxConfig::default(),
            governance: GovernanceConfig::default(),
            rules: Vec::new(),
            hooks: Vec::new(),
            mcp_servers: BTreeMap::new(),
        }
    };

    if let Some(existing) = policy_file.rules.iter_mut().find(|r| r.id == rule_cfg.id) {
        *existing = rule_cfg.clone();
    } else {
        policy_file.rules.push(rule_cfg.clone());
    }

    let serialized =
        toml::to_string_pretty(&policy_file).map_err(|source| PersistError::TomlSerialize {
            path: path.to_path_buf(),
            source,
        })?;

    atomic_write_string(path, &serialized)?;
    Ok(rule_cfg)
}

/// Resolves the target policy file path for `scope` and atomically persists `draft`.
///
/// - [`PersistScope::ProjectLocal`] writes to `<workspace_root>/.rpi/policy.local.toml`.
/// - [`PersistScope::UserGlobal`] writes to `<home_dir>/.rpi/policy.toml` (using `$HOME` when `home_dir` is `None`).
pub fn persist_rule_for_scope(
    workspace_root: &Path,
    home_dir: Option<&Path>,
    scope: PersistScope,
    draft: &RuleDraft,
) -> Result<PathBuf, PersistError> {
    let target_path = match scope {
        PersistScope::ProjectLocal => workspace_root.join(".rpi").join("policy.local.toml"),
        PersistScope::UserGlobal => {
            let owned_home = home_dir
                .map(Path::to_path_buf)
                .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
                .ok_or(PersistError::MissingHomeDir)?;
            owned_home.join(".rpi").join("policy.toml")
        }
    };
    persist_rule(&target_path, draft)?;
    Ok(target_path)
}

/// Checks whether `<workspace_root>/.rpi/policy.local.toml` is ignored by `.gitignore`.
#[must_use]
pub fn check_local_policy_gitignored(workspace_root: &Path) -> GitignoreStatus {
    let root_gitignore = workspace_root.join(".gitignore");
    let rpi_gitignore = workspace_root.join(".rpi").join(".gitignore");

    let has_root = root_gitignore.is_file();
    let has_rpi = rpi_gitignore.is_file();
    if !has_root && !has_rpi {
        return GitignoreStatus::NoGitignore;
    }

    let mut ignored = false;
    if has_root && let Ok(contents) = fs::read_to_string(&root_gitignore) {
        apply_gitignore_lines(&contents, false, &mut ignored);
    }
    if has_rpi && let Ok(contents) = fs::read_to_string(&rpi_gitignore) {
        apply_gitignore_lines(&contents, true, &mut ignored);
    }

    if ignored {
        GitignoreStatus::Ignored
    } else {
        GitignoreStatus::NotIgnored
    }
}

fn apply_gitignore_lines(contents: &str, inside_rpi_dir: bool, ignored: &mut bool) {
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (negated, pattern) = match line.strip_prefix('!') {
            Some(rest) => (true, rest.trim()),
            None => (false, line),
        };
        if pattern.is_empty() {
            continue;
        }
        let matches = if inside_rpi_dir {
            matches_local_policy_in_rpi_dir(pattern)
        } else {
            matches_local_policy_in_root(pattern)
        };
        if matches {
            *ignored = !negated;
        }
    }
}

fn matches_local_policy_in_root(pattern: &str) -> bool {
    let p = pattern.trim_start_matches("./");
    matches!(
        p,
        ".rpi"
            | ".rpi/"
            | ".rpi/*"
            | ".rpi/**"
            | "/.rpi"
            | "/.rpi/"
            | "/.rpi/*"
            | "/.rpi/**"
            | ".rpi/policy.local.toml"
            | "/.rpi/policy.local.toml"
            | ".rpi/*.local.toml"
            | "/.rpi/*.local.toml"
            | "**/.rpi/policy.local.toml"
            | "*.local.toml"
            | "**/*.local.toml"
            | "policy.local.toml"
            | "**/policy.local.toml"
    )
}

fn matches_local_policy_in_rpi_dir(pattern: &str) -> bool {
    let p = pattern.trim_start_matches("./");
    matches!(
        p,
        "policy.local.toml" | "/policy.local.toml" | "*.local.toml" | "/*.local.toml" | "*"
    )
}

/// On-disk TOML representation of trusted canonical workspace roots.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct TrustedWorkspacesFile {
    #[serde(default = "default_trust_version")]
    version: u32,
    #[serde(default)]
    trusted_roots: Vec<PathBuf>,
}

const fn default_trust_version() -> u32 {
    SUPPORTED_POLICY_VERSION
}

/// Persistent user-level store tracking explicitly trusted workspace directories.
///
/// Defaults to `~/.rpi/trusted-workspaces.toml`; use [`Self::with_path`] for deterministic tests.
#[derive(Debug, Clone)]
pub struct WorkspaceTrustStore {
    path: PathBuf,
}

impl WorkspaceTrustStore {
    /// Creates a store backed by `~/.rpi/trusted-workspaces.toml` using `$HOME`.
    pub fn new() -> Result<Self, PersistError> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or(PersistError::MissingHomeDir)?;
        Ok(Self::with_path(
            home.join(".rpi").join("trusted-workspaces.toml"),
        ))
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

    /// Returns [`WorkspaceTrust::Trusted`] if `workspace_root` is recorded in the store,
    /// or [`WorkspaceTrust::Untrusted`] otherwise (including when the store file does not exist).
    #[must_use]
    pub fn trust_for(&self, workspace_root: &Path) -> WorkspaceTrust {
        let canonical = canonicalize_best_effort(workspace_root);
        let Ok(file) = self.read_file() else {
            return WorkspaceTrust::Untrusted;
        };
        if file
            .trusted_roots
            .iter()
            .any(|stored| canonicalize_best_effort(stored) == canonical)
        {
            WorkspaceTrust::Trusted
        } else {
            WorkspaceTrust::Untrusted
        }
    }

    /// Atomically updates the trust decision for `workspace_root`.
    pub fn set_trusted(
        &self,
        workspace_root: &Path,
        trust: WorkspaceTrust,
    ) -> Result<(), PersistError> {
        let canonical = canonicalize_best_effort(workspace_root);
        let mut set: BTreeSet<PathBuf> = self
            .read_file()?
            .trusted_roots
            .into_iter()
            .map(|p| canonicalize_best_effort(&p))
            .collect();

        match trust {
            WorkspaceTrust::Trusted => {
                set.insert(canonical);
            }
            WorkspaceTrust::Untrusted => {
                set.remove(&canonical);
            }
        }

        let updated = TrustedWorkspacesFile {
            version: SUPPORTED_POLICY_VERSION,
            trusted_roots: set.into_iter().collect(),
        };
        let serialized =
            toml::to_string_pretty(&updated).map_err(|source| PersistError::TomlSerialize {
                path: self.path.clone(),
                source,
            })?;
        atomic_write_string(&self.path, &serialized)
    }

    /// Lists all currently trusted canonical workspace roots stored on disk.
    pub fn trusted_workspaces(&self) -> Result<Vec<PathBuf>, PersistError> {
        Ok(self.read_file()?.trusted_roots)
    }

    fn read_file(&self) -> Result<TrustedWorkspacesFile, PersistError> {
        if !self.path.exists() {
            return Ok(TrustedWorkspacesFile {
                version: SUPPORTED_POLICY_VERSION,
                trusted_roots: Vec::new(),
            });
        }
        let raw = fs::read_to_string(&self.path).map_err(|source| PersistError::Io {
            path: self.path.clone(),
            source,
        })?;
        let parsed: TrustedWorkspacesFile =
            toml::from_str(&raw).map_err(|source| PersistError::TomlParse {
                path: self.path.clone(),
                source,
            })?;
        if parsed.version != SUPPORTED_POLICY_VERSION {
            return Err(PersistError::UnsupportedVersion {
                path: self.path.clone(),
                found: parsed.version,
                expected: SUPPORTED_POLICY_VERSION,
            });
        }
        Ok(parsed)
    }
}

/// Inspects `<workspace_root>/.rpi/policy.toml` and summarizes all trust-gated declarations
/// (`allow` rules, hooks, mode/sandbox relaxations, and trusted MCP servers) for Workspace Trust UI.
///
/// Returns `Ok(None)` when no repository-shared policy file exists.
pub fn summarize_project_policy(
    workspace_root: &Path,
) -> Result<Option<UntrustedPolicySummary>, PolicyConfigError> {
    let policy_path = workspace_root.join(".rpi").join("policy.toml");
    if !policy_path.exists() {
        return Ok(None);
    }

    let parsed = read_and_parse_policy_file(&policy_path)?;

    let allow_rules: Vec<String> = parsed
        .rules
        .iter()
        .filter(|rule| rule.effect == PolicyDecision::Allow)
        .map(|rule| rule.id.clone())
        .collect();

    let hooks: Vec<String> = parsed
        .hooks
        .iter()
        .enumerate()
        .map(|(idx, hook)| {
            let id = hook.id.clone().unwrap_or_else(|| format!("hook[{idx}]"));
            if let Some(cmd) = &hook.command {
                format!("{id} ({}: {})", hook.event, cmd.join(" "))
            } else if let Some(url) = &hook.url {
                format!("{id} ({}: {url})", hook.event)
            } else {
                format!("{id} ({})", hook.event)
            }
        })
        .collect();

    let mut mode_relaxations = Vec::new();
    if let Some(mode) = parsed.defaults.permission_mode
        && mode.strictness_rank() < PermissionMode::Default.strictness_rank()
    {
        mode_relaxations.push(format!("defaults.permission_mode = \"{mode}\""));
    }
    if let Some(SandboxModeName::Unrestricted) = parsed.defaults.sandbox_mode {
        mode_relaxations.push("defaults.sandbox_mode = \"unrestricted\"".to_owned());
    }
    if parsed.sandbox.auto_allow_bash_if_sandboxed {
        mode_relaxations.push("sandbox.auto_allow_bash_if_sandboxed = true".to_owned());
    }
    if parsed.sandbox.workspace_write.is_some() {
        mode_relaxations.push("sandbox.workspace_write custom overrides".to_owned());
    }
    for (server_name, cfg) in &parsed.mcp_servers {
        if cfg.trust != ServerTrust::Untrusted {
            mode_relaxations.push(format!("mcp_servers.{server_name}.trust = {:?}", cfg.trust));
        }
    }

    Ok(Some(UntrustedPolicySummary {
        policy_path,
        allow_rules,
        hooks,
        mode_relaxations,
    }))
}

fn canonicalize_best_effort(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn atomic_write_string(path: &Path, contents: &str) -> Result<(), PersistError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|source| PersistError::Io {
        path: parent.to_path_buf(),
        source,
    })?;

    let mut tmp = NamedTempFile::new_in(parent).map_err(|source| PersistError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    tmp.write_all(contents.as_bytes())
        .map_err(|source| PersistError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    tmp.as_file()
        .sync_all()
        .map_err(|source| PersistError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    tmp.persist(path).map_err(|err| PersistError::Io {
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
    fn persist_rule_creates_deduplicates_and_survives_reload() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(".rpi").join("policy.local.toml");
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
        // Persisting the same ID again updates in place without creating duplicates.
        persist_rule(&path, &draft).unwrap();

        let parsed = read_and_parse_policy_file(&path).unwrap();
        assert_eq!(parsed.version, SUPPORTED_POLICY_VERSION);
        assert_eq!(parsed.rules.len(), 1);
        assert_eq!(parsed.rules[0].id, "allow-cargo-test");
    }

    #[test]
    fn gitignore_hygiene_detects_missing_ignored_and_unignored_states() {
        let dir = TempDir::new().unwrap();
        assert_eq!(
            check_local_policy_gitignored(dir.path()),
            GitignoreStatus::NoGitignore
        );

        fs::write(dir.path().join(".gitignore"), "target/\n").unwrap();
        assert_eq!(
            check_local_policy_gitignored(dir.path()),
            GitignoreStatus::NotIgnored
        );

        fs::write(
            dir.path().join(".gitignore"),
            "target/\n.rpi/policy.local.toml\n",
        )
        .unwrap();
        assert_eq!(
            check_local_policy_gitignored(dir.path()),
            GitignoreStatus::Ignored
        );
    }

    #[test]
    fn workspace_trust_store_roundtrips_and_revokes() {
        let dir = TempDir::new().unwrap();
        let ws = TempDir::new().unwrap();
        let store = WorkspaceTrustStore::with_path(dir.path().join("trusted-workspaces.toml"));

        assert_eq!(store.trust_for(ws.path()), WorkspaceTrust::Untrusted);
        store
            .set_trusted(ws.path(), WorkspaceTrust::Trusted)
            .unwrap();
        assert_eq!(store.trust_for(ws.path()), WorkspaceTrust::Trusted);

        store
            .set_trusted(ws.path(), WorkspaceTrust::Untrusted)
            .unwrap();
        assert_eq!(store.trust_for(ws.path()), WorkspaceTrust::Untrusted);
    }

    #[test]
    fn summarize_project_policy_collects_allows_hooks_and_relaxations() {
        let dir = TempDir::new().unwrap();
        assert!(summarize_project_policy(dir.path()).unwrap().is_none());

        fs::create_dir_all(dir.path().join(".rpi")).unwrap();
        fs::write(
            dir.path().join(".rpi").join("policy.toml"),
            r#"
version = 1

[defaults]
permission_mode = "accept_edits"

[[rules]]
id = "allow-tests"
effect = "allow"
tool = "shell_exec"
command_prefix = [["cargo", "test"]]

[[hooks]]
id = "audit-hook"
event = "pre_tool_use"
command = ["./hook.sh"]
"#,
        )
        .unwrap();

        let summary = summarize_project_policy(dir.path()).unwrap().unwrap();
        assert!(summary.has_trust_gated_entries());
        assert_eq!(summary.allow_rules, vec!["allow-tests"]);
        assert_eq!(summary.hooks.len(), 1);
        assert!(
            summary
                .mode_relaxations
                .iter()
                .any(|m| m.contains("accept_edits"))
        );
    }
}
