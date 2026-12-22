//! Platform-independent OS sandbox profile compiler, capability probing, and runtime trait.

use crate::{
    error::SandboxError,
    model::{SandboxMode, WorkspaceWriteConfig},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fmt,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::Duration,
};

/// Default wall-clock timeout applied by [`ShellExecSpec::new`].
pub const DEFAULT_SHELL_TIMEOUT: Duration = Duration::from_secs(60);

/// Default combined stdout/stderr capture limit applied by [`ShellExecSpec::new`].
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 256 * 1024;

/// Built-in list of high-value secret environment variable names scrubbed when
/// [`SandboxProfileBuilder::with_default_secret_env_scrub`] is enabled.
pub const DEFAULT_SECRET_ENV_SCRUB_KEYS: &[&str] = &[
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "NPM_TOKEN",
    "CARGO_REGISTRY_TOKEN",
];

/// Default workspace-relative paths always protected read-only inside sandboxes.
const DEFAULT_PROTECTED_RO_REL: &[&str] = &[".git/hooks", ".git/config", ".git/HEAD", ".rpi"];

/// Default home-relative sensitive credential directories masked from sandboxed processes.
const DEFAULT_DENIED_HOME_REL: &[&str] = &[".ssh", ".aws", ".gnupg", ".kube"];

/// Boxed future type returned by object-safe [`SandboxRuntime`] methods.
pub type SandboxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Specific OS sandbox capability that was denied or requested for one-shot escalation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SandboxCapability {
    /// Allow outbound network access for a single command invocation.
    NetworkAccess,
    /// Allow write (and read) access to an additional path for a single command invocation.
    ExtraWritablePath(PathBuf),
    /// Allow read access to an additional path for a single command invocation.
    ExtraReadablePath(PathBuf),
    /// Execute a single command without OS sandbox restrictions.
    UnrestrictedExecution,
}

impl fmt::Display for SandboxCapability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NetworkAccess => f.write_str("network_access"),
            Self::ExtraWritablePath(path) => {
                write!(f, "extra_writable_path({})", path.display())
            }
            Self::ExtraReadablePath(path) => {
                write!(f, "extra_readable_path({})", path.display())
            }
            Self::UnrestrictedExecution => f.write_str("unrestricted_execution"),
        }
    }
}

/// Host OS sandbox backend capability probe result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SandboxAvailability {
    /// Both filesystem and network isolation are enforced at the OS level.
    Full {
        /// Platform backend name (for example `"macos-seatbelt"` or `"linux-bwrap"`).
        backend: String,
        /// Additional diagnostic notes about the detected host environment.
        notes: Vec<String>,
    },
    /// Only filesystem isolation is available; outbound network is NOT isolated.
    FilesystemOnly {
        /// Platform backend name (for example `"linux-landlock"`).
        backend: String,
        /// Explanation of why network isolation is unavailable.
        reason: String,
    },
    /// No OS sandbox backend can be enforced on this host.
    Unavailable {
        /// Human-readable reason explaining why OS sandboxing is unavailable.
        reason: String,
    },
}

impl SandboxAvailability {
    /// Returns `true` ONLY when full filesystem + network OS isolation is enforced.
    #[must_use]
    pub const fn is_enforced_with_network_isolation(&self) -> bool {
        matches!(self, Self::Full { .. })
    }
}

/// Structured evidence describing an operation blocked by the OS sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxViolation {
    /// Capability inferred to have caused the OS sandbox denial.
    pub capability: SandboxCapability,
    /// Human-readable summary suitable for approval prompts and model feedback.
    pub reason: String,
    /// Raw stderr or kernel diagnostic snippet supporting this classification.
    pub raw_evidence: String,
}

