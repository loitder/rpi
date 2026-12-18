//! Multi-layer `config.toml` discovery, loading, trust-gating, and runtime [`WorkspaceConfig`].

use crate::{
    error::ConfigError,
    persist::{
        UntrustedPolicySummary, WorkspaceTrustStore, persist_rule_for_scope, summarize_config_file,
        summarize_project_config,
    },
    schema::{
        ConfigFile, DEFAULT_LISTEN_ADDR, DEFAULT_MAX_TOKENS, RedactedConfigView, RedactedMcpView,
        RedactedProviderView, merge_config_file,
    },
};
use rpi_policy::{
    CliPolicyArgs, ConfigTier, PersistScope, PolicyFile, PolicyLayer, PolicySnapshot, RuleDraft,
    ServerTrust, WorkspaceTrust,
};
use rpi_protocol::WorkspaceTrustActionDto;
use std::path::{Path, PathBuf};

/// Resolves the current user's `$HOME` directory.
#[must_use]
pub fn resolve_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Resolves the canonical `rpi` user home directory (`$RPI_HOME`, defaulting to `$HOME/.rpi`).
#[must_use]
pub fn resolve_rpi_home() -> Option<PathBuf> {
    resolve_rpi_home_with(|key| std::env::var_os(key).map(PathBuf::from))
}

fn resolve_rpi_home_with(env: impl Fn(&str) -> Option<PathBuf>) -> Option<PathBuf> {
    if let Some(rpi_home) = env("RPI_HOME").filter(|p| !p.as_os_str().is_empty()) {
        return Some(rpi_home);
    }
    env("HOME")
        .filter(|p| !p.as_os_str().is_empty())
        .map(|h| h.join(".rpi"))
}

/// Discovered filesystem locations for the 3-layer `config.toml` hierarchy, trust store, and global resources.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigPaths {
    /// Current user's `$HOME` directory.
    pub home_dir: Option<PathBuf>,
    /// Canonical `rpi` home directory (`$RPI_HOME` or `$HOME/.rpi`).
    pub rpi_home: Option<PathBuf>,
    /// Per-user global configuration (`<rpi_home>/config.toml`).
    pub user_global: Option<PathBuf>,
    /// Explicit `--config <PATH>` or `$RPI_CONFIG` host override.
    pub explicit: Option<PathBuf>,
    /// Repository-shared configuration (`<cwd>/.rpi/config.toml`, gated by [`WorkspaceTrust`]).
    pub project_shared: Option<PathBuf>,
    /// Per-developer local workspace overrides (`<cwd>/.rpi/config.local.toml`, gitignored).
    pub project_local: Option<PathBuf>,
    /// Persistent workspace trust store (`<rpi_home>/trusted-workspaces.toml`).
    pub trust_store: Option<PathBuf>,
}

impl ConfigPaths {
    /// Discovers standard configuration paths using `--config`, `$RPI_CONFIG`, `$RPI_HOME`, `$HOME`,
    /// and `cwd`.
    #[must_use]
    pub fn discover(explicit: Option<&Path>, cwd: &Path) -> Self {
        let explicit_path = explicit.map(Path::to_path_buf).or_else(|| {
            std::env::var("RPI_CONFIG")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .map(PathBuf::from)
        });
        let home_dir = resolve_home_dir();
        let rpi_home = resolve_rpi_home();
        let user_global = rpi_home.as_ref().map(|home| home.join("config.toml"));
        let trust_store = rpi_home
            .as_ref()
            .map(|home| home.join("trusted-workspaces.toml"));
        Self {
            home_dir,
            rpi_home,
            user_global,
            explicit: explicit_path,
            project_shared: Some(cwd.join(".rpi").join("config.toml")),
            project_local: Some(cwd.join(".rpi").join("config.local.toml")),
            trust_store,
        }
    }

    /// Returns global baseline instruction file paths (`$RPI_HOME/AGENTS.md`) ordered lowest-to-highest.
    #[must_use]
    pub fn global_instruction_files(&self) -> Vec<PathBuf> {
        self.rpi_home
            .as_ref()
            .map(|dir| vec![dir.join("AGENTS.md")])
            .unwrap_or_default()
    }

