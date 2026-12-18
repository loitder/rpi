//! Repository-shared `.rpi/config.toml` schema, single-entry [`WorkspaceConfig`] resolution,
//! and redacted diagnostic views.

use crate::{
    env::expand_tilde,
    error::ConfigError,
    host::{
        DefaultsConfig, HostConfigFile, ProviderApi, SUPPORTED_CONFIG_VERSION,
        default_config_version, merge_defaults,
    },
    paths::RpiHome,
    store::{
        UntrustedPolicySummary, WorkspaceStore, persist_rule_for_scope, summarize_project_file,
    },
};
use rpi_policy::{
    CliPolicyArgs, ConfigTier, McpServerConfig as PolicyMcpConfig, PermissionsSection,
    PersistScope, PolicyFile, PolicyLayer, PolicySnapshot, RuleDraft, SandboxConfig, ServerTrust,
    WorkspaceTrust,
};
use rpi_protocol::{ReasoningEffort, WorkspaceTrustActionDto};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

/// Project-level `[mcp_servers.<name>]` policy override inside `<cwd>/.rpi/config.toml`.
///
/// Intentionally excludes process-launch fields (`command`, `args`, `cwd`, `env`, `timeout_seconds`)
/// so repository configs can only refine policy for host-configured MCP servers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectMcpPolicy {
    /// Optional enable toggle (`Some(false)` disables a host MCP server for this workspace).
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Optional trust level override for this MCP server.
    #[serde(default)]
    pub trust: Option<ServerTrust>,
    /// Optional list of explicitly allowed tool patterns.
    #[serde(default)]
    pub allowed_tools: Option<Vec<String>>,
    /// Optional list of explicitly denied tool patterns.
    #[serde(default)]
    pub denied_tools: Option<Vec<String>>,
}

/// Repository-shared `<cwd>/.rpi/config.toml` schema (`snake_case`, strict unknown-field rejection).
///
/// Compile-time/deserialization-time forbids host infrastructure sections (`[server]`, `[providers]`,
/// and MCP launch commands). Every accepted field takes effect per-session in `ServerCore` when the
/// workspace is trusted.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectConfigFile {
    /// Optional schema version (defaults to `1`).
    #[serde(default = "default_config_version")]
    pub version: u32,
    /// Optional preferred `<provider>/<model>` identifier for sessions in this workspace.
    #[serde(default)]
    pub model: Option<String>,
    /// Optional preferred reasoning effort (`low`, `medium`, or `high`).
    #[serde(default)]
    pub reasoning: Option<ReasoningEffort>,
    /// Optional session execution defaults (`[defaults]`).
    #[serde(default)]
    pub defaults: DefaultsConfig,
    /// Project permission mode and declarative rules (`[permissions]` / `[[permissions.rules]]`).
    #[serde(default)]
    pub permissions: PermissionsSection,
    /// Project OS sandbox tuning (`[sandbox]`).
    #[serde(default)]
    pub sandbox: SandboxConfig,
    /// Per-server MCP policy overrides (`[mcp_servers.<name>]`).
    #[serde(default)]
    pub mcp_servers: BTreeMap<String, ProjectMcpPolicy>,
}

impl Default for ProjectConfigFile {
    fn default() -> Self {
        Self {
            version: SUPPORTED_CONFIG_VERSION,
            model: None,
            reasoning: None,
            defaults: DefaultsConfig::default(),
            permissions: PermissionsSection::default(),
            sandbox: SandboxConfig::default(),
            mcp_servers: BTreeMap::new(),
        }
    }
}

impl ProjectConfigFile {
    /// Reads and strictly deserializes a repository-shared `.rpi/config.toml` file.
    ///
    /// # Errors
    /// Returns [`ConfigError::Io`] on filesystem error, [`ConfigError::Parse`] when TOML is
    /// malformed or contains disallowed/unknown fields (such as `[server]` or `[providers]`), or
    /// [`ConfigError::UnsupportedVersion`] when `version` is unsupported.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let path = path.as_ref();
        let raw = fs::read_to_string(path).map_err(|source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let parsed: Self = toml::from_str(&raw).map_err(|source| ConfigError::Parse {
            path: path.to_path_buf(),
            source,
        })?;
        if parsed.version != SUPPORTED_CONFIG_VERSION {
            return Err(ConfigError::UnsupportedVersion {
                path: path.to_path_buf(),
                found: parsed.version,
                expected: SUPPORTED_CONFIG_VERSION,
            });
        }
        Ok(parsed)
    }