/// Parameters describing a single shell command executed via [`SandboxRuntime`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellExecSpec {
    /// Shell command string executed via `/bin/bash --noprofile --norc -c`.
    pub command: String,
    /// Working directory in which the command executes.
    pub cwd: PathBuf,
    /// Maximum wall-clock duration before the process group is terminated.
    pub timeout: Duration,
    /// Explicit environment variables merged on top of the host environment prior to scrubbing.
    pub env: BTreeMap<String, String>,
    /// Maximum combined stdout + stderr bytes retained in memory.
    pub max_output_bytes: usize,
}

impl ShellExecSpec {
    /// Creates a [`ShellExecSpec`] with sensible default timeout and output byte limits.
    #[must_use]
    pub fn new(command: impl Into<String>, cwd: impl Into<PathBuf>) -> Self {
        Self {
            command: command.into(),
            cwd: cwd.into(),
            timeout: DEFAULT_SHELL_TIMEOUT,
            env: BTreeMap::new(),
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
        }
    }

    /// Overrides the execution wall-clock timeout.
    #[must_use]
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Replaces the additional environment variable map merged before scrubbing.
    #[must_use]
    pub fn with_env(mut self, env: BTreeMap<String, String>) -> Self {
        self.env = env;
        self
    }

    /// Overrides the combined stdout/stderr capture limit in bytes.
    #[must_use]
    pub const fn with_max_output_bytes(mut self, max_output_bytes: usize) -> Self {
        self.max_output_bytes = max_output_bytes;
        self
    }

    /// Overrides the combined stdout/stderr stream hard cap in bytes.
    #[must_use]
    pub const fn with_stream_cap_bytes(mut self, stream_cap_bytes: usize) -> Self {
        self.max_output_bytes = stream_cap_bytes;
        self
    }
}

/// Captured output and violation diagnostics from a [`SandboxRuntime::execute`] invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxExecOutput {
    /// Process exit status code (`-1` when killed by signal, timeout, or cancellation).
    pub exit_code: i32,
    /// Captured stdout bytes (bounded by `max_output_bytes`).
    pub stdout: Vec<u8>,
    /// Captured stderr bytes (bounded by `max_output_bytes`).
    pub stderr: Vec<u8>,
    /// `true` when the subprocess exceeded [`ShellExecSpec::timeout`].
    pub timed_out: bool,
    /// `true` when execution was cancelled before completion.
    pub cancelled: bool,
    /// Structured violation detected when the OS sandbox blocked an operation.
    pub violation: Option<SandboxViolation>,
}

/// Platform-independent compiled OS sandbox policy intermediate representation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxProfile {
    /// Active [`SandboxMode`] governing default filesystem/network isolation.
    pub mode: SandboxMode,
    /// Canonicalized workspace root directory.
    pub workspace_root: PathBuf,
    /// Explicit additional readable paths beyond system defaults.
    pub readable_paths: Vec<PathBuf>,
    /// Writable directory/file roots allowed inside the sandbox.
    pub writable_paths: Vec<PathBuf>,
    /// Sensitive paths explicitly denied both read and write access (e.g. `~/.ssh`, `~/.aws`).
    pub denied_read_paths: Vec<PathBuf>,
    /// Workspace or system paths forced read-only even inside `WorkspaceWrite` (e.g. `.git/hooks`).
    pub protected_ro_paths: Vec<PathBuf>,
    /// Whether outbound network connections are permitted.
    pub allow_network: bool,
    /// Environment variable keys scrubbed from the child process environment.
    pub env_scrub_keys: Vec<String>,
}

