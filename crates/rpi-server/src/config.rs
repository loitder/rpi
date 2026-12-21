//! Server listener, authentication, workspace root, policy ceiling, and lifecycle configuration.

use crate::error::{ParseListenAddrError, ServerError, StartupError};
use rpi_config::WorkspaceConfig;
use rpi_harness::{
    ApprovalMode, Extension, PermissionOptions, rule_config_from_dto, tools::BuiltinTool,
};
use rpi_policy::PolicyDecision;
use rpi_protocol::{PermissionModeDto, PermissionsConfigDto};
use std::{
    collections::BTreeSet,
    fmt,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    str::FromStr,
    time::Duration,
};
use subtle::ConstantTimeEq;

/// Default loopback TCP listen address (`127.0.0.1:4096`).
pub const DEFAULT_LISTEN_PORT: u16 = 4096;

/// Default bounded per-session replay ring buffer capacity for `Last-Event-ID` recovery.
pub const DEFAULT_EVENT_REPLAY_CAPACITY: usize = 256;

/// Default bounded broadcast channel capacity for live SSE fan-out.
pub const DEFAULT_EVENT_CHANNEL_CAPACITY: usize = 256;

/// Default maximum steps per run when omitted by clients.
pub const DEFAULT_MAX_STEPS: usize = 32;

/// Default idle session auto-unload scan interval.
pub const DEFAULT_IDLE_SWEEP_INTERVAL: Duration = Duration::from_secs(5);

/// Redacted bearer token secret; never serialized and always redacted in [`fmt::Debug`].
#[derive(Clone)]
pub struct AuthToken(String);

impl AuthToken {
    /// Wraps a non-empty bearer token string.
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Returns `true` when the underlying token is empty or whitespace-only.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.trim().is_empty()
    }

    /// Compares `candidate` against the secret token in constant time (after length check).
    #[must_use]
    pub fn matches(&self, candidate: &str) -> bool {
        let expected = self.0.as_bytes();
        let actual = candidate.as_bytes();
        expected.len() == actual.len() && bool::from(expected.ct_eq(actual))
    }
}

impl fmt::Debug for AuthToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AuthToken([redacted])")
    }
}

/// Network or local Unix domain socket listener address.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ListenAddr {
    /// TCP socket listener (for example `127.0.0.1:4096` or `0.0.0.0:4096`).
    Tcp(SocketAddr),
    /// Local Unix domain socket path (`unix:///tmp/rpi.sock`), bound with `0600` permissions.
    Unix(PathBuf),
}

impl Default for ListenAddr {
    fn default() -> Self {
        Self::Tcp(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            DEFAULT_LISTEN_PORT,
        ))
    }
}

impl ListenAddr {
    /// Returns `true` if this listener is strictly local (loopback TCP or Unix domain socket).
    #[must_use]
    pub fn is_local(&self) -> bool {
        match self {
            Self::Tcp(addr) => addr.ip().is_loopback(),
            Self::Unix(_) => true,
        }
    }
}

impl fmt::Display for ListenAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tcp(addr) => write!(f, "{addr}"),
            Self::Unix(path) => write!(f, "unix://{}", path.display()),
        }
    }
}

impl FromStr for ListenAddr {
    type Err = ParseListenAddrError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(ParseListenAddrError::Empty);
        }
        if let Some(path) = trimmed.strip_prefix("unix://") {
            if path.trim().is_empty() {
                return Err(ParseListenAddrError::EmptyUnixPath);
            }
            return Ok(Self::Unix(PathBuf::from(path)));
        }
        let addr =
            trimmed
                .parse::<SocketAddr>()
                .map_err(|err| ParseListenAddrError::InvalidAddress {
                    value: raw.to_owned(),
                    reason: err.to_string(),
                })?;
        Ok(Self::Tcp(addr))
    }
}

/// Authentication and browser origin policy for the HTTP transport.
#[derive(Debug, Clone, Default)]
pub struct AuthConfig {
    /// Optional bearer token required on `/v1/*` and `/openapi.json` when configured.
    /// Mandatory when binding any non-loopback TCP address.
    pub token: Option<AuthToken>,
    /// Explicit allowlist of permitted browser `Origin` headers.
    /// When empty, only same-origin loopback origins are permitted.
    pub allowed_origins: Vec<String>,
}

impl AuthConfig {
    /// Returns `true` when a non-empty bearer token is configured.
    #[must_use]
    pub fn has_valid_token(&self) -> bool {
        self.token.as_ref().is_some_and(|token| !token.is_empty())
    }
}