    /// Returns global baseline skill directories (`~/.agents/skills`, `$RPI_HOME/skills`)
    /// ordered lowest-to-highest precedence before workspace ancestors.
    #[must_use]
    pub fn global_skill_directories(&self) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        if let Some(home) = &self.home_dir {
            dirs.push(home.join(".agents").join("skills"));
        }
        if let Some(rpi_home) = &self.rpi_home {
            dirs.push(rpi_home.join("skills"));
        }
        dirs
    }
}

/// Result of discovering, trust-gating, and merging all `config.toml` layers for a workspace.
#[derive(Debug, Clone)]
pub struct LoadedConfig {
    /// Merged configuration across all active layers (`${ENV_VAR}` placeholders left unexpanded).
    pub merged: ConfigFile,
    /// Files that existed and were merged, ordered lowest-to-highest precedence.
    pub loaded_files: Vec<PathBuf>,
    /// Repository-shared config files skipped because `workspace_trust == Untrusted`.
    pub skipped_untrusted: Vec<PathBuf>,
    /// Host-level policy layers (`UserGlobal` + optional `--config`) reused across sessions.
    pub host_policy_layers: Vec<PolicyLayer>,
    /// Pre-compiled multi-tier policy snapshot covering all loaded layers.
    pub policy_snapshot: PolicySnapshot,
    /// Workspace trust state active during loading.
    pub workspace_trust: WorkspaceTrust,
    /// User `$HOME` directory resolved for `~/` expansion in compiled rules.
    pub home_dir: Option<PathBuf>,
    /// Canonical `$RPI_HOME` directory resolved for global rule persistence.
    pub rpi_home: Option<PathBuf>,
    /// Workspace trust store file path resolved at discovery time.
    pub trust_store_path: Option<PathBuf>,
    /// Global instruction files (`$RPI_HOME/AGENTS.md`) to prepend before workspace ancestors.
    pub global_instruction_files: Vec<PathBuf>,
    /// Global skill directories (`~/.agents/skills`, `$RPI_HOME/skills`) to prepend before workspace ancestors.
    pub global_skill_directories: Vec<PathBuf>,
}

impl LoadedConfig {
    /// Discovers standard config layers for `cwd` and loads them with `trust` and `cli_policy`.
    ///
    /// # Errors
    /// Returns [`ConfigError`] on read, parse, version mismatch, disallowed `[server]` section,
    /// or policy compilation errors.
    pub fn discover_and_load(
        explicit: Option<&Path>,
        cwd: &Path,
        trust: WorkspaceTrust,
        cli_policy: &CliPolicyArgs,
    ) -> Result<Self, ConfigError> {
        let paths = ConfigPaths::discover(explicit, cwd);
        Self::load(&paths, cwd, trust, cli_policy)
    }