impl SandboxProfile {
    /// Returns a cloned one-shot [`SandboxProfile`] with ONLY `cap` expanded.
    ///
    /// Does not mutate `self`, ensuring base sandbox invariants remain intact for subsequent calls.
    #[must_use]
    pub fn with_escalation(&self, cap: &SandboxCapability) -> Self {
        let mut escalated = self.clone();
        match cap {
            SandboxCapability::NetworkAccess => {
                escalated.allow_network = true;
                if let SandboxMode::WorkspaceWrite(ref mut cfg) = escalated.mode {
                    cfg.network_access = true;
                }
            }
            SandboxCapability::ExtraWritablePath(path) => {
                let resolved = best_effort_canonicalize(path);
                push_unique(&mut escalated.writable_paths, resolved.clone());
                push_unique(&mut escalated.readable_paths, resolved.clone());
                if resolved != *path {
                    push_unique(&mut escalated.writable_paths, path.clone());
                    push_unique(&mut escalated.readable_paths, path.clone());
                }
                // Remove exact target from protected_ro_paths ONLY if explicitly escalated.
                escalated
                    .protected_ro_paths
                    .retain(|p| p != path && p != &resolved);
            }
            SandboxCapability::ExtraReadablePath(path) => {
                let resolved = best_effort_canonicalize(path);
                push_unique(&mut escalated.readable_paths, resolved.clone());
                if resolved != *path {
                    push_unique(&mut escalated.readable_paths, path.clone());
                }
                escalated
                    .denied_read_paths
                    .retain(|p| p != path && p != &resolved);
            }
            SandboxCapability::UnrestrictedExecution => {
                escalated.mode = SandboxMode::Unrestricted;
                escalated.allow_network = true;
            }
        }
        escalated
    }
}

/// Builder compiling a canonical [`SandboxProfile`] from [`SandboxMode`] and workspace paths.
#[derive(Debug, Clone)]
pub struct SandboxProfileBuilder {
    mode: SandboxMode,
    workspace_root: PathBuf,
    home_dir: Option<PathBuf>,
    readable_paths: Vec<PathBuf>,
    writable_paths: Vec<PathBuf>,
    denied_read_paths: Vec<PathBuf>,
    protected_ro_paths: Vec<PathBuf>,
    env_scrub_keys: Vec<String>,
}

impl SandboxProfileBuilder {
    /// Starts building a [`SandboxProfile`] for `mode` and `workspace_root`.
    ///
    /// Automatically discovers the current user's `HOME` directory (which may be overridden or
    /// cleared via [`Self::with_home_dir`]).
    #[must_use]
    pub fn new(mode: SandboxMode, workspace_root: impl Into<PathBuf>) -> Self {
        let home_dir = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        Self {
            mode,
            workspace_root: workspace_root.into(),
            home_dir,
            readable_paths: Vec::new(),
            writable_paths: Vec::new(),
            denied_read_paths: Vec::new(),
            protected_ro_paths: Vec::new(),
            env_scrub_keys: Vec::new(),
        }
    }

    /// Overrides the home directory used to derive default sensitive `denied_read_paths`.
    #[must_use]
    pub fn with_home_dir(mut self, home_dir: Option<PathBuf>) -> Self {
        self.home_dir = home_dir;
        self
    }

    /// Appends additional readable paths to the profile.
    #[must_use]
    pub fn with_readable_paths(mut self, paths: impl IntoIterator<Item = PathBuf>) -> Self {
        self.readable_paths.extend(paths);
        self
    }