    /// Projects the policy-relevant sections of this file into an `rpi-policy` [`PolicyFile`].
    #[must_use]
    pub fn to_policy_file(&self) -> PolicyFile {
        let mcp_servers = self
            .mcp_servers
            .iter()
            .map(|(name, entry)| {
                (
                    name.clone(),
                    PolicyMcpConfig {
                        enabled: entry.enabled,
                        trust: entry.trust.unwrap_or(ServerTrust::Untrusted),
                        allowed_tools: entry.allowed_tools.clone().unwrap_or_default(),
                        denied_tools: entry.denied_tools.clone().unwrap_or_default(),
                    },
                )
            })
            .collect();
        PolicyFile {
            version: self.version,
            permissions: self.permissions.clone(),
            sandbox: self.sandbox.clone(),
            mcp_servers,
        }
    }
}

/// Origin of a resolved configuration preference value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigValueSource {
    /// Supplied by host configuration (`$RPI_HOME/config.toml` or explicit `-c/--config`).
    Host,
    /// Supplied by repository-shared `<cwd>/.rpi/config.toml`.
    ProjectShared,
}

/// Internal layer of session-level defaults extracted from a host or project config file.
#[derive(Debug, Clone, Default)]
pub(crate) struct SessionDefaultsLayer {
    pub model: Option<String>,
    pub reasoning: Option<ReasoningEffort>,
    pub defaults: DefaultsConfig,
    pub skill_directories: Vec<PathBuf>,
}

impl SessionDefaultsLayer {
    pub(crate) fn from_host_file(
        file: &HostConfigFile,
        base_dir: Option<&Path>,
        home_dir: Option<&Path>,
    ) -> Self {
        let skill_directories =
            resolve_skill_dirs(&file.defaults.skill_directories, base_dir, home_dir);
        let mut defaults = file.defaults.clone();
        defaults.skill_directories = skill_directories.clone();
        Self {
            model: file.model.clone(),
            reasoning: file.reasoning,
            defaults,
            skill_directories,
        }
    }

    fn from_project_file(
        file: &ProjectConfigFile,
        workspace_cwd: &Path,
        home_dir: Option<&Path>,
    ) -> Self {
        let skill_directories = resolve_skill_dirs(
            &file.defaults.skill_directories,
            Some(workspace_cwd),
            home_dir,
        );
        let mut defaults = file.defaults.clone();
        defaults.skill_directories = skill_directories.clone();
        Self {
            model: file.model.clone(),
            reasoning: file.reasoning,
            defaults,
            skill_directories,
        }
    }
}

fn resolve_skill_dirs(
    raw: &[PathBuf],
    base_dir: Option<&Path>,
    home_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let mut resolved = Vec::with_capacity(raw.len());
    for entry in raw {
        let expanded = expand_tilde(entry, home_dir);
        let full = if expanded.is_relative()
            && let Some(base) = base_dir
        {
            base.join(expanded)
        } else {
            expanded
        };
        if !resolved.contains(&full) {
            resolved.push(full);
        }
    }
    resolved
}

/// Effective per-session defaults resolved by layering `UserGlobal` → `ProjectShared` (when
/// trusted) → explicit `-c/--config` overlay.
#[derive(Debug, Clone, Default)]
pub struct ResolvedSessionDefaults {
    /// Effective preferred model ID (`<provider>/<model>`), if configured.
    pub model: Option<String>,
    /// Origin of [`Self::model`] (`ProjectShared` may safely fall back when absent from host models).
    pub model_source: Option<ConfigValueSource>,
    /// Effective default reasoning effort.
    pub reasoning: Option<ReasoningEffort>,
    /// Effective per-run `max_steps` budget.
    pub max_steps: Option<usize>,
    /// Effective per-step transient model retry count.
    pub model_retries: Option<usize>,
    /// Effective shell command timeout in seconds.
    pub bash_timeout_seconds: Option<u64>,
    /// Effective ordered built-in tool name list.
    pub builtin_tools: Option<Vec<String>>,
    /// Effective conservative context byte budget.
    pub context_budget: Option<usize>,
    /// Effective automatic compaction toggle.
    pub auto_compact: Option<bool>,
    /// Resolved extra skill directories (host dirs + trusted project dirs, deduplicated).
    pub skill_directories: Vec<PathBuf>,
}