    /// Loads and merges the explicit [`ConfigPaths`] for `cwd` under `trust`.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if an explicitly supplied `--config` file is missing, if any
    /// existing file fails parsing/validation, or if a project config declares `[server]`.
    pub fn load(
        paths: &ConfigPaths,
        cwd: &Path,
        trust: WorkspaceTrust,
        cli_policy: &CliPolicyArgs,
    ) -> Result<Self, ConfigError> {
        let mut merged = ConfigFile::default();
        let mut loaded_files = Vec::new();
        let mut skipped_untrusted = Vec::new();
        let mut host_policy_layers = Vec::new();
        let mut all_policy_layers = Vec::new();

        // 1. UserGlobal (`$RPI_HOME/config.toml`)
        if let Some(path) = paths.user_global.as_deref()
            && path.exists()
        {
            let file = ConfigFile::load(path)?;
            let policy_layer = PolicyLayer {
                tier: ConfigTier::UserGlobal,
                source: path.to_path_buf(),
                file: file.to_policy_file(),
            };
            merge_config_file(&mut merged, file);
            loaded_files.push(path.to_path_buf());
            host_policy_layers.push(policy_layer.clone());
            all_policy_layers.push(policy_layer);
        }

        // 2. Explicit `--config` / `$RPI_CONFIG` (must exist when explicitly provided)
        if let Some(path) = paths.explicit.as_deref() {
            let file = ConfigFile::load(path)?;
            let policy_layer = PolicyLayer {
                tier: ConfigTier::RuntimeCli,
                source: path.to_path_buf(),
                file: file.to_policy_file(),
            };
            merge_config_file(&mut merged, file);
            loaded_files.push(path.to_path_buf());
            host_policy_layers.push(policy_layer.clone());
            all_policy_layers.push(policy_layer);
        }

        // 3. ProjectShared (`<cwd>/.rpi/config.toml`) — skipped wholesale when Untrusted.
        if let Some(path) = paths.project_shared.as_deref()
            && path.exists()
        {
            if trust == WorkspaceTrust::Untrusted {
                skipped_untrusted.push(path.to_path_buf());
                // Record a placeholder ProjectShared layer so `PolicySnapshot::from_layers`
                // surfaces the ignored untrusted entry in diagnostics and TUI status badges.
                all_policy_layers.push(PolicyLayer {
                    tier: ConfigTier::ProjectShared,
                    source: path.to_path_buf(),
                    file: PolicyFile::default(),
                });
            } else {
                let file = ConfigFile::load(path)?;
                if file.server.is_some() {
                    return Err(ConfigError::DisallowedServerSection {
                        path: path.to_path_buf(),
                    });
                }
                let policy_layer = PolicyLayer {
                    tier: ConfigTier::ProjectShared,
                    source: path.to_path_buf(),
                    file: file.to_policy_file(),
                };
                merge_config_file(&mut merged, file);
                loaded_files.push(path.to_path_buf());
                all_policy_layers.push(policy_layer);
            }
        }

        // 4. ProjectLocal (`<cwd>/.rpi/config.local.toml`)
        if let Some(path) = paths.project_local.as_deref()
            && path.exists()
        {
            let file = ConfigFile::load(path)?;
            if file.server.is_some() {
                return Err(ConfigError::DisallowedServerSection {
                    path: path.to_path_buf(),
                });
            }
            let policy_layer = PolicyLayer {
                tier: ConfigTier::ProjectLocal,
                source: path.to_path_buf(),
                file: file.to_policy_file(),
            };
            merge_config_file(&mut merged, file);
            loaded_files.push(path.to_path_buf());
            all_policy_layers.push(policy_layer);
        }

        let policy_snapshot = PolicySnapshot::from_layers(
            cwd,
            paths.home_dir.as_deref(),
            trust,
            all_policy_layers,
            cli_policy,
        )?;

        Ok(Self {
            merged,
            loaded_files,
            skipped_untrusted,
            host_policy_layers,
            policy_snapshot,
            workspace_trust: trust,
            home_dir: paths.home_dir.clone(),
            rpi_home: paths.rpi_home.clone(),
            trust_store_path: paths.trust_store.clone(),
            global_instruction_files: paths.global_instruction_files(),
            global_skill_directories: paths.global_skill_directories(),
        })
    }

