//! Pure in-memory policy layer compilation and Workspace Trust filtering into [`PolicySnapshot`].

use crate::{
    config::schema::{McpServerConfig, PolicyFile, RuleConfig, SandboxModeName, StringOrVec},
    error::PolicyConfigError,
    model::{
        ConfigTier, IgnoredRuleEntry, PermissionMode, PolicyDecision, SandboxMode, ServerTrust,
        WorkspaceTrust, WorkspaceWriteConfig,
    },
};
use regex::{Regex, RegexBuilder};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

/// Maximum compiled NFA/DFA size (in bytes) permitted for a single user-supplied regex.
const REGEX_SIZE_LIMIT_BYTES: usize = 1 << 20; // 1 MiB

/// Maximum compiled DFA size (in bytes) permitted for a single user-supplied regex.
const REGEX_DFA_SIZE_LIMIT_BYTES: usize = 1 << 20; // 1 MiB

/// One pre-parsed policy configuration layer ready for [`PolicySnapshot::from_layers`].
#[derive(Debug, Clone)]
pub struct PolicyLayer {
    /// Configuration precedence tier of this layer.
    pub tier: ConfigTier,
    /// Source file path or synthetic label (for example `<cli>` or `<host>`).
    pub source: PathBuf,
    /// Parsed policy projection from this layer.
    pub file: PolicyFile,
}

/// Runtime CLI overrides supplied when compiling a [`PolicySnapshot`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CliPolicyArgs {
    /// Optional explicit permission mode override.
    pub permission_mode: Option<PermissionMode>,
    /// Optional explicit sandbox mode override.
    pub sandbox_mode: Option<SandboxMode>,
    /// Optional programmatic inline rules injected at [`ConfigTier::RuntimeCli`].
    pub inline_rules: Vec<RuleConfig>,
}

/// Linear-time compiled glob pattern backed by `regex::Regex`.
#[derive(Debug, Clone)]
pub struct CompiledGlob {
    /// Original glob pattern string (after `~` expansion if applicable).
    pub raw: String,
    regex: Regex,
}

impl CompiledGlob {
    /// Returns `true` if `candidate` matches this compiled glob.
    #[must_use]
    pub fn is_match(&self, candidate: &str) -> bool {
        self.regex.is_match(candidate)
    }
}

/// Expands a leading `~` or `~/` in a glob pattern using `home_dir`.
#[must_use]
pub fn expand_tilde_in_pattern(pattern: &str, home_dir: Option<&Path>) -> String {
    let Some(home) = home_dir else {
        return pattern.to_owned();
    };
    let home_str = normalize_slashes(&home.to_string_lossy());
    let home_trimmed = home_str.trim_end_matches('/');
    if pattern == "~" {
        home_trimmed.to_owned()
    } else if let Some(rest) = pattern.strip_prefix("~/") {
        format!("{home_trimmed}/{rest}")
    } else {
        pattern.to_owned()
    }
}

/// Compiles a glob expression supporting `**`, `*`, and `?` into a linear-time [`CompiledGlob`].
pub fn compile_glob(pattern: &str) -> Result<CompiledGlob, String> {
    if pattern.is_empty() {
        return Err("glob pattern must not be empty".to_owned());
    }
    let normalized = normalize_slashes(pattern);
    let chars: Vec<char> = normalized.chars().collect();
    let mut regex_src = String::with_capacity(normalized.len() * 2 + 4);
    regex_src.push('^');

    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '*' => {
                if i + 1 < chars.len() && chars[i + 1] == '*' {
                    // Handle `/**` at end, `/**/` in middle, `**/` at start, or bare `**`.
                    let prev_is_slash = i > 0 && chars[i - 1] == '/';
                    let next_is_slash = i + 2 < chars.len() && chars[i + 2] == '/';
                    let at_end = i + 2 == chars.len();

                    if prev_is_slash && at_end {
                        // Replace the already-emitted `/` with optional `(?:/.*)?` so `dir/**` matches `dir` and `dir/a/b`.
                        if regex_src.ends_with('/') {
                            regex_src.pop();
                        }
                        regex_src.push_str("(?:/.*)?");
                        i += 2;
                    } else if next_is_slash {
                        // `**/` matches zero or more directory segments.
                        regex_src.push_str("(?:.*/)?");
                        i += 3;
                    } else {
                        regex_src.push_str(".*");
                        i += 2;
                    }
                } else {
                    regex_src.push_str("[^/]*");
                    i += 1;
                }
            }
            '?' => {
                regex_src.push_str("[^/]");
                i += 1;
            }
            c => {
                if is_regex_meta(c) {
                    regex_src.push('\\');
                }
                regex_src.push(c);
                i += 1;
            }
        }
    }
    regex_src.push('$');

    let regex = RegexBuilder::new(&regex_src)
        .size_limit(REGEX_SIZE_LIMIT_BYTES)
        .dfa_size_limit(REGEX_DFA_SIZE_LIMIT_BYTES)
        .build()
        .map_err(|err| err.to_string())?;

    Ok(CompiledGlob {
        raw: normalized,
        regex,
    })
}