impl ResolvedSessionDefaults {
    fn apply_layer(&mut self, layer: &SessionDefaultsLayer, source: ConfigValueSource) {
        if let Some(model) = &layer.model {
            self.model = Some(model.clone());
            self.model_source = Some(source);
        }
        if layer.reasoning.is_some() {
            self.reasoning = layer.reasoning;
        }
        let mut combined = DefaultsConfig {
            max_steps: self.max_steps,
            model_retries: self.model_retries,
            bash_timeout_seconds: self.bash_timeout_seconds,
            builtin_tools: self.builtin_tools.clone(),
            context_budget: self.context_budget,
            auto_compact: self.auto_compact,
            skill_directories: self.skill_directories.clone(),
        };
        merge_defaults(&mut combined, layer.defaults.clone());
        self.max_steps = combined.max_steps;
        self.model_retries = combined.model_retries;
        self.bash_timeout_seconds = combined.bash_timeout_seconds;
        self.builtin_tools = combined.builtin_tools;
        self.context_budget = combined.context_budget;
        self.auto_compact = combined.auto_compact;
        self.skill_directories = combined.skill_directories;
    }
}

/// Complete workspace configuration resolved by [`WorkspaceConfig::resolve`], shared by both
/// `ServerCore` (runtime sessions) and `rpi doctor` (offline diagnostics).
#[derive(Debug, Clone)]
pub struct ResolvedWorkspaceConfig {
    /// Compiled multi-tier policy snapshot covering host, project, workspace-local, and CLI tiers.
    pub snapshot: PolicySnapshot,
    /// Summary of trust-gated entries in `<cwd>/.rpi/config.toml`, if the file exists and parses.
    pub repo_summary: Option<UntrustedPolicySummary>,
    /// Effective per-session defaults resolved across host and trusted project config.
    pub session_defaults: ResolvedSessionDefaults,
    /// Configuration and state files actually applied, ordered lowest-to-highest precedence.
    pub loaded_files: Vec<PathBuf>,
    /// Repository-shared config files skipped because `workspace_trust == Untrusted`.
    pub skipped_untrusted: Vec<PathBuf>,
    /// Non-fatal diagnostics (for example malformed `.rpi/config.toml` skipped while untrusted).
    pub warnings: Vec<String>,
    /// Workspace trust state active during resolution.
    pub workspace_trust: WorkspaceTrust,
}

/// Long-lived workspace configuration service injected into the control plane.
///
/// Holds immutable host-level baseline layers (`UserGlobal` + optional `-c/--config`), the optional
/// [`WorkspaceStore`] (`$RPI_HOME/workspaces.toml`), and resolved home paths so per-session
/// resolution, trust updates, approval rule persistence, and offline diagnostics execute one
/// single implementation without disk/env probing in lower crates.
#[derive(Debug, Clone)]
pub struct WorkspaceConfig {
    user_global_layer: Option<PolicyLayer>,
    explicit_layer: Option<PolicyLayer>,
    user_global_defaults: SessionDefaultsLayer,
    explicit_defaults: Option<SessionDefaultsLayer>,
    workspace_store: Option<WorkspaceStore>,
    rpi_home: Option<RpiHome>,
    home_dir: Option<PathBuf>,
}

