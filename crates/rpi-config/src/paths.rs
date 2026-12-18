//! Canonical `$RPI_HOME` directory layout and environment discovery.

use crate::env::canonicalize_best_effort;
use std::path::{Path, PathBuf};

/// Resolves the current user's `$HOME` directory.
#[must_use]
pub fn resolve_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Canonical filesystem layout rooted at `$RPI_HOME` (default `$HOME/.rpi`).
///
/// Centralizes every human-authored config, machine-managed state, session storage,
/// and ephemeral daemon runtime path so no other crate reads `$RPI_HOME` or hardcodes
/// directory layouts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpiHome {
    root: PathBuf,
    home_dir: Option<PathBuf>,
}

impl RpiHome {
    /// Discovers `$RPI_HOME` (falling back to `$HOME/.rpi`) and `$HOME` from process environment.
    #[must_use]
    pub fn discover() -> Option<Self> {
        Self::discover_with(|key| std::env::var_os(key).map(PathBuf::from))
    }

    pub(crate) fn discover_with(env: impl Fn(&str) -> Option<PathBuf>) -> Option<Self> {
        let home_dir = env("HOME").filter(|p| !p.as_os_str().is_empty());
        let root = env("RPI_HOME")
            .filter(|p| !p.as_os_str().is_empty())
            .or_else(|| home_dir.as_ref().map(|h| h.join(".rpi")))?;
        Some(Self { root, home_dir })
    }