    /// Returns a secret-free diagnostic summary suitable for `rpi config` output.
    #[must_use]
    pub fn redacted_view(&self) -> RedactedConfigView {
        let providers = self
            .merged
            .providers
            .iter()
            .map(|(name, cfg)| {
                (
                    name.clone(),
                    RedactedProviderView {
                        api: cfg.api,
                        base_url: cfg.base_url.clone(),
                        has_api_key: cfg.api_key.as_ref().is_some_and(|k| !k.is_empty()),
                        models: cfg.models.clone(),
                        max_tokens: cfg.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
                        header_names: cfg.headers.keys().cloned().collect(),
                    },
                )
            })
            .collect();

        let mcp_servers = self
            .merged
            .mcp_servers
            .iter()
            .map(|(name, cfg)| {
                (
                    name.clone(),
                    RedactedMcpView {
                        enabled: cfg.enabled.unwrap_or(true),
                        command: cfg.command.clone(),
                        args_count: cfg.args.as_ref().map_or(0, Vec::len),
                        trust: cfg.trust.unwrap_or(ServerTrust::Untrusted),
                        env_keys: cfg.env.keys().cloned().collect(),
                    },
                )
            })
            .collect();

        let server = self.merged.server.as_ref();
        RedactedConfigView {
            loaded_files: self
                .loaded_files
                .iter()
                .map(|p| p.display().to_string())
                .collect(),
            skipped_untrusted: self
                .skipped_untrusted
                .iter()
                .map(|p| p.display().to_string())
                .collect(),
            workspace_trust: match self.workspace_trust {
                WorkspaceTrust::Trusted => "trusted".into(),
                WorkspaceTrust::Untrusted => "untrusted".into(),
            },
            default_model: self.merged.model.clone(),
            reasoning: self.merged.reasoning,
            providers,
            permission_mode: self.policy_snapshot.default_mode.to_string(),
            sandbox_mode: self.policy_snapshot.default_sandbox.to_string(),
            rule_count: self.policy_snapshot.rules.len(),
            mcp_servers,
            server_listen: server
                .and_then(|s| s.listen.clone())
                .unwrap_or_else(|| DEFAULT_LISTEN_ADDR.to_owned()),
            server_token_configured: server.and_then(|s| s.token.as_ref()).is_some(),
            allow_full_access: server.and_then(|s| s.allow_full_access).unwrap_or(false),
            session_dir: self
                .resolve_session_dir(None)
                .map(|p| p.display().to_string()),
        }
    }

    /// Returns the default global session log directory (`$RPI_HOME/sessions`), if `$RPI_HOME`
    /// (or `$HOME`) was resolved during config discovery.
    #[must_use]
    pub fn default_session_dir(&self) -> Option<PathBuf> {
        self.rpi_home.as_ref().map(|home| home.join("sessions"))
    }

    /// Resolves the effective persisted session log directory following strict precedence:
    ///
    /// 1. Explicit runtime/CLI override (`--session-dir`)
    /// 2. Host-level `[server].session_dir` (expands leading `~/`; relative paths resolve
    ///    against `$RPI_HOME` when available so behavior is independent of invocation `cwd`)
    /// 3. Default `$RPI_HOME/sessions`
    ///
    /// Returns `None` when none of the above can be resolved (fail-closed; never falls back to
    /// `<cwd>/.rpi/sessions`).
    #[must_use]
    pub fn resolve_session_dir(&self, explicit_override: Option<&Path>) -> Option<PathBuf> {
        if let Some(dir) = explicit_override {
            return Some(expand_tilde(dir, self.home_dir.as_deref()));
        }
        if let Some(configured) = self
            .merged
            .server
            .as_ref()
            .and_then(|s| s.session_dir.as_deref())
        {
            let expanded = expand_tilde(configured, self.home_dir.as_deref());
            if expanded.is_relative()
                && let Some(rpi_home) = self.rpi_home.as_deref()
            {
                return Some(rpi_home.join(expanded));
            }
            return Some(expanded);
        }
        self.default_session_dir()
    }

    /// Extracts a long-lived [`WorkspaceConfig`] for per-session policy resolution, trust updates,
    /// and rule persistence inside the control plane.
    #[must_use]
    pub fn to_workspace_config(&self, trust_store_override: Option<PathBuf>) -> WorkspaceConfig {
        let trust_store = trust_store_override
            .or_else(|| self.trust_store_path.clone())
            .map(WorkspaceTrustStore::with_path);
        WorkspaceConfig::new(
            self.host_policy_layers.clone(),
            trust_store,
            self.home_dir.clone(),
            self.rpi_home.clone(),
        )
    }
}

/// Per-workspace policy snapshot and untrusted-repo summary produced by [`WorkspaceConfig`].
#[derive(Debug, Clone)]
pub struct ResolvedWorkspacePolicy {
    /// Compiled multi-tier policy snapshot covering host layers plus active workspace configs.
    pub snapshot: PolicySnapshot,
    /// Summary of trust-gated entries in `<cwd>/.rpi/config.toml`, if the file exists.
    pub repo_summary: Option<UntrustedPolicySummary>,
}