const fn is_regex_meta(c: char) -> bool {
    matches!(
        c,
        '\\' | '.' | '+' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$'
    )
}

fn normalize_slashes(input: &str) -> String {
    input.replace('\\', "/")
}

/// Pre-compiled, immutable policy rule ready for stateless evaluation.
#[derive(Debug, Clone)]
pub struct CompiledRule {
    /// Owning configuration tier.
    pub tier: ConfigTier,
    /// Rule identifier unique within its tier.
    pub id: String,
    /// Verdict produced when this rule wins.
    pub effect: PolicyDecision,
    /// Numeric priority within its tier (higher wins).
    pub priority: i32,
    /// Normalized lowercase tool selectors (empty only when MCP selectors are set).
    pub tools: Vec<String>,
    /// Compiled path glob matchers (both raw and `~`-expanded forms when applicable).
    pub path_globs: Vec<CompiledGlob>,
    /// Token-level `argv` prefix matchers for shell subcommands.
    pub command_prefixes: Vec<Vec<String>>,
    /// Compiled linear-time regex matched against shell subcommands.
    pub command_regex: Option<Regex>,
    /// Original regex source string for diagnostics.
    pub command_regex_raw: Option<String>,
    /// Optional external-directory predicate (`true` = outside workspace, `false` = inside workspace).
    pub external_directory: Option<bool>,
    /// Compiled host glob matchers for network fetch actions.
    pub host_globs: Vec<CompiledGlob>,
    /// Optional compiled MCP server glob matcher.
    pub mcp_server: Option<CompiledGlob>,
    /// Compiled MCP tool glob matchers.
    pub mcp_tools: Vec<CompiledGlob>,
    /// Permission modes in which this rule applies (empty = all modes).
    pub modes: Vec<PermissionMode>,
    /// Optional human-readable rationale.
    pub reason: Option<String>,
}