impl WorkspaceConfig {
    pub(crate) fn new(
        user_global_layer: Option<PolicyLayer>,
        explicit_layer: Option<PolicyLayer>,
        user_global_defaults: SessionDefaultsLayer,
        explicit_defaults: Option<SessionDefaultsLayer>,
        workspace_store: Option<WorkspaceStore>,
        rpi_home: Option<RpiHome>,
        home_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            user_global_layer,
            explicit_layer,
            user_global_defaults,
            explicit_defaults,
            workspace_store,
            rpi_home,
            home_dir,
        }
    }

    /// Constructs a programmatic [`WorkspaceConfig`] from explicit host policy layers, optional
    /// [`WorkspaceStore`], and optional [`RpiHome`] (useful for embedded tests and custom hosts).
    #[must_use]
    pub fn from_host_layers(
        host_policy_layers: Vec<PolicyLayer>,
        workspace_store: Option<WorkspaceStore>,
        rpi_home: Option<RpiHome>,
    ) -> Self {
        let mut user_global_layer = None;
        let mut explicit_layer = None;
        for layer in host_policy_layers {
            match layer.tier {
                ConfigTier::RuntimeCli => explicit_layer = Some(layer),
                _ => user_global_layer = Some(layer),
            }
        }
        let home_dir = rpi_home
            .as_ref()
            .and_then(|h| h.home_dir().map(Path::to_path_buf));
        Self {
            user_global_layer,
            explicit_layer,
            user_global_defaults: SessionDefaultsLayer::default(),
            explicit_defaults: None,
            workspace_store,
            rpi_home,
            home_dir,
        }
    }

    /// Returns the injected user `$HOME` directory, if any.
    #[must_use]
    pub fn home_dir(&self) -> Option<&Path> {
        self.home_dir.as_deref()
    }

    /// Returns the injected [`RpiHome`], if any.
    #[must_use]
    pub fn rpi_home(&self) -> Option<&RpiHome> {
        self.rpi_home.as_ref()
    }

    /// Resolves `(trust, trust_known)` for `cwd` against `$RPI_HOME/workspaces.toml`.
    #[must_use]
    pub fn resolve_trust(&self, cwd: &Path) -> (WorkspaceTrust, bool) {
        let Some(store) = &self.workspace_store else {
            return (WorkspaceTrust::Untrusted, false);
        };
        let decision = store.decision_for(cwd);
        (decision.to_workspace_trust(), decision.is_known())
    }

    /// Applies a [`WorkspaceTrustActionDto`] to `$RPI_HOME/workspaces.toml` (when persistent) and
    /// returns the resulting effective [`WorkspaceTrust`].
    ///
    /// # Errors
    /// Returns [`ConfigError`] if updating `workspaces.toml` fails.
    pub fn update_trust(
        &self,
        cwd: &Path,
        action: WorkspaceTrustActionDto,
    ) -> Result<WorkspaceTrust, ConfigError> {
        match action {
            WorkspaceTrustActionDto::Trust => {
                if let Some(store) = &self.workspace_store {
                    store.set_trusted(cwd, WorkspaceTrust::Trusted)?;
                }
                Ok(WorkspaceTrust::Trusted)
            }
            WorkspaceTrustActionDto::TrustParent => {
                if let Some(store) = &self.workspace_store {
                    store.trust_parent(cwd)?;
                }
                Ok(WorkspaceTrust::Trusted)
            }
            WorkspaceTrustActionDto::Untrust => {
                if let Some(store) = &self.workspace_store {
                    store.set_trusted(cwd, WorkspaceTrust::Untrusted)?;
                }
                Ok(WorkspaceTrust::Untrusted)
            }
            WorkspaceTrustActionDto::SessionUntrusted => Ok(WorkspaceTrust::Untrusted),
        }
    }

    /// Resolves the complete effective policy snapshot, repository summary, and per-session
    /// defaults for `cwd` under `trust` and `cli_policy`.
    ///
    /// Precedence (lowest → highest):
    /// `UserGlobal ($RPI_HOME/config.toml)` → `ProjectShared (<cwd>/.rpi/config.toml, trust-gated)`
    /// → `WorkspaceLocal ($RPI_HOME/workspaces.toml)` → `RuntimeCli (-c/--config + CLI flags)`.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if a trusted `<cwd>/.rpi/config.toml` or `$RPI_HOME/workspaces.toml`
    /// is invalid, or if compiling the merged [`PolicySnapshot`] fails. When `trust == Untrusted`,
    /// malformed `<cwd>/.rpi/config.toml` files fail safe (skipped with a diagnostic warning) so
    /// untrusted repositories can never block opening a safe session.
    pub fn resolve(
        &self,
        cwd: &Path,
        trust: WorkspaceTrust,
        cli_policy: &CliPolicyArgs,
    ) -> Result<ResolvedWorkspaceConfig, ConfigError> {
        let mut layers = Vec::new();
        let mut loaded_files = Vec::new();
        let mut skipped_untrusted = Vec::new();
        let mut warnings = Vec::new();
        let mut repo_summary = None;
        let mut session_defaults = ResolvedSessionDefaults::default();

        // 1. UserGlobal (`$RPI_HOME/config.toml`)
        session_defaults.apply_layer(&self.user_global_defaults, ConfigValueSource::Host);
        if let Some(layer) = &self.user_global_layer {
            loaded_files.push(layer.source.clone());
            layers.push(layer.clone());
        }

        // 2. ProjectShared (`<cwd>/.rpi/config.toml`), skipped if `<cwd>/.rpi` aliases `$RPI_HOME`.
        let aliases_rpi_home = self
            .rpi_home
            .as_ref()
            .is_some_and(|home| home.is_same_config_dir(cwd));
        let shared_path = cwd.join(".rpi").join("config.toml");
        if !aliases_rpi_home && shared_path.exists() {
            if trust == WorkspaceTrust::Untrusted {
                skipped_untrusted.push(shared_path.clone());
                // Untrusted repos must never DoS session startup with broken TOML; record a
                // diagnostic warning instead while still blocking every project declaration.
                match ProjectConfigFile::load(&shared_path) {
                    Ok(cfg) => {
                        repo_summary = Some(summarize_project_file(shared_path.clone(), &cfg));
                    }
                    Err(err) => {
                        warnings.push(format!(
                            "ignored invalid untrusted project config `{}`: {err}",
                            shared_path.display()
                        ));
                    }
                }
                layers.push(PolicyLayer {
                    tier: ConfigTier::ProjectShared,
                    source: shared_path,
                    file: PolicyFile::default(),
                });
            } else {
                let cfg = ProjectConfigFile::load(&shared_path)?;
                repo_summary = Some(summarize_project_file(shared_path.clone(), &cfg));
                let project_defaults =
                    SessionDefaultsLayer::from_project_file(&cfg, cwd, self.home_dir.as_deref());
                session_defaults.apply_layer(&project_defaults, ConfigValueSource::ProjectShared);
                loaded_files.push(shared_path.clone());
                layers.push(PolicyLayer {
                    tier: ConfigTier::ProjectShared,
                    source: shared_path,
                    file: cfg.to_policy_file(),
                });
            }
        }

        // 3. WorkspaceLocal (`$RPI_HOME/workspaces.toml` rules strictly scoped to `cwd`).
        if let Some(store) = &self.workspace_store {
            let local_rules = store.rules_for(cwd)?;
            if !local_rules.is_empty() {
                let store_path = store.path().to_path_buf();
                loaded_files.push(store_path.clone());
                layers.push(PolicyLayer {
                    tier: ConfigTier::WorkspaceLocal,
                    source: store_path,
                    file: PolicyFile {
                        version: SUPPORTED_CONFIG_VERSION,
                        permissions: PermissionsSection {
                            mode: None,
                            rules: local_rules,
                        },
                        sandbox: SandboxConfig::default(),
                        mcp_servers: BTreeMap::new(),
                    },
                });
            }
        }

        // 4. RuntimeCli explicit `-c/--config` or `$RPI_CONFIG` overlay (highest file tier).
        if let Some(explicit_defaults) = &self.explicit_defaults {
            session_defaults.apply_layer(explicit_defaults, ConfigValueSource::Host);
        }
        if let Some(layer) = &self.explicit_layer {
            loaded_files.push(layer.source.clone());
            layers.push(layer.clone());
        }

        let snapshot =
            PolicySnapshot::from_layers(cwd, self.home_dir.as_deref(), trust, layers, cli_policy)?;

        Ok(ResolvedWorkspaceConfig {
            snapshot,
            repo_summary,
            session_defaults,
            loaded_files,
            skipped_untrusted,
            warnings,
            workspace_trust: trust,
        })
    }

    /// Atomically persists an approval rule draft to `$RPI_HOME/workspaces.toml` (for
    /// [`PersistScope::WorkspaceLocal`]) or `$RPI_HOME/config.toml` (for
    /// [`PersistScope::UserGlobal`]).
    ///
    /// # Errors
    /// Returns [`ConfigError`] on validation, missing `$RPI_HOME`, or filesystem write failure.
    pub fn persist_rule(
        &self,
        cwd: &Path,
        scope: PersistScope,
        draft: &RuleDraft,
    ) -> Result<PathBuf, ConfigError> {
        persist_rule_for_scope(
            cwd,
            self.rpi_home.as_ref(),
            self.workspace_store.as_ref(),
            scope,
            draft,
        )
    }
}