/// Server-wide permission ceiling merged with every client session permission policy.
///
/// Client policies may narrow permissions further, but can never override server `deny`
/// or mandatory `ask` rules, nor request `full_access` unless [`Self::allow_full_access`]
/// is explicitly enabled.
#[derive(Debug, Clone, Default)]
pub struct PolicyCeiling {
    /// Base permission policy enforced by the server.
    pub permissions: PermissionOptions,
    /// Whether clients are permitted to request `full_access` mode.
    pub allow_full_access: bool,
}

impl PolicyCeiling {
    /// Validates and intersects an optional client-supplied permission policy against this ceiling.
    ///
    /// # Errors
    /// Returns [`ServerError::PolicyCeilingExceeded`] if the client attempts to widen mode beyond
    /// the server ceiling or override a server rule identifier, or [`ServerError::InvalidParameter`]
    /// for malformed/duplicate client rule identifiers.
    pub fn resolve(
        &self,
        requested: Option<&PermissionsConfigDto>,
    ) -> Result<PermissionOptions, ServerError> {
        self.resolve_inner(requested, true)
    }

    /// Validates an optional client-supplied permission policy against this ceiling when host
    /// ceiling rules are already compiled into the session's [`rpi_policy::PolicySnapshot`],
    /// returning only the validated client overlay rules.
    pub(crate) fn resolve_client_overlay(
        &self,
        requested: Option<&PermissionsConfigDto>,
    ) -> Result<PermissionOptions, ServerError> {
        self.resolve_inner(requested, false)
    }

    fn resolve_inner(
        &self,
        requested: Option<&PermissionsConfigDto>,
        include_server_rules: bool,
    ) -> Result<PermissionOptions, ServerError> {
        let mut ceiling_mode = self.permissions.mode;
        if ceiling_mode.is_full_access() && !self.allow_full_access {
            ceiling_mode = ApprovalMode::Auto;
        }

        let base_rules = if include_server_rules {
            self.permissions.rules.clone()
        } else {
            Vec::new()
        };

        let Some(client) = requested else {
            return Ok(PermissionOptions {
                mode: ceiling_mode,
                rules: base_rules,
            });
        };

        let effective_mode = match client.mode {
            PermissionModeDto::FullAccess => {
                if !self.allow_full_access || ceiling_mode == ApprovalMode::ReadOnly {
                    return Err(ServerError::PolicyCeilingExceeded(
                        "full_access mode is disallowed by server policy ceiling".into(),
                    ));
                }
                ApprovalMode::FullAccess
            }
            PermissionModeDto::Auto => {
                if ceiling_mode == ApprovalMode::ReadOnly {
                    return Err(ServerError::PolicyCeilingExceeded(
                        "auto mode exceeds server read_only policy ceiling".into(),
                    ));
                }
                ApprovalMode::Auto
            }
            PermissionModeDto::ReadOnly => ApprovalMode::ReadOnly,
        };

        let mut rules = base_rules;
        let server_ids: BTreeSet<&str> = self
            .permissions
            .rules
            .iter()
            .map(|r| r.id.as_str())
            .collect();
        let mut client_ids = BTreeSet::new();

        for rule_dto in &client.rules {
            if rule_dto.id.trim().is_empty() {
                return Err(ServerError::invalid_param(
                    Some("permissions.rules"),
                    "permission rule id must not be empty",
                ));
            }
            if !client_ids.insert(rule_dto.id.as_str()) {
                return Err(ServerError::invalid_param(
                    Some("permissions.rules"),
                    format!("duplicate permission rule id `{}`", rule_dto.id),
                ));
            }
            if server_ids.contains(rule_dto.id.as_str()) {
                return Err(ServerError::PolicyCeilingExceeded(format!(
                    "client rule `{}` cannot override server ceiling rule",
                    rule_dto.id
                )));
            }
            let rule = rule_config_from_dto(rule_dto);
            if ceiling_mode == ApprovalMode::ReadOnly && rule.effect == PolicyDecision::Allow {
                return Err(ServerError::PolicyCeilingExceeded(format!(
                    "client allow rule `{}` is disallowed under server read_only ceiling",
                    rule.id
                )));
            }
            rules.push(rule);
        }

        // Because `rpi-policy` evaluates rules with precedence `Deny > (tier, priority, Ask > Allow)`,
        // keeping all server `Deny` and mandatory `Ask` rules active guarantees client `Allow`
        // rules can never override them.
        Ok(PermissionOptions {
            mode: effective_mode,
            rules,
        })
    }

    /// Returns a sanitized protocol DTO representing the server ceiling.
    #[must_use]
    pub fn to_dto(&self) -> PermissionsConfigDto {
        self.permissions.to_dto()
    }
}