/// Long-lived workspace configuration service injected into the control plane.
///
/// Holds immutable host-level policy layers (`UserGlobal` + `--config`), the optional
/// [`WorkspaceTrustStore`], and resolved home paths so per-session policy evaluation, trust
/// updates, and rule persistence share one implementation without automatic env/disk probing in
/// lower crates.
#[derive(Debug, Clone)]
pub struct WorkspaceConfig {
    host_policy_layers: Vec<PolicyLayer>,
    trust_store: Option<WorkspaceTrustStore>,
    home_dir: Option<PathBuf>,
    rpi_home: Option<PathBuf>,
}

impl WorkspaceConfig {
    /// Creates a [`WorkspaceConfig`] from explicit host layers, optional trust store, and home paths.
    #[must_use]
    pub fn new(
        host_policy_layers: Vec<PolicyLayer>,
        trust_store: Option<WorkspaceTrustStore>,
        home_dir: Option<PathBuf>,
        rpi_home: Option<PathBuf>,
    ) -> Self {
        Self {
            host_policy_layers,
            trust_store,
            home_dir,
            rpi_home,
        }
    }

    /// Returns the injected user `$HOME` directory, if any.
    #[must_use]
    pub fn home_dir(&self) -> Option<&Path> {
        self.home_dir.as_deref()
    }

    /// Returns the injected `$RPI_HOME` directory, if any.
    #[must_use]
    pub fn rpi_home(&self) -> Option<&Path> {
        self.rpi_home.as_deref()
    }

    /// Resolves `(trust, trust_known)` for `cwd` against the configured trust store.
    #[must_use]
    pub fn resolve_trust(&self, cwd: &Path) -> (WorkspaceTrust, bool) {
        let Some(store) = &self.trust_store else {
            return (WorkspaceTrust::Untrusted, false);
        };
        let decision = store.decision_for(cwd);
        (decision.to_workspace_trust(), decision.is_known())
    }

    /// Applies a [`WorkspaceTrustActionDto`] to the trust store (when persistent) and returns the
    /// resulting effective [`WorkspaceTrust`].
    ///
    /// # Errors
    /// Returns [`ConfigError`] if updating the trust store file fails.
    pub fn update_trust(
        &self,
        cwd: &Path,
        action: WorkspaceTrustActionDto,
    ) -> Result<WorkspaceTrust, ConfigError> {
        match action {
            WorkspaceTrustActionDto::Trust => {
                if let Some(store) = &self.trust_store {
                    store.set_trusted(cwd, WorkspaceTrust::Trusted)?;
                }
                Ok(WorkspaceTrust::Trusted)
            }
            WorkspaceTrustActionDto::TrustParent => {
                if let Some(store) = &self.trust_store {
                    store.trust_parent(cwd)?;
                }
                Ok(WorkspaceTrust::Trusted)
            }
            WorkspaceTrustActionDto::Untrust => {
                if let Some(store) = &self.trust_store {
                    store.set_trusted(cwd, WorkspaceTrust::Untrusted)?;
                }
                Ok(WorkspaceTrust::Untrusted)
            }
            WorkspaceTrustActionDto::SessionUntrusted => Ok(WorkspaceTrust::Untrusted),
        }
    }