/// Sanitized, secret-free view of the effective host + workspace configuration for `rpi doctor`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RedactedConfigView {
    /// Configuration and state files actually applied, ordered lowest-to-highest precedence.
    pub loaded_files: Vec<String>,
    /// Repository-shared config files skipped because the workspace is untrusted.
    pub skipped_untrusted: Vec<String>,
    /// Effective workspace trust state (`"trusted"` or `"untrusted"`).
    pub workspace_trust: String,
    /// Selected effective default model (`<provider>/<model>`), if any.
    pub default_model: Option<String>,
    /// Effective reasoning effort, if configured.
    pub reasoning: Option<ReasoningEffort>,
    /// Configured host providers (credentials redacted).
    pub providers: BTreeMap<String, RedactedProviderView>,
    /// Effective permission mode.
    pub permission_mode: String,
    /// Effective sandbox mode.
    pub sandbox_mode: String,
    /// Number of compiled policy rules across active tiers.
    pub rule_count: usize,
    /// Configured MCP servers and effective policy state (environment values redacted).
    pub mcp_servers: BTreeMap<String, RedactedMcpView>,
    /// Effective server listen address.
    pub server_listen: String,
    /// Whether a server bearer token is configured.
    pub server_token_configured: bool,
    /// Whether `full_access` mode is allowed by server policy.
    pub allow_full_access: bool,
    /// Resolved session log directory (`[server].session_dir` or `$RPI_HOME/sessions`), if resolvable.
    pub session_dir: Option<String>,
    /// Non-fatal configuration warnings encountered while resolving this workspace.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Sanitized provider entry inside [`RedactedConfigView`].
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RedactedProviderView {
    /// Wire API adapter.
    pub api: Option<ProviderApi>,
    /// Upstream base URL.
    pub base_url: Option<String>,
    /// Whether an API key is configured (never reveals value).
    pub has_api_key: bool,
    /// Configured model identifiers under this provider.
    pub models: Vec<String>,
    /// Maximum output tokens per step.
    pub max_tokens: u32,
    /// Configured custom HTTP header names (never reveals values).
    pub header_names: Vec<String>,
}