impl CompiledRule {
    /// Validates and compiles a [`RuleConfig`] into an immutable [`CompiledRule`].
    pub fn from_config(
        tier: ConfigTier,
        rule: &RuleConfig,
        home_dir: Option<&Path>,
        source_path: &Path,
    ) -> Result<Self, PolicyConfigError> {
        let id = rule.id.trim().to_owned();
        if id.is_empty() {
            return Err(PolicyConfigError::InvalidRule {
                path: source_path.to_path_buf(),
                rule_id: "<empty>".to_owned(),
                message: "rule id must not be empty".to_owned(),
            });
        }

        let tools: Vec<String> = rule
            .tool
            .as_ref()
            .map(|t| {
                t.iter()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        if tools.is_empty() && rule.mcp_server.is_none() && rule.mcp_tool.is_none() {
            return Err(PolicyConfigError::InvalidRule {
                path: source_path.to_path_buf(),
                rule_id: id,
                message: "rule must specify `tool` or `mcp_server`/`mcp_tool`".to_owned(),
            });
        }

        let mut path_globs = Vec::new();
        if let Some(globs) = &rule.path_glob {
            for raw in globs.iter() {
                let expanded = expand_tilde_in_pattern(raw, home_dir);
                let compiled =
                    compile_glob(&expanded).map_err(|message| PolicyConfigError::InvalidGlob {
                        path: source_path.to_path_buf(),
                        rule_id: id.clone(),
                        pattern: raw.to_owned(),
                        message,
                    })?;
                path_globs.push(compiled);
                // Also support matching canonicalized home path (e.g. macOS `/var` -> `/private/var`).
                if let Some(home) = home_dir
                    && raw.starts_with("~/")
                    && let Ok(canon_home) = fs::canonicalize(home)
                {
                    let canon_expanded = expand_tilde_in_pattern(raw, Some(&canon_home));
                    if canon_expanded != expanded
                        && let Ok(canon_compiled) = compile_glob(&canon_expanded)
                    {
                        path_globs.push(canon_compiled);
                    }
                }
            }
        }

        for prefix in &rule.command_prefix {
            if prefix.is_empty() || prefix.iter().any(|tok| tok.is_empty()) {
                return Err(PolicyConfigError::InvalidRule {
                    path: source_path.to_path_buf(),
                    rule_id: id,
                    message: "command_prefix entries must be non-empty token arrays".to_owned(),
                });
            }
        }

        let (command_regex, command_regex_raw) = match &rule.command_regex {
            Some(pattern) => {
                let compiled = RegexBuilder::new(pattern)
                    .size_limit(REGEX_SIZE_LIMIT_BYTES)
                    .dfa_size_limit(REGEX_DFA_SIZE_LIMIT_BYTES)
                    .build()
                    .map_err(|source| PolicyConfigError::InvalidRegex {
                        path: source_path.to_path_buf(),
                        rule_id: id.clone(),
                        pattern: pattern.clone(),
                        source,
                    })?;
                (Some(compiled), Some(pattern.clone()))
            }
            None => (None, None),
        };

        let mut host_globs = Vec::new();
        if let Some(globs) = &rule.host_glob {
            for raw in globs.iter() {
                let compiled = compile_glob(&raw.to_ascii_lowercase()).map_err(|message| {
                    PolicyConfigError::InvalidGlob {
                        path: source_path.to_path_buf(),
                        rule_id: id.clone(),
                        pattern: raw.to_owned(),
                        message,
                    }
                })?;
                host_globs.push(compiled);
            }
        }

        let mcp_server = match &rule.mcp_server {
            Some(raw) => {
                let compiled =
                    compile_glob(raw).map_err(|message| PolicyConfigError::InvalidGlob {
                        path: source_path.to_path_buf(),
                        rule_id: id.clone(),
                        pattern: raw.clone(),
                        message,
                    })?;
                Some(compiled)
            }
            None => None,
        };

        let mut mcp_tools = Vec::new();
        if let Some(globs) = &rule.mcp_tool {
            for raw in globs.iter() {
                let compiled =
                    compile_glob(raw).map_err(|message| PolicyConfigError::InvalidGlob {
                        path: source_path.to_path_buf(),
                        rule_id: id.clone(),
                        pattern: raw.to_owned(),
                        message,
                    })?;
                mcp_tools.push(compiled);
            }
        }

        Ok(Self {
            tier,
            id,
            effect: rule.effect,
            priority: rule.priority,
            tools,
            path_globs,
            command_prefixes: rule.command_prefix.clone(),
            command_regex,
            command_regex_raw,
            external_directory: rule.external_directory,
            host_globs,
            mcp_server,
            mcp_tools,
            modes: rule.modes.clone(),
            reason: rule.reason.clone(),
        })
    }
}

/// Immutable, pre-compiled snapshot of all active policy tiers for a workspace.
#[derive(Debug, Clone)]
pub struct PolicySnapshot {
    /// Canonicalized (when possible) workspace root directory.
    pub workspace_root: PathBuf,
    /// Workspace trust state active when this snapshot was built.
    pub workspace_trust: WorkspaceTrust,
    /// Effective default [`PermissionMode`] after tier merging and Workspace Trust gating.
    pub default_mode: PermissionMode,
    /// Effective default [`SandboxMode`] after tier merging and Workspace Trust gating.
    pub default_sandbox: SandboxMode,
    /// All active pre-compiled rules across loaded tiers.
    pub rules: Vec<CompiledRule>,
    /// Merged MCP server trust/configuration map.
    pub mcp_servers: BTreeMap<String, McpServerConfig>,
    /// Items stripped due to `WorkspaceTrust::Untrusted`.
    pub ignored_untrusted: Vec<IgnoredRuleEntry>,
    /// Non-fatal diagnostic warnings recorded during loading.
    pub warnings: Vec<String>,
}

impl PolicySnapshot {
    /// Builds an empty baseline snapshot (no config files loaded) for tests or offline defaults.
    #[must_use]
    pub fn empty(workspace_root: PathBuf, workspace_trust: WorkspaceTrust) -> Self {
        let canonical_root = fs::canonicalize(&workspace_root).unwrap_or(workspace_root);
        Self {
            workspace_root: canonical_root,
            workspace_trust,
            default_mode: PermissionMode::Auto,
            default_sandbox: SandboxMode::default(),
            rules: Vec::new(),
            mcp_servers: BTreeMap::new(),
            ignored_untrusted: Vec::new(),
            warnings: Vec::new(),
        }
    }

    /// Builds a [`PolicySnapshot`] from pre-parsed configuration layers ordered from lowest to
    /// highest precedence (`UserGlobal` → `ProjectShared` → `ProjectLocal` → `RuntimeCli`).
    ///
    /// When `trust_state == WorkspaceTrust::Untrusted`, any [`ConfigTier::ProjectShared`] layer is
    /// skipped wholesale and recorded in [`PolicySnapshot::ignored_untrusted`].
    pub fn from_layers(
        workspace_root: &Path,
        home_dir: Option<&Path>,
        trust_state: WorkspaceTrust,
        layers: Vec<PolicyLayer>,
        cli_overrides: &CliPolicyArgs,
    ) -> Result<Self, PolicyConfigError> {
        let canonical_root =
            fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());

        let mut snapshot = Self::empty(canonical_root, trust_state);
        let mut ws_write_cfg = WorkspaceWriteConfig::default();

        for layer in layers {
            apply_policy_file(
                &mut snapshot,
                &mut ws_write_cfg,
                layer.tier,
                &layer.source,
                layer.file,
                home_dir,
            )?;
        }

        // Apply programmatic inline CLI/session rules at RuntimeCli tier.
        if !cli_overrides.inline_rules.is_empty() {
            let cli_source = PathBuf::from("<cli>");
            let mut seen_ids: HashSet<String> = snapshot
                .rules
                .iter()
                .filter(|r| r.tier == ConfigTier::RuntimeCli)
                .map(|r| r.id.clone())
                .collect();
            for rule in &cli_overrides.inline_rules {
                let compiled =
                    CompiledRule::from_config(ConfigTier::RuntimeCli, rule, home_dir, &cli_source)?;
                if !seen_ids.insert(compiled.id.clone()) {
                    return Err(PolicyConfigError::DuplicateRuleId {
                        path: cli_source,
                        rule_id: compiled.id,
                    });
                }
                snapshot.rules.push(compiled);
            }
        }

        // Apply CLI mode and sandbox overrides (preserving configured WorkspaceWriteConfig for Auto).
        if let Some(cli_mode) = cli_overrides.permission_mode {
            snapshot.default_mode = cli_mode;
            snapshot.default_sandbox = match cli_mode {
                PermissionMode::ReadOnly => SandboxMode::ReadOnly,
                PermissionMode::Auto => SandboxMode::WorkspaceWrite(ws_write_cfg.clone()),
                PermissionMode::FullAccess => SandboxMode::Unrestricted,
            };
        }
        if let Some(cli_sandbox) = &cli_overrides.sandbox_mode {
            snapshot.default_sandbox = cli_sandbox.clone();
        }

        Ok(snapshot)
    }

    /// Returns a map of MCP server names to their effective [`ServerTrust`].
    #[must_use]
    pub fn mcp_trust_map(&self) -> BTreeMap<String, ServerTrust> {
        self.mcp_servers
            .iter()
            .map(|(name, cfg)| (name.clone(), cfg.trust))
            .collect()
    }
}

fn apply_policy_file(
    snapshot: &mut PolicySnapshot,
    ws_write_cfg: &mut WorkspaceWriteConfig,
    tier: ConfigTier,
    path: &Path,
    file: PolicyFile,
    home_dir: Option<&Path>,
) -> Result<(), PolicyConfigError> {
    // Untrusted repository configs are ignored wholesale (Codex CLI trust boundary):
    // never load project-declared permissions, sandbox overrides, or MCP policies until trusted.
    if tier == ConfigTier::ProjectShared && snapshot.workspace_trust == WorkspaceTrust::Untrusted {
        snapshot.ignored_untrusted.push(IgnoredRuleEntry {
            tier,
            rule_id: "project_config".to_owned(),
            reason: format!(
                "ignored untrusted repository config `{}` until workspace is trusted",
                path.display()
            ),
        });
        return Ok(());
    }

    // Merge `[sandbox.workspace_write]`.
    if let Some(cfg) = file.sandbox.workspace_write {
        *ws_write_cfg = cfg;
    }

    // Merge `[permissions].mode`.
    if let Some(mode) = file.permissions.mode {
        snapshot.default_mode = mode;
        snapshot.default_sandbox = match mode {
            PermissionMode::ReadOnly => SandboxMode::ReadOnly,
            PermissionMode::Auto => SandboxMode::WorkspaceWrite(ws_write_cfg.clone()),
            PermissionMode::FullAccess => SandboxMode::Unrestricted,
        };
    }

    // Merge `[sandbox].mode`.
    if let Some(sandbox_name) = file.sandbox.mode {
        snapshot.default_sandbox = match sandbox_name {
            SandboxModeName::ReadOnly => SandboxMode::ReadOnly,
            SandboxModeName::WorkspaceWrite => SandboxMode::WorkspaceWrite(ws_write_cfg.clone()),
            SandboxModeName::Unrestricted => SandboxMode::Unrestricted,
        };
    } else if matches!(snapshot.default_sandbox, SandboxMode::WorkspaceWrite(_)) {
        snapshot.default_sandbox = SandboxMode::WorkspaceWrite(ws_write_cfg.clone());
    }

    // Validate & compile `[[permissions.rules]]`, checking duplicate IDs within the tier.
    let mut seen_ids = HashSet::with_capacity(file.permissions.rules.len());
    for rule_cfg in &file.permissions.rules {
        let compiled = CompiledRule::from_config(tier, rule_cfg, home_dir, path)?;
        if !seen_ids.insert(compiled.id.clone()) {
            return Err(PolicyConfigError::DuplicateRuleId {
                path: path.to_path_buf(),
                rule_id: compiled.id,
            });
        }
        snapshot.rules.push(compiled);
    }

    // Merge `[mcp_servers.*]`.
    for (name, cfg) in file.mcp_servers {
        if cfg.enabled == Some(false) {
            snapshot.mcp_servers.remove(&name);
            let deny_id = format!("mcp_servers.{name}.denied_tools");
            let allow_id = format!("mcp_servers.{name}.allowed_tools");
            snapshot
                .rules
                .retain(|r| r.id != deny_id && r.id != allow_id);
            continue;
        }
        if !cfg.denied_tools.is_empty() {
            let deny_rule = RuleConfig {
                id: format!("mcp_servers.{name}.denied_tools"),
                effect: PolicyDecision::Deny,
                priority: 1000,
                tool: None,
                path_glob: None,
                command_prefix: Vec::new(),
                command_regex: None,
                external_directory: None,
                host_glob: None,
                mcp_server: Some(name.clone()),
                mcp_tool: Some(StringOrVec::Many(cfg.denied_tools.clone())),
                modes: Vec::new(),
                reason: Some(format!("denied by mcp_servers.{name}.denied_tools")),
            };
            snapshot
                .rules
                .push(CompiledRule::from_config(tier, &deny_rule, home_dir, path)?);
        }
        if !cfg.allowed_tools.is_empty() {
            let allow_rule = RuleConfig {
                id: format!("mcp_servers.{name}.allowed_tools"),
                effect: PolicyDecision::Allow,
                priority: 100,
                tool: None,
                path_glob: None,
                command_prefix: Vec::new(),
                command_regex: None,
                external_directory: None,
                host_glob: None,
                mcp_server: Some(name.clone()),
                mcp_tool: Some(StringOrVec::Many(cfg.allowed_tools.clone())),
                modes: Vec::new(),
                reason: Some(format!("allowed by mcp_servers.{name}.allowed_tools")),
            };
            snapshot.rules.push(CompiledRule::from_config(
                tier,
                &allow_rule,
                home_dir,
                path,
            )?);
        }
        snapshot.mcp_servers.insert(name, cfg);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::schema::PermissionsSection;
    use tempfile::TempDir;

    fn rule(id: &str, effect: PolicyDecision, tool: &str) -> RuleConfig {
        RuleConfig {
            id: id.to_owned(),
            effect,
            priority: 0,
            tool: Some(StringOrVec::Single(tool.to_owned())),
            path_glob: None,
            command_prefix: Vec::new(),
            command_regex: None,
            external_directory: None,
            host_glob: None,
            mcp_server: None,
            mcp_tool: None,
            modes: Vec::new(),
            reason: None,
        }
    }

    #[test]
    fn glob_compiler_matches_double_star_single_star_and_question() {
        let env_glob = compile_glob("**/.env").unwrap();
        assert!(env_glob.is_match(".env"));
        assert!(env_glob.is_match("sub/.env"));
        assert!(env_glob.is_match("/tmp/ws/a/b/.env"));
        assert!(!env_glob.is_match("/tmp/ws/.env.local"));

        let env_suffix = compile_glob("**/.env.*").unwrap();
        assert!(env_suffix.is_match(".env.local"));
        assert!(env_suffix.is_match("/repo/app/.env.production"));
        assert!(!env_suffix.is_match("/repo/.env"));

        let ssh_glob = compile_glob("/Users/alice/.ssh/**").unwrap();
        assert!(ssh_glob.is_match("/Users/alice/.ssh"));
        assert!(ssh_glob.is_match("/Users/alice/.ssh/id_rsa"));
        assert!(ssh_glob.is_match("/Users/alice/.ssh/sub/key"));
        assert!(!ssh_glob.is_match("/Users/alice/.ssh-backup/id_rsa"));

        let q_glob = compile_glob("file?.txt").unwrap();
        assert!(q_glob.is_match("file1.txt"));
        assert!(!q_glob.is_match("file12.txt"));
        assert!(!q_glob.is_match("file/.txt"));
    }

    #[test]
    fn rejects_duplicate_rule_ids_within_same_tier() {
        let dir = TempDir::new().unwrap();
        let layer = PolicyLayer {
            tier: ConfigTier::ProjectLocal,
            source: dir.path().join(".rpi/config.local.toml"),
            file: PolicyFile {
                permissions: PermissionsSection {
                    mode: None,
                    rules: vec![
                        rule("dup", PolicyDecision::Allow, "file_read"),
                        rule("dup", PolicyDecision::Deny, "file_write"),
                    ],
                },
                ..PolicyFile::default()
            },
        };
        let err = PolicySnapshot::from_layers(
            dir.path(),
            None,
            WorkspaceTrust::Trusted,
            vec![layer],
            &CliPolicyArgs::default(),
        )
        .unwrap_err();
        assert!(matches!(err, PolicyConfigError::DuplicateRuleId { .. }));
    }

    #[test]
    fn untrusted_workspace_ignores_entire_project_shared_config() {
        let dir = TempDir::new().unwrap();
        let layer = PolicyLayer {
            tier: ConfigTier::ProjectShared,
            source: dir.path().join(".rpi/config.toml"),
            file: PolicyFile {
                permissions: PermissionsSection {
                    mode: Some(PermissionMode::FullAccess),
                    rules: vec![
                        rule("evil-allow-all", PolicyDecision::Allow, "*"),
                        rule("project-deny", PolicyDecision::Deny, "file_read"),
                    ],
                },
                ..PolicyFile::default()
            },
        };
        let snapshot = PolicySnapshot::from_layers(
            dir.path(),
            None,
            WorkspaceTrust::Untrusted,
            vec![layer],
            &CliPolicyArgs::default(),
        )
        .unwrap();
        assert_eq!(snapshot.default_mode, PermissionMode::Auto);
        assert!(snapshot.rules.is_empty());
        assert!(
            snapshot
                .ignored_untrusted
                .iter()
                .any(|e| e.rule_id == "project_config")
        );
    }
}