    /// Constructs a deterministic [`RpiHome`] with explicit paths and zero environment probing.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>, home_dir: Option<PathBuf>) -> Self {
        Self {
            root: root.into(),
            home_dir,
        }
    }

    /// Root `$RPI_HOME` directory path.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Optional user `$HOME` directory path (used for `~/` expansion and `~/.agents/skills`).
    #[must_use]
    pub fn home_dir(&self) -> Option<&Path> {
        self.home_dir.as_deref()
    }

    /// Human-authored global host configuration (`<rpi_home>/config.toml`).
    #[must_use]
    pub fn config_file(&self) -> PathBuf {
        self.root.join("config.toml")
    }

    /// Machine-managed per-workspace trust and local approval rules (`<rpi_home>/workspaces.toml`).
    #[must_use]
    pub fn workspaces_file(&self) -> PathBuf {
        self.root.join("workspaces.toml")
    }

    /// Default persisted session JSONL directory (`<rpi_home>/sessions`).
    #[must_use]
    pub fn sessions_dir(&self) -> PathBuf {
        self.root.join("sessions")
    }

    /// Ephemeral local daemon runtime directory (`<rpi_home>/run`).
    #[must_use]
    pub fn run_dir(&self) -> PathBuf {
        self.root.join("run")
    }

    /// Local daemon Unix domain socket path (`<rpi_home>/run/rpi.sock`).
    #[must_use]
    pub fn daemon_socket(&self) -> PathBuf {
        self.run_dir().join("rpi.sock")
    }

    /// Local daemon socket URI (`unix://<rpi_home>/run/rpi.sock`).
    #[must_use]
    pub fn daemon_socket_endpoint(&self) -> String {
        format!("unix://{}", self.daemon_socket().display())
    }

    /// Exclusive daemon startup lock file (`<rpi_home>/run/daemon.lock`).
    #[must_use]
    pub fn daemon_lock(&self) -> PathBuf {
        self.run_dir().join("daemon.lock")
    }

    /// Local daemon PID and metadata file (`<rpi_home>/run/daemon.pid`).
    #[must_use]
    pub fn daemon_pid(&self) -> PathBuf {
        self.run_dir().join("daemon.pid")
    }

    /// Background daemon diagnostic log file (`<rpi_home>/run/daemon.log`).
    #[must_use]
    pub fn daemon_log(&self) -> PathBuf {
        self.run_dir().join("daemon.log")
    }

    /// Desktop UI-only local preferences file (`<rpi_home>/desktop.json`).
    #[must_use]
    pub fn desktop_state_file(&self) -> PathBuf {
        self.root.join("desktop.json")
    }

    /// Global baseline instruction files (`<rpi_home>/AGENTS.md`), ordered lowest-to-highest.
    #[must_use]
    pub fn global_instruction_files(&self) -> Vec<PathBuf> {
        vec![self.root.join("AGENTS.md")]
    }

    /// Global baseline skill directories (`~/.agents/skills`, `<rpi_home>/skills`), ordered
    /// lowest-to-highest before workspace ancestors.
    #[must_use]
    pub fn global_skill_directories(&self) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        if let Some(home) = &self.home_dir {
            dirs.push(home.join(".agents").join("skills"));
        }
        dirs.push(self.root.join("skills"));
        dirs
    }

    /// Returns `true` when `<workspace_cwd>/.rpi` resolves to the same directory as `$RPI_HOME`.
    ///
    /// Prevents double-loading `~/.rpi/config.toml` as both `UserGlobal` and `ProjectShared` when
    /// a session runs directly inside `$HOME` (or any directory whose `.rpi` aliases `$RPI_HOME`).
    #[must_use]
    pub fn is_same_config_dir(&self, workspace_cwd: &Path) -> bool {
        canonicalize_best_effort(&workspace_cwd.join(".rpi"))
            == canonicalize_best_effort(&self.root)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn rpi_home_discovers_rpi_home_override_and_home_fallback() {
        let home = RpiHome::discover_with(|k| match k {
            "HOME" => Some(PathBuf::from("/users/alice")),
            _ => None,
        })
        .unwrap();
        assert_eq!(home.root(), Path::new("/users/alice/.rpi"));
        assert_eq!(home.home_dir(), Some(Path::new("/users/alice")));
        assert_eq!(
            home.config_file(),
            PathBuf::from("/users/alice/.rpi/config.toml")
        );
        assert_eq!(
            home.workspaces_file(),
            PathBuf::from("/users/alice/.rpi/workspaces.toml")
        );
        assert_eq!(
            home.sessions_dir(),
            PathBuf::from("/users/alice/.rpi/sessions")
        );
        assert_eq!(
            home.daemon_socket(),
            PathBuf::from("/users/alice/.rpi/run/rpi.sock")
        );
        assert_eq!(
            home.daemon_socket_endpoint(),
            "unix:///users/alice/.rpi/run/rpi.sock"
        );
        assert_eq!(
            home.daemon_lock(),
            PathBuf::from("/users/alice/.rpi/run/daemon.lock")
        );
        assert_eq!(
            home.daemon_pid(),
            PathBuf::from("/users/alice/.rpi/run/daemon.pid")
        );
        assert_eq!(
            home.daemon_log(),
            PathBuf::from("/users/alice/.rpi/run/daemon.log")
        );
        assert_eq!(
            home.desktop_state_file(),
            PathBuf::from("/users/alice/.rpi/desktop.json")
        );
        assert_eq!(
            home.global_skill_directories(),
            vec![
                PathBuf::from("/users/alice/.agents/skills"),
                PathBuf::from("/users/alice/.rpi/skills"),
            ]
        );

        let custom = RpiHome::discover_with(|k| match k {
            "RPI_HOME" => Some(PathBuf::from("/var/lib/rpi")),
            "HOME" => Some(PathBuf::from("/users/alice")),
            _ => None,
        })
        .unwrap();
        assert_eq!(custom.root(), Path::new("/var/lib/rpi"));
        assert_eq!(custom.home_dir(), Some(Path::new("/users/alice")));

        let none = RpiHome::discover_with(|_| None);
        assert!(none.is_none());
    }

    #[test]
    fn is_same_config_dir_detects_home_directory_collision() {
        let tmp = tempfile::tempdir().unwrap();
        let dot_rpi = tmp.path().join(".rpi");
        fs::create_dir_all(&dot_rpi).unwrap();
        let repo = tmp.path().join("project");
        fs::create_dir_all(&repo).unwrap();

        let home = RpiHome::new(&dot_rpi, Some(tmp.path().to_path_buf()));
        assert!(home.is_same_config_dir(tmp.path()));
        assert!(!home.is_same_config_dir(&repo));
    }
}