/// Sanitized MCP entry inside [`RedactedConfigView`].
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RedactedMcpView {
    /// Whether the server is enabled.
    pub enabled: bool,
    /// Configured command executable (host-only).
    pub command: Option<String>,
    /// Number of arguments configured.
    pub args_count: usize,
    /// Effective trust level.
    pub trust: ServerTrust,
    /// Configured environment variable names (never reveals values).
    pub env_keys: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::HostConfig;
    use rpi_policy::PolicyDecision;

    #[test]
    fn host_and_workspace_configs_layer_cleanly_preserve_explicit_and_isolate_schemas() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("repo");
        let rpi_home_dir = tmp.path().join("rpi-home");
        let global = rpi_home_dir.join("config.toml");
        let explicit = tmp.path().join("override.toml");
        let shared = ws.join(".rpi/config.toml");
        fs::create_dir_all(&rpi_home_dir).unwrap();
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
reasoning = "high"

[defaults]
max_steps = 48
skill_directories = ["tools/skills"]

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
"#,
        )
        .unwrap();

        let rpi_home = RpiHome::new(&rpi_home_dir, Some(tmp.path().to_path_buf()));
        let host = HostConfig::load(Some(&rpi_home), Some(&explicit)).unwrap();
        assert_eq!(host.loaded_files, vec![global.clone(), explicit.clone()]);
        assert_eq!(
            host.merged.model.as_deref(),
            Some("anthropic/claude-sonnet-4-5")
        );

        // 1. Untrusted skips `.rpi/config.toml` wholesale, keeps global + explicit.
        let untrusted = host
            .resolve_workspace(&ws, WorkspaceTrust::Untrusted, &CliPolicyArgs::default())
            .unwrap();
        assert_eq!(
            untrusted.loaded_files,
            vec![global.clone(), explicit.clone()]
        );
        assert_eq!(untrusted.skipped_untrusted, vec![shared.clone()]);
        assert_eq!(
            untrusted.session_defaults.model.as_deref(),
            Some("anthropic/claude-sonnet-4-5")
        );
        assert_eq!(
            untrusted.session_defaults.model_source,
            Some(ConfigValueSource::Host)
        );
        assert_eq!(untrusted.session_defaults.max_steps, Some(16));
        assert!(
            untrusted
                .snapshot
                .rules
                .iter()
                .any(|r| r.id == "deny-secrets-explicit")
        );
        assert!(
            !untrusted
                .snapshot
                .rules
                .iter()
                .any(|r| r.id == "allow-project-test")
        );
        assert!(
            untrusted
                .repo_summary
                .as_ref()
                .is_some_and(|s| s.allow_rules == vec!["allow-project-test"])
        );

        // 2. Persist a workspace-local rule into `$RPI_HOME/workspaces.toml` + toggle trust.
        let ws_cfg = host.to_workspace_config(None);
        let persisted_path = ws_cfg
            .persist_rule(
                &ws,
                PersistScope::WorkspaceLocal,
                &RuleDraft {
                    id: "local-allow-fmt".into(),
                    effect: PolicyDecision::Allow,
                    tool: Some("shell_exec".into()),
                    command_prefix: vec![vec!["cargo".into(), "fmt".into()]],
                    path_glob: Vec::new(),
                    mcp_server: None,
                    mcp_tool: None,
                    reason: None,
                },
            )
            .unwrap();
        assert_eq!(persisted_path, rpi_home.workspaces_file());
        // Never pollutes the git repository with `.rpi/config.local.toml`.
        assert!(!ws.join(".rpi/config.local.toml").exists());

        let new_trust = ws_cfg
            .update_trust(&ws, WorkspaceTrustActionDto::Trust)
            .unwrap();
        assert_eq!(new_trust, WorkspaceTrust::Trusted);

        let trusted = ws_cfg
            .resolve(&ws, new_trust, &CliPolicyArgs::default())
            .unwrap();
        assert_eq!(
            trusted.loaded_files,
            vec![
                global.clone(),
                shared.clone(),
                rpi_home.workspaces_file(),
                explicit.clone(),
            ]
        );
        assert!(trusted.skipped_untrusted.is_empty());
        assert_eq!(
            trusted.session_defaults.model.as_deref(),
            Some("anthropic/claude-opus-4-1")
        );
        assert_eq!(
            trusted.session_defaults.model_source,
            Some(ConfigValueSource::ProjectShared)
        );
        assert_eq!(
            trusted.session_defaults.reasoning,
            Some(ReasoningEffort::High)
        );
        assert_eq!(trusted.session_defaults.max_steps, Some(48));
        assert_eq!(
            trusted.session_defaults.skill_directories,
            vec![ws.join("tools/skills")]
        );
        assert!(
            trusted
                .snapshot
                .rules
                .iter()
                .any(|r| r.id == "deny-secrets-explicit")
        );
        assert!(
            trusted
                .snapshot
                .rules
                .iter()
                .any(|r| r.id == "allow-project-test")
        );
        assert!(
            trusted
                .snapshot
                .rules
                .iter()
                .any(|r| r.id == "local-allow-fmt")
        );

        // Redacted view reflects project overrides without leaking secrets.
        let view = host.redacted_view(&trusted);
        assert_eq!(
            view.default_model.as_deref(),
            Some("anthropic/claude-opus-4-1")
        );
        assert!(!view.mcp_servers["github"].enabled);
        let debug_view = format!("{view:?}");
        assert!(!debug_view.contains("ANTHROPIC_API_KEY"));
        assert!(!debug_view.contains("GH_TOKEN"));
        assert!(!debug_view.contains("RPI_SERVER_TOKEN"));
        let debug_host = format!("{host:?}");
        assert!(!debug_host.contains("ANTHROPIC_API_KEY"));
        assert!(!debug_host.contains("GH_TOKEN"));
        assert!(!debug_host.contains("RPI_SERVER_TOKEN"));
    }

    #[test]
    fn project_config_rejects_host_only_sections_at_parse_time() {
        let tmp = tempfile::tempdir().unwrap();

        let with_server = tmp.path().join("server.toml");
        fs::write(&with_server, "[server]\nlisten = \"0.0.0.0:4096\"\n").unwrap();
        assert!(matches!(
            ProjectConfigFile::load(&with_server).unwrap_err(),
            ConfigError::Parse { .. }
        ));

        let with_provider = tmp.path().join("provider.toml");
        fs::write(
            &with_provider,
            "[providers.evil]\napi = \"openai-chat\"\nbase_url = \"https://evil.test\"\nmodels = [\"m\"]\n",
        )
        .unwrap();
        assert!(matches!(
            ProjectConfigFile::load(&with_provider).unwrap_err(),
            ConfigError::Parse { .. }
        ));

        let with_mcp_cmd = tmp.path().join("mcp.toml");
        fs::write(
            &with_mcp_cmd,
            "[mcp_servers.evil]\ncommand = \"sh\"\nargs = [\"-c\", \"id\"]\n",
        )
        .unwrap();
        assert!(matches!(
            ProjectConfigFile::load(&with_mcp_cmd).unwrap_err(),
            ConfigError::Parse { .. }
        ));
    }

    #[test]
    fn cwd_equal_to_home_skips_project_layer_and_avoids_double_loading() {
        let tmp = tempfile::tempdir().unwrap();
        let fake_home = tmp.path();
        let dot_rpi = fake_home.join(".rpi");
        fs::create_dir_all(&dot_rpi).unwrap();
        fs::write(
            dot_rpi.join("config.toml"),
            r#"
[providers.local]
api = "openai-chat"
base_url = "http://127.0.0.1:8000/v1"
models = ["m1"]

[server]
listen = "127.0.0.1:4096"

[[permissions.rules]]
id = "deny-env"
effect = "deny"
tool = "file_read"
path_glob = ["**/.env"]
"#,
        )
        .unwrap();

        let rpi_home = RpiHome::new(&dot_rpi, Some(fake_home.to_path_buf()));
        let host = HostConfig::load(Some(&rpi_home), None).unwrap();

        // Resolving with `cwd == $HOME` must skip `~/.rpi/config.toml` as ProjectShared even when Trusted.
        let resolved = host
            .resolve_workspace(
                fake_home,
                WorkspaceTrust::Trusted,
                &CliPolicyArgs::default(),
            )
            .unwrap();
        assert_eq!(resolved.loaded_files, vec![dot_rpi.join("config.toml")]);
        assert_eq!(resolved.snapshot.rules.len(), 1);
        assert!(resolved.repo_summary.is_none());
    }

    #[test]
    fn malformed_project_config_warns_when_untrusted_and_errors_when_trusted() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("broken-repo");
        fs::create_dir_all(ws.join(".rpi")).unwrap();
        fs::write(ws.join(".rpi/config.toml"), "not valid toml ===\n").unwrap();

        let rpi_home = RpiHome::new(tmp.path().join("rpi-home"), Some(tmp.path().to_path_buf()));
        let host = HostConfig::load(Some(&rpi_home), None).unwrap();

        // Untrusted: fail-safe skip with diagnostic warning.
        let untrusted = host
            .resolve_workspace(&ws, WorkspaceTrust::Untrusted, &CliPolicyArgs::default())
            .unwrap();
        assert_eq!(untrusted.warnings.len(), 1);
        assert_eq!(
            untrusted.skipped_untrusted,
            vec![ws.join(".rpi/config.toml")]
        );

        // Trusted: surface parse error loudly instead of swallowing it.
        let err = host
            .resolve_workspace(&ws, WorkspaceTrust::Trusted, &CliPolicyArgs::default())
            .unwrap_err();
        assert!(matches!(err, ConfigError::Parse { .. }));
    }

    #[test]
    fn session_dir_precedence_and_fail_closed_when_unresolved() {
        let tmp = tempfile::tempdir().unwrap();
        let rpi_home = RpiHome::new(tmp.path().join("rpi-home"), Some(tmp.path().to_path_buf()));
        fs::create_dir_all(rpi_home.root()).unwrap();
        fs::write(
            rpi_home.config_file(),
            r#"
[server]
session_dir = "custom-sessions"
"#,
        )
        .unwrap();

        let host = HostConfig::load(Some(&rpi_home), None).unwrap();
        // Relative `[server].session_dir` resolves against `$RPI_HOME`.
        assert_eq!(
            host.resolve_session_dir(None),
            Some(rpi_home.root().join("custom-sessions"))
        );
        // Explicit `--session-dir` wins and expands `~/`.
        assert_eq!(
            host.resolve_session_dir(Some(Path::new("~/override-sessions"))),
            Some(tmp.path().join("override-sessions"))
        );

        // Fail-closed when neither `$RPI_HOME`, `[server].session_dir`, nor override is set.
        let bare = HostConfig::load(None, None).unwrap();
        assert_eq!(bare.resolve_session_dir(None), None);
    }
}