/// Configuration for session lazy materialization, LRU eviction, Draft TTL, and GC defaults.
#[derive(Debug, Clone)]
pub struct SessionsLifecycleConfig {
    /// Whether `create_session` defaults to `SessionStorage::Draft` when `persistence` is omitted.
    pub lazy_materialize: bool,
    /// Whether LLM-assisted automatic title generation is enabled.
    pub auto_title: bool,
    /// Optional model profile ID used for automatic title generation.
    pub auto_title_model: Option<String>,
    /// Maximum concurrently loaded sessions before LRU eviction of idle unsubscribed sessions.
    pub max_loaded_sessions: usize,
    /// Timeout after which an unsubscribed `Draft` session is automatically dropped (`None` disables).
    pub draft_ttl: Option<Duration>,
    /// Default retention window in days used when `POST /v1/sessions/gc` omits `olderThanDays`.
    pub retention_days: u64,
    /// Soft disk budget in MiB for session storage.
    pub max_disk_mb: u64,
}

impl Default for SessionsLifecycleConfig {
    fn default() -> Self {
        Self {
            lazy_materialize: true,
            auto_title: false,
            auto_title_model: None,
            max_loaded_sessions: rpi_config::DEFAULT_MAX_LOADED_SESSIONS,
            draft_ttl: Some(Duration::from_secs(rpi_config::DEFAULT_DRAFT_TTL_SECONDS)),
            retention_days: rpi_config::DEFAULT_RETENTION_DAYS,
            max_disk_mb: rpi_config::DEFAULT_MAX_DISK_MB,
        }
    }
}

/// Configuration for automatic unloading of idle sessions with zero active subscribers.
#[derive(Debug, Clone)]
pub struct IdleUnloadConfig {
    /// Unload idle sessions after this duration with zero active event subscribers (`None` disables).
    pub idle_timeout: Option<Duration>,
    /// How frequently the background lifecycle task checks for idle sessions.
    pub sweep_interval: Duration,
}

impl Default for IdleUnloadConfig {
    fn default() -> Self {
        Self {
            idle_timeout: None,
            sweep_interval: DEFAULT_IDLE_SWEEP_INTERVAL,
        }
    }
}

/// Complete configuration for constructing [`crate::ServerCore`] and [`crate::HttpServer`].
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// Listener address (loopback TCP, non-loopback TCP with mandatory token, or Unix socket).
    pub listen: ListenAddr,
    /// Authentication token and browser origin policy.
    pub auth: AuthConfig,
    /// Default working directory when `CreateSessionRequest::cwd` is omitted.
    pub default_cwd: PathBuf,
    /// Directory storing persisted Schema v4 session directories (`ses_*/`) via [`rpi_session::SessionStore`].
    pub session_dir: PathBuf,
    /// Optional workspace root allowlist; empty means unrestricted.
    pub allowed_roots: Vec<PathBuf>,
    /// Server-enforced permission ceiling.
    pub policy_ceiling: PolicyCeiling,
    /// Default enabled built-in tools for newly created sessions.
    pub default_builtin_tools: Vec<BuiltinTool>,
    /// Default `maxSteps` budget per run.
    pub default_max_steps: usize,
    /// Default per-step transient model retry count.
    pub default_model_retries: usize,
    /// Default shell command timeout.
    pub default_bash_timeout: Duration,
    /// Default approval deadline when omitted by clients.
    pub default_approval_timeout: Option<Duration>,
    /// Default context byte budget.
    pub default_context_budget: Option<usize>,
    /// Default auto-compaction flag (requires `default_context_budget`).
    pub default_auto_compact: bool,
    /// Optional injected workspace configuration context (`rpi-config`) for per-session
    /// `.rpi/config.toml` resolution, Workspace Trust persistence, and approval rule persistence.
    ///
    /// When `None`, [`crate::ServerCore`] operates strictly in memory without reading or writing
    /// configuration files on disk.
    pub workspace_config: Option<WorkspaceConfig>,
    /// Optional user `$HOME` directory injected for `~/` expansion in compiled session rules.
    pub home_dir: Option<PathBuf>,
    /// Loaded configuration file paths surfaced by `GET /v1/config`.
    pub config_files: Vec<String>,
    /// Global baseline instruction files (`$RPI_HOME/AGENTS.md`) injected into sessions.
    pub global_instruction_files: Vec<PathBuf>,
    /// Global baseline skill directories (`~/.agents/skills`, `$RPI_HOME/skills`) injected before workspace ancestors.
    pub global_skill_directories: Vec<PathBuf>,
    /// Additional skill directories inherited by sessions (highest precedence).
    pub skill_directories: Vec<PathBuf>,
    /// Compiled extensions (such as MCP tool extensions) attached to created/opened sessions.
    pub extensions: Vec<Extension>,
    /// Idle session auto-unload settings.
    pub idle_unload: IdleUnloadConfig,
    /// Session lazy materialization, Draft TTL, LRU eviction, and GC defaults.
    pub sessions: SessionsLifecycleConfig,
    /// Bounded per-session event replay ring buffer capacity (`Last-Event-ID`).
    pub event_replay_capacity: usize,
    /// Bounded broadcast channel capacity for live SSE fan-out.
    pub event_channel_capacity: usize,
}