    /// Compiles the effective [`PolicySnapshot`] and optional [`UntrustedPolicySummary`] for `cwd`
    /// under `trust`, preserving all host-level policy layers (`UserGlobal` + `--config`).
    #[must_use]
    pub fn resolve_workspace_policy(
        &self,
        cwd: &Path,
        trust: WorkspaceTrust,
    ) -> ResolvedWorkspacePolicy {
        let mut layers = self.host_policy_layers.clone();
        let mut repo_summary = None;

        let shared_path = cwd.join(".rpi").join("config.toml");
        if shared_path.exists() {
            if trust == WorkspaceTrust::Untrusted {
                repo_summary = summarize_project_config(cwd).ok().flatten();
                layers.push(PolicyLayer {
                    tier: ConfigTier::ProjectShared,
                    source: shared_path,
                    file: PolicyFile::default(),
                });
            } else if let Ok(cfg) = ConfigFile::load(&shared_path) {
                repo_summary = Some(summarize_config_file(shared_path.clone(), &cfg));
                if cfg.server.is_none() {
                    layers.push(PolicyLayer {
                        tier: ConfigTier::ProjectShared,
                        source: shared_path,
                        file: cfg.to_policy_file(),
                    });
                }
            }
        }

        let local_path = cwd.join(".rpi").join("config.local.toml");
        if local_path.exists()
            && let Ok(cfg) = ConfigFile::load(&local_path)
            && cfg.server.is_none()
        {
            layers.push(PolicyLayer {
                tier: ConfigTier::ProjectLocal,
                source: local_path,
                file: cfg.to_policy_file(),
            });
        }

        let snapshot = PolicySnapshot::from_layers(
            cwd,
            self.home_dir.as_deref(),
            trust,
            layers,
            &CliPolicyArgs::default(),
        )
        .unwrap_or_else(|_| PolicySnapshot::empty(cwd.to_path_buf(), trust));

        ResolvedWorkspacePolicy {
            snapshot,
            repo_summary,
        }
    }

    /// Atomically persists an approval rule draft to `.rpi/config.local.toml` or `<rpi_home>/config.toml`.
    ///
    /// # Errors
    /// Returns [`ConfigError`] on validation, missing `rpi_home`, or filesystem write failure.
    pub fn persist_rule(
        &self,
        cwd: &Path,
        scope: PersistScope,
        draft: &RuleDraft,
    ) -> Result<PathBuf, ConfigError> {
        persist_rule_for_scope(cwd, self.rpi_home.as_deref(), scope, draft)
    }
}

