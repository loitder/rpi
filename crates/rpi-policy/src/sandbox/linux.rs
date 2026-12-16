//! Linux Bubblewrap (`bwrap`) + Landlock capability probe OS sandbox backend.
//!
//! [`build_bwrap_args`] is a pure cross-platform function so argument assembly and isolation flags
//! are deterministically tested on every target OS.

use crate::{
    error::SandboxError,
    model::SandboxMode,
    sandbox::{
        profile::{
            SandboxAvailability, SandboxExecOutput, SandboxFuture, SandboxProfile, SandboxRuntime,
            ShellExecSpec,
        },
        run_process, run_unsandboxed_bash,
    },
};
use std::path::{Path, PathBuf};

/// Builds the complete `bwrap` argument vector enforcing `profile` for `cmd`.
///
/// Argument ordering guarantees:
/// 1. Root filesystem mounted read-only (`--ro-bind / /`), plus `--dev /dev` and `--proc /proc`.
/// 2. Writable binds (`--bind <p> <p>`) for `profile.writable_paths`.
/// 3. Protected read-only overlays (`--ro-bind <p> <p>`) applied AFTER writable binds so
///    `.git/hooks`, `.git/config`, `.git/HEAD`, and `.rpi` cannot be modified.
/// 4. Sensitive credential directories masked with empty `--tmpfs <p>` mounts.
/// 5. `--unshare-net` whenever `!profile.allow_network`.
/// 6. `--unshare-pid`, `--die-with-parent`, `--chdir <cwd>`, `--`, `/bin/bash --noprofile --norc -c <command>`.
#[must_use]
pub fn build_bwrap_args(cmd: &ShellExecSpec, profile: &SandboxProfile) -> Vec<String> {
    let mut args = vec![
        "--ro-bind".to_owned(),
        "/".to_owned(),
        "/".to_owned(),
        "--dev".to_owned(),
        "/dev".to_owned(),
        "--proc".to_owned(),
        "/proc".to_owned(),
    ];

    // Writable mounts (empty in default ReadOnly unless explicitly escalated via ExtraWritablePath).
    for path in &profile.writable_paths {
        let p = path.to_string_lossy().into_owned();
        args.push("--bind".to_owned());
        args.push(p.clone());
        args.push(p);
    }

    // Protected read-only overlays applied AFTER workspace `--bind` so they override writability.
    for path in &profile.protected_ro_paths {
        let full = if path.is_absolute() {
            path.clone()
        } else {
            profile.workspace_root.join(path)
        };
        let p = full.to_string_lossy().into_owned();
        args.push("--ro-bind".to_owned());
        args.push(p.clone());
        args.push(p);
    }

    // Mask sensitive credential directories with empty tmpfs mounts.
    for path in &profile.denied_read_paths {
        let p = path.to_string_lossy().into_owned();
        args.push("--tmpfs".to_owned());
        args.push(p);
    }

    if !profile.allow_network {
        args.push("--unshare-net".to_owned());
    }

    args.push("--unshare-pid".to_owned());
    args.push("--die-with-parent".to_owned());
    args.push("--chdir".to_owned());
    args.push(cmd.cwd.to_string_lossy().into_owned());
    args.push("--".to_owned());
    args.push("/bin/bash".to_owned());
    args.push("--noprofile".to_owned());
    args.push("--norc".to_owned());
    args.push("-c".to_owned());
    args.push(cmd.command.clone());

    args
}

/// Linux [`SandboxRuntime`] backed by Bubblewrap (`bwrap`) with safe procfs/sysfs capability probes.
#[derive(Debug, Clone, Default)]
pub struct LinuxBwrapRuntime {
    bwrap_override: Option<PathBuf>,
}

impl LinuxBwrapRuntime {
    /// Creates a [`LinuxBwrapRuntime`] that discovers `bwrap` from `PATH`.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            bwrap_override: None,
        }
    }

    /// Creates a [`LinuxBwrapRuntime`] using an explicit `bwrap` binary path (useful for tests).
    #[must_use]
    pub fn with_binary_path(path: impl Into<PathBuf>) -> Self {
        Self {
            bwrap_override: Some(path.into()),
        }
    }

    fn resolve_bwrap_binary(&self) -> Option<PathBuf> {
        if let Some(custom) = &self.bwrap_override {
            return is_executable_file(custom).then(|| custom.clone());
        }
        find_in_path("bwrap")
    }
}

impl SandboxRuntime for LinuxBwrapRuntime {
    fn probe_capabilities(&self) -> SandboxAvailability {
        if !cfg!(target_os = "linux") {
            return SandboxAvailability::Unavailable {
                reason: "Linux bwrap backend is only available on Linux".to_owned(),
            };
        }

        let bwrap_bin = self.resolve_bwrap_binary();
        let userns_disabled = std::fs::read_to_string("/proc/sys/kernel/unprivileged_userns_clone")
            .ok()
            .is_some_and(|val| val.trim() == "0");
        let landlock_detected = std::fs::read_to_string("/sys/kernel/security/lsm")
            .ok()
            .is_some_and(|lsm| lsm.split(',').any(|entry| entry.trim() == "landlock"));

        if let Some(bin) = bwrap_bin
            && !userns_disabled
        {
            let mut notes = vec![format!("verified executable `{}`", bin.display())];
            if landlock_detected {
                notes.push("kernel Landlock LSM also active".to_owned());
            }
            return SandboxAvailability::Full {
                backend: "linux-bwrap".to_owned(),
                notes,
            };
        }

        let failure_reason = if userns_disabled {
            "unprivileged user namespaces are disabled (/proc/sys/kernel/unprivileged_userns_clone = 0)"
        } else {
            "`bwrap` (bubblewrap) executable was not found in PATH"
        };

        if landlock_detected {
            return SandboxAvailability::FilesystemOnly {
                backend: "linux-landlock".to_owned(),
                reason: format!(
                    "{failure_reason}; kernel Landlock LSM is present but provides filesystem-only isolation without network isolation"
                ),
            };
        }

        SandboxAvailability::Unavailable {
            reason: format!(
                "{failure_reason} and kernel Landlock LSM is unavailable; OS sandbox cannot be enforced"
            ),
        }
    }

    fn execute<'a>(
        &'a self,
        cmd: &'a ShellExecSpec,
        profile: &'a SandboxProfile,
    ) -> SandboxFuture<'a, Result<SandboxExecOutput, SandboxError>> {
        let bwrap_bin = self.resolve_bwrap_binary();
        Box::pin(async move {
            if cmd.command.is_empty() {
                return Err(SandboxError::InvalidSpec(
                    "shell command must not be empty".to_owned(),
                ));
            }
            if profile.mode == SandboxMode::Unrestricted {
                return run_unsandboxed_bash(cmd, profile).await;
            }
            let Some(bin) = bwrap_bin else {
                return Err(SandboxError::Unavailable(
                    "`bwrap` (bubblewrap) executable was not found in PATH".to_owned(),
                ));
            };

            // Filter optional overlay targets to existing paths so `bwrap` does not fail when a
            // repository has not created `.git/hooks` or a host lacks `~/.kube`.
            let mut live_profile = profile.clone();
            live_profile.writable_paths.retain(|p| p.exists());
            live_profile.protected_ro_paths.retain(|p| {
                let full = if p.is_absolute() {
                    p.clone()
                } else {
                    profile.workspace_root.join(p)
                };
                full.exists()
            });
            live_profile.denied_read_paths.retain(|p| p.is_dir());

            let args = build_bwrap_args(cmd, &live_profile);
            run_process(&bin, &args, cmd, &live_profile).await
        })
    }
}

fn find_in_path(binary: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}