impl ServerConfig {
    /// Creates a conservative local-only configuration rooted at `default_cwd` with logs in `session_dir`.
    #[must_use]
    pub fn new(default_cwd: impl Into<PathBuf>, session_dir: impl Into<PathBuf>) -> Self {
        Self {
            listen: ListenAddr::default(),
            auth: AuthConfig::default(),
            default_cwd: default_cwd.into(),
            session_dir: session_dir.into(),
            allowed_roots: Vec::new(),
            policy_ceiling: PolicyCeiling::default(),
            default_builtin_tools: BuiltinTool::coding(),
            default_max_steps: DEFAULT_MAX_STEPS,
            default_model_retries: 0,
            default_bash_timeout: Duration::from_secs(120),
            default_approval_timeout: None,
            default_context_budget: None,
            default_auto_compact: false,
            workspace_config: None,
            home_dir: None,
            config_files: Vec::new(),
            global_instruction_files: Vec::new(),
            global_skill_directories: Vec::new(),
            skill_directories: Vec::new(),
            extensions: Vec::new(),
            idle_unload: IdleUnloadConfig::default(),
            sessions: SessionsLifecycleConfig::default(),
            event_replay_capacity: DEFAULT_EVENT_REPLAY_CAPACITY,
            event_channel_capacity: DEFAULT_EVENT_CHANNEL_CAPACITY,
        }
    }

    /// Validates security and runtime invariants before starting the server.
    ///
    /// # Errors
    /// Returns [`StartupError::AuthRequiredForNonLoopback`] if a non-loopback TCP listener has
    /// no valid bearer token, or [`StartupError::InvalidConfig`] for invalid limits/capacities.
    pub fn validate(&self) -> Result<(), StartupError> {
        if let ListenAddr::Tcp(addr) = self.listen
            && !addr.ip().is_loopback()
            && !self.auth.has_valid_token()
        {
            return Err(StartupError::AuthRequiredForNonLoopback(addr));
        }
        if self.default_max_steps == 0 {
            return Err(StartupError::InvalidConfig(
                "default_max_steps must be positive".into(),
            ));
        }
        if self.event_replay_capacity == 0 || self.event_channel_capacity == 0 {
            return Err(StartupError::InvalidConfig(
                "event_replay_capacity and event_channel_capacity must be positive".into(),
            ));
        }
        if self.default_auto_compact && self.default_context_budget.is_none() {
            return Err(StartupError::InvalidConfig(
                "default_auto_compact requires default_context_budget".into(),
            ));
        }
        if self.idle_unload.sweep_interval.is_zero() {
            return Err(StartupError::InvalidConfig(
                "idle_unload.sweep_interval must be positive".into(),
            ));
        }
        if self.sessions.max_loaded_sessions == 0 {
            return Err(StartupError::InvalidConfig(
                "sessions.max_loaded_sessions must be positive".into(),
            ));
        }
        Ok(())
    }

    /// Canonicalizes `requested_cwd` and verifies it resides within [`Self::allowed_roots`] when set.
    ///
    /// # Errors
    /// Returns [`ServerError::WorkspaceNotAllowed`] if `allowed_roots` is non-empty and the
    /// canonicalized directory does not fall inside any allowed root, or [`ServerError::InvalidParameter`]
    /// if the path does not exist or is not a directory.
    pub fn validate_workspace_cwd(&self, requested_cwd: &Path) -> Result<PathBuf, ServerError> {
        let canonical = std::fs::canonicalize(requested_cwd).map_err(|err| {
            ServerError::invalid_param(
                Some("cwd"),
                format!("cannot access cwd `{}`: {err}", requested_cwd.display()),
            )
        })?;
        if !canonical.is_dir() {
            return Err(ServerError::invalid_param(
                Some("cwd"),
                format!("cwd `{}` must be a directory", canonical.display()),
            ));
        }
        if self.allowed_roots.is_empty() {
            return Ok(canonical);
        }
        for root in &self.allowed_roots {
            if let Ok(canonical_root) = std::fs::canonicalize(root)
                && canonical.starts_with(&canonical_root)
            {
                return Ok(canonical);
            }
        }
        Err(ServerError::WorkspaceNotAllowed(
            canonical.display().to_string(),
        ))
    }
}