fn expand_tilde(path: &Path, home_dir: Option<&Path>) -> PathBuf {
    let Some(home) = home_dir else {
        return path.to_path_buf();
    };
    let Some(raw) = path.to_str() else {
        return path.to_path_buf();
    };
    if raw == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return home.join(rest);
    }
    path.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn three_layer_merge_trust_gate_server_isolation_and_workspace_config_preserves_host_layers() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("repo");
        let rpi_home = tmp.path().join("rpi-home");
        let global = rpi_home.join("config.toml");
        let explicit = tmp.path().join("override.toml");
        let shared = ws.join(".rpi/config.toml");
        let local = ws.join(".rpi/config.local.toml");
        fs::create_dir_all(&rpi_home).unwrap();
        fs::create_dir_all(shared.parent().unwrap()).unwrap();

        fs::write(
            &global,
            r#"
model = "anthropic/claude-sonnet-4-5"
reasoning = "medium"

[providers.anthropic]
api = "anthropic-messages"
base_url = "https://api.anthropic.com"
api_key = "${ANTHROPIC_API_KEY}"
models = ["claude-sonnet-4-5", "claude-opus-4-1"]

[defaults]
max_steps = 16
model_retries = 2
bash_timeout_seconds = 60

[permissions]
mode = "auto"

[[permissions.rules]]
id = "deny-dotenv"
effect = "deny"
tool = "file_read"
path_glob = ["**/.env"]

[mcp_servers.github]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-github"]
trust = "trusted"

[mcp_servers.github.env]
GITHUB_TOKEN = "${GH_TOKEN}"

[server]
listen = "127.0.0.1:4096"
token = "${RPI_SERVER_TOKEN}"
idle_unload_seconds = 300
"#,
        )
        .unwrap();

        fs::write(
            &explicit,
            r#"
[[permissions.rules]]
id = "deny-secrets-explicit"
effect = "deny"
tool = "file_read"
path_glob = ["**/secrets.txt"]
"#,
        )
        .unwrap();

        fs::write(
            &shared,
            r#"
model = "anthropic/claude-opus-4-1"

[defaults]
max_steps = 48

[sandbox.workspace_write]
network_access = true
extra_writable_roots = ["/tmp"]

[[permissions.rules]]
id = "allow-project-test"
effect = "allow"
tool = "shell_exec"
command_prefix = [["cargo", "test"]]

[mcp_servers.github]
enabled = false

[mcp_servers.repo-tool]
command = "echo"
args = ["hello"]
trust = "trusted"
"#,
        )
        .unwrap();

        fs::write(
            &local,
            r#"
[defaults]
bash_timeout_seconds = 90
"#,
        )
        .unwrap();

        let paths = ConfigPaths {
            home_dir: Some(tmp.path().to_path_buf()),
            rpi_home: Some(rpi_home.clone()),
            user_global: Some(global.clone()),
            explicit: Some(explicit.clone()),
            project_shared: Some(shared.clone()),
            project_local: Some(local.clone()),
            trust_store: Some(rpi_home.join("trusted-workspaces.toml")),
        };

        // 1. Untrusted skips `.rpi/config.toml` wholesale, keeps global + explicit + local.
        let untrusted = LoadedConfig::load(
            &paths,
            &ws,
            WorkspaceTrust::Untrusted,
            &CliPolicyArgs::default(),
        )
        .unwrap();
        assert_eq!(
            untrusted.loaded_files,
            vec![global.clone(), explicit.clone(), local.clone()]
        );
        assert_eq!(untrusted.skipped_untrusted, vec![shared.clone()]);
        assert_eq!(
            untrusted.merged.model.as_deref(),
            Some("anthropic/claude-sonnet-4-5")
        );
        assert_eq!(untrusted.merged.defaults.max_steps, Some(16));
        assert_eq!(untrusted.merged.defaults.bash_timeout_seconds, Some(90));
        assert!(!untrusted.merged.mcp_servers.contains_key("repo-tool"));

        // 2. WorkspaceConfig preserves both UserGlobal and explicit `--config` rules across trust toggle.
        let ws_cfg = untrusted.to_workspace_config(None);
        let before = ws_cfg.resolve_workspace_policy(&ws, WorkspaceTrust::Untrusted);
        assert!(
            before
                .snapshot
                .rules
                .iter()
                .any(|r| r.id == "deny-secrets-explicit")
        );
        assert!(
            !before
                .snapshot
                .rules
                .iter()
                .any(|r| r.id == "allow-project-test")
        );
        assert!(
            before
                .repo_summary
                .as_ref()
                .is_some_and(|s| s.allow_rules == vec!["allow-project-test"])
        );

        let new_trust = ws_cfg
            .update_trust(&ws, WorkspaceTrustActionDto::Trust)
            .unwrap();
        assert_eq!(new_trust, WorkspaceTrust::Trusted);
        let after = ws_cfg.resolve_workspace_policy(&ws, new_trust);
        assert!(
            after
                .snapshot
                .rules
                .iter()
                .any(|r| r.id == "deny-secrets-explicit"),
            "explicit --config rule must survive workspace trust toggle"
        );
        assert!(
            after
                .snapshot
                .rules
                .iter()
                .any(|r| r.id == "allow-project-test")
        );

        // 3. Trusted full load merges all 4 files and redacts secrets in Debug/view.
        let trusted = LoadedConfig::load(
            &paths,
            &ws,
            WorkspaceTrust::Trusted,
            &CliPolicyArgs::default(),
        )
        .unwrap();
        assert_eq!(
            trusted.loaded_files,
            vec![
                global.clone(),
                explicit.clone(),
                shared.clone(),
                local.clone()
            ]
        );
        assert!(trusted.skipped_untrusted.is_empty());
        assert_eq!(
            trusted.merged.model.as_deref(),
            Some("anthropic/claude-opus-4-1")
        );
        assert_eq!(trusted.merged.defaults.max_steps, Some(48));
        let debug_str = format!("{:?}", trusted.merged);
        assert!(!debug_str.contains("ANTHROPIC_API_KEY"));
        assert!(!debug_str.contains("RPI_SERVER_TOKEN"));

        // 4. Project config declaring `[server]` is rejected when trusted.
        fs::write(&shared, "[server]\nlisten = \"0.0.0.0:9999\"\n").unwrap();
        let err = LoadedConfig::load(
            &paths,
            &ws,
            WorkspaceTrust::Trusted,
            &CliPolicyArgs::default(),
        )
        .unwrap_err();
        assert!(matches!(err, ConfigError::DisallowedServerSection { .. }));
    }

    #[test]
    fn resolve_session_dir_precedence_tilde_relative_and_fail_closed() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let rpi_home = tmp.path().join("rpi-home");
        let ws = tmp.path().join("ws");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&rpi_home).unwrap();
        fs::create_dir_all(&ws).unwrap();

        let global = rpi_home.join("config.toml");
        fs::write(
            &global,
            r#"
[providers.demo]
api = "openai-chat"
base_url = "http://localhost:8080/v1"
models = ["m1"]
"#,
        )
        .unwrap();

        let paths = ConfigPaths {
            home_dir: Some(home.clone()),
            rpi_home: Some(rpi_home.clone()),
            user_global: Some(global.clone()),
            explicit: None,
            project_shared: None,
            project_local: None,
            trust_store: None,
        };

        // 1. Default falls back to `$RPI_HOME/sessions`.
        let loaded = LoadedConfig::load(
            &paths,
            &ws,
            WorkspaceTrust::Untrusted,
            &CliPolicyArgs::default(),
        )
        .unwrap();
        assert_eq!(
            loaded.resolve_session_dir(None),
            Some(rpi_home.join("sessions"))
        );
        assert_eq!(
            loaded.redacted_view().session_dir.as_deref(),
            Some(rpi_home.join("sessions").to_string_lossy().as_ref())
        );

        // 2. CLI override beats default and expands `~/`.
        assert_eq!(
            loaded.resolve_session_dir(Some(Path::new("~/custom-cli-sessions"))),
            Some(home.join("custom-cli-sessions"))
        );

        // 3. `[server].session_dir` with relative path resolves against `$RPI_HOME`.
        fs::write(
            &global,
            r#"
[providers.demo]
api = "openai-chat"
base_url = "http://localhost:8080/v1"
models = ["m1"]

[server]
session_dir = "custom/sessions"
"#,
        )
        .unwrap();
        let loaded_rel = LoadedConfig::load(
            &paths,
            &ws,
            WorkspaceTrust::Untrusted,
            &CliPolicyArgs::default(),
        )
        .unwrap();
        assert_eq!(
            loaded_rel.resolve_session_dir(None),
            Some(rpi_home.join("custom/sessions"))
        );

        // 4. `[server].session_dir` with `~/` expands against `$HOME`.
        fs::write(
            &global,
            r#"
[providers.demo]
api = "openai-chat"
base_url = "http://localhost:8080/v1"
models = ["m1"]

[server]
session_dir = "~/shared-sessions"
"#,
        )
        .unwrap();
        let loaded_tilde = LoadedConfig::load(
            &paths,
            &ws,
            WorkspaceTrust::Untrusted,
            &CliPolicyArgs::default(),
        )
        .unwrap();
        assert_eq!(
            loaded_tilde.resolve_session_dir(None),
            Some(home.join("shared-sessions"))
        );
        // Explicit CLI override still wins over `[server].session_dir`.
        assert_eq!(
            loaded_tilde.resolve_session_dir(Some(Path::new("/tmp/explicit-sessions"))),
            Some(PathBuf::from("/tmp/explicit-sessions"))
        );

        // 5. Missing `$RPI_HOME` and `$HOME` fails closed (`None`) when no override is configured.
        let headless_paths = ConfigPaths {
            home_dir: None,
            rpi_home: None,
            user_global: None,
            explicit: None,
            project_shared: None,
            project_local: None,
            trust_store: None,
        };
        let loaded_none = LoadedConfig::load(
            &headless_paths,
            &ws,
            WorkspaceTrust::Untrusted,
            &CliPolicyArgs::default(),
        )
        .unwrap();
        assert_eq!(loaded_none.resolve_session_dir(None), None);
    }
}