    /// Appends a single readable path to the profile.
    #[must_use]
    pub fn add_readable_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.readable_paths.push(path.into());
        self
    }

    /// Appends additional writable paths to the profile.
    #[must_use]
    pub fn with_writable_paths(mut self, paths: impl IntoIterator<Item = PathBuf>) -> Self {
        self.writable_paths.extend(paths);
        self
    }

    /// Appends a single writable path to the profile.
    #[must_use]
    pub fn add_writable_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.writable_paths.push(path.into());
        self
    }

    /// Appends additional paths denied both read and write access.
    #[must_use]
    pub fn with_denied_read_paths(mut self, paths: impl IntoIterator<Item = PathBuf>) -> Self {
        self.denied_read_paths.extend(paths);
        self
    }

    /// Appends a single path denied both read and write access.
    #[must_use]
    pub fn add_denied_read_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.denied_read_paths.push(path.into());
        self
    }

    /// Appends additional paths forced read-only even inside `WorkspaceWrite`.
    #[must_use]
    pub fn with_protected_ro_paths(mut self, paths: impl IntoIterator<Item = PathBuf>) -> Self {
        self.protected_ro_paths.extend(paths);
        self
    }

    /// Appends a single path forced read-only even inside `WorkspaceWrite`.
    #[must_use]
    pub fn add_protected_ro_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.protected_ro_paths.push(path.into());
        self
    }

    /// Appends explicit environment variable keys to scrub from sandboxed child processes.
    #[must_use]
    pub fn with_env_scrub_keys(mut self, keys: impl IntoIterator<Item = String>) -> Self {
        self.env_scrub_keys.extend(keys);
        self
    }

    /// Enables scrubbing of [`DEFAULT_SECRET_ENV_SCRUB_KEYS`] from sandboxed child processes.
    #[must_use]
    pub fn with_default_secret_env_scrub(mut self) -> Self {
        for key in DEFAULT_SECRET_ENV_SCRUB_KEYS {
            if !self.env_scrub_keys.iter().any(|existing| existing == key) {
                self.env_scrub_keys.push((*key).to_owned());
            }
        }
        self
    }

    /// Compiles and canonicalizes the final [`SandboxProfile`].
    #[must_use]
    pub fn build(self) -> SandboxProfile {
        let workspace_root = best_effort_canonicalize(&self.workspace_root);

        let mut readable_paths = Vec::new();
        push_unique(&mut readable_paths, workspace_root.clone());
        for p in self.readable_paths {
            let resolved = resolve_against_workspace(&workspace_root, &p);
            push_unique(&mut readable_paths, resolved);
        }

        let mut writable_paths = Vec::new();
        let mut protected_ro_paths = Vec::new();

        // Mandatory protected read-only paths inside workspace.
        for rel in DEFAULT_PROTECTED_RO_REL {
            let joined = workspace_root.join(rel);
            push_unique(&mut protected_ro_paths, best_effort_canonicalize(&joined));
        }

        let allow_network = match &self.mode {
            SandboxMode::ReadOnly => false,
            SandboxMode::WorkspaceWrite(WorkspaceWriteConfig {
                network_access,
                extra_writable_roots,
                protected_readonly,
            }) => {
                push_unique(&mut writable_paths, workspace_root.clone());
                for root in extra_writable_roots {
                    let resolved = resolve_against_workspace(&workspace_root, root);
                    push_unique(&mut writable_paths, resolved.clone());
                    push_unique(&mut readable_paths, resolved);
                }
                for ro in protected_readonly {
                    let resolved = resolve_against_workspace(&workspace_root, ro);
                    push_unique(&mut protected_ro_paths, resolved);
                }
                *network_access
            }
            SandboxMode::Unrestricted => {
                push_unique(&mut writable_paths, workspace_root.clone());
                true
            }
        };

        for p in self.writable_paths {
            let resolved = resolve_against_workspace(&workspace_root, &p);
            push_unique(&mut writable_paths, resolved.clone());
            push_unique(&mut readable_paths, resolved);
        }

        for p in self.protected_ro_paths {
            let resolved = resolve_against_workspace(&workspace_root, &p);
            push_unique(&mut protected_ro_paths, resolved);
        }

        let mut denied_read_paths = Vec::new();
        if let Some(home) = &self.home_dir {
            let canonical_home = best_effort_canonicalize(home);
            for rel in DEFAULT_DENIED_HOME_REL {
                let joined = canonical_home.join(rel);
                push_unique(&mut denied_read_paths, best_effort_canonicalize(&joined));
            }
        }
        for p in self.denied_read_paths {
            let resolved = resolve_against_workspace(&workspace_root, &p);
            push_unique(&mut denied_read_paths, resolved);
        }

        let mut env_scrub_keys = Vec::new();
        for key in self.env_scrub_keys {
            if !env_scrub_keys.contains(&key) {
                env_scrub_keys.push(key);
            }
        }

        SandboxProfile {
            mode: self.mode,
            workspace_root,
            readable_paths,
            writable_paths,
            denied_read_paths,
            protected_ro_paths,
            allow_network,
            env_scrub_keys,
        }
    }
}

/// Returns a filtered copy of `base_env` with every key listed in `profile.env_scrub_keys` removed.
#[must_use]
pub fn scrub_env<I>(base_env: I, profile: &SandboxProfile) -> BTreeMap<String, String>
where
    I: IntoIterator<Item = (String, String)>,
{
    base_env
        .into_iter()
        .filter(|(key, _)| !profile.env_scrub_keys.iter().any(|scrub| scrub == key))
        .collect()
}

/// Object-safe platform abstraction for probing and executing commands inside an OS sandbox.
pub trait SandboxRuntime: Send + Sync + fmt::Debug {
    /// Probes host OS sandbox support without modifying system state.
    fn probe_capabilities(&self) -> SandboxAvailability;

    /// Executes `cmd` under `profile`, capturing bounded stdout/stderr and any sandbox violation.
    fn execute<'a>(
        &'a self,
        cmd: &'a ShellExecSpec,
        profile: &'a SandboxProfile,
    ) -> SandboxFuture<'a, Result<SandboxExecOutput, SandboxError>>;
}

/// Fallback [`SandboxRuntime`] used on platforms without a native OS sandbox backend.
#[derive(Debug, Clone)]
pub struct UnavailableSandboxRuntime {
    reason: String,
}

impl UnavailableSandboxRuntime {
    /// Creates an [`UnavailableSandboxRuntime`] reporting `reason`.
    #[must_use]
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

impl Default for UnavailableSandboxRuntime {
    fn default() -> Self {
        Self::new(format!(
            "OS sandbox backend is not implemented for target OS `{}`",
            std::env::consts::OS
        ))
    }
}

impl SandboxRuntime for UnavailableSandboxRuntime {
    fn probe_capabilities(&self) -> SandboxAvailability {
        SandboxAvailability::Unavailable {
            reason: self.reason.clone(),
        }
    }

    fn execute<'a>(
        &'a self,
        cmd: &'a ShellExecSpec,
        profile: &'a SandboxProfile,
    ) -> SandboxFuture<'a, Result<SandboxExecOutput, SandboxError>> {
        let reason = self.reason.clone();
        Box::pin(async move {
            if profile.mode == SandboxMode::Unrestricted {
                return crate::sandbox::run_unsandboxed_bash(cmd, profile).await;
            }
            Err(SandboxError::Unavailable(reason))
        })
    }
}

/// Returns the default platform [`SandboxRuntime`] for the current host OS.
#[must_use]
pub fn default_sandbox_runtime() -> Arc<dyn SandboxRuntime> {
    #[cfg(target_os = "macos")]
    {
        Arc::new(crate::sandbox::macos::MacOsSeatbeltRuntime::new())
    }
    #[cfg(target_os = "linux")]
    {
        Arc::new(crate::sandbox::linux::LinuxBwrapRuntime::new())
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Arc::new(UnavailableSandboxRuntime::default())
    }
}

/// Best-effort canonicalization that resolves existing ancestors for not-yet-created paths.
pub(crate) fn best_effort_canonicalize(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    let mut existing = path;
    let mut tail: Vec<&std::ffi::OsStr> = Vec::new();
    while let Some(parent) = existing.parent() {
        if let Some(name) = existing.file_name() {
            tail.push(name);
        }
        if parent.as_os_str().is_empty() {
            break;
        }
        if let Ok(canon_parent) = std::fs::canonicalize(parent) {
            let mut result = canon_parent;
            for component in tail.into_iter().rev() {
                result.push(component);
            }
            return result;
        }
        existing = parent;
    }
    path.to_path_buf()
}

fn resolve_against_workspace(workspace_root: &Path, path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        workspace_root.join(path)
    };
    best_effort_canonicalize(&abs)
}

fn push_unique(list: &mut Vec<PathBuf>, path: PathBuf) {
    if !list.contains(&path) {
        list.push(path);
    }
}
