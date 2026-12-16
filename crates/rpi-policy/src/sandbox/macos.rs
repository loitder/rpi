//! macOS Seatbelt (`sandbox-exec`) OS sandbox backend.
//!
//! [`render_seatbelt_profile`] is compiled on all targets so profile generation and rule ordering
//! can be thoroughly unit-tested cross-platform.

use crate::{
    error::SandboxError,
    model::SandboxMode,
    sandbox::{
        profile::{
            SandboxAvailability, SandboxExecOutput, SandboxFuture, SandboxProfile, SandboxRuntime,
            ShellExecSpec, best_effort_canonicalize,
        },
        run_process, run_unsandboxed_bash,
    },
};
use std::{
    fmt::Write as _,
    io::Write as _,
    path::{Path, PathBuf},
};

/// Default absolute path to the macOS Seatbelt wrapper binary.
pub const SANDBOX_EXEC_PATH: &str = "/usr/bin/sandbox-exec";

/// Base system directories granted read-only access inside macOS Seatbelt profiles so standard
/// shells and toolchains can load dynamic libraries and utilities.
const MACOS_SYSTEM_READ_PATHS: &[&str] = &[
    "/usr",
    "/bin",
    "/sbin",
    "/System",
    "/Library",
    "/opt/homebrew",
    "/opt/local",
    "/Applications",
    "/dev",
    "/etc",
    "/private/etc",
    "/var/db",
    "/private/var/db",
    "/var/select",
    "/private/var/select",
    "/var/run",
    "/private/var/run",
];

/// Renders a macOS Seatbelt (`.sb`) policy string from `profile`.
///
/// # Seatbelt Precedence Semantics
/// In macOS Seatbelt profiles, **later matching rules override earlier ones**.
/// Therefore this renderer emits rules in strict order:
/// 1. `(version 1)` and `(deny default)`
/// 2. Base process/IPC/mach/sysctl/metadata operations
/// 3. `(allow file-read* ...)` for system paths, workspace, readable paths, and writable roots
/// 4. `(allow file-write* ...)` for `/dev/null`, `/dev/tty`, `/dev/zero`, and allowed writable paths
/// 5. `(allow network*)` or `(deny network*)`
/// 6. High-priority `(deny file-write* ...)` for all `protected_ro_paths` (`.git/hooks`, `.git/config`, `.git/HEAD`, `.rpi`)
/// 7. Highest-priority `(deny file-read* file-write* ...)` for all `denied_read_paths` (`~/.ssh`, `~/.aws`, `~/.gnupg`, `~/.kube`)
#[must_use]
pub fn render_seatbelt_profile(profile: &SandboxProfile) -> String {
    let mut sb = String::with_capacity(2048);
    sb.push_str("(version 1)\n");
    sb.push_str("(deny default)\n\n");

    // Base non-filesystem / metadata operations required by `/bin/bash` and standard tools.
    sb.push_str("; Base OS runtime permissions\n");
    sb.push_str("(allow process*)\n");
    sb.push_str("(allow signal)\n");
    sb.push_str("(allow sysctl-read)\n");
    sb.push_str("(allow mach*)\n");
    sb.push_str("(allow ipc*)\n");
    sb.push_str("(allow pseudo-tty)\n");
    sb.push_str("(allow file-ioctl)\n");
    sb.push_str("(allow file-map-executable)\n");
    sb.push_str("(allow file-read-metadata)\n");
    sb.push_str("(allow file-read-xattr)\n");
    sb.push_str("(allow file-read* (literal \"/\"))\n\n");

    // 1. Read permissions: system directories + workspace + readable_paths + writable_paths.
    sb.push_str("; Allowed read paths\n");
    let mut read_targets = Vec::new();
    for sys in MACOS_SYSTEM_READ_PATHS {
        push_unique_str(&mut read_targets, (*sys).to_owned());
    }
    for path in std::iter::once(&profile.workspace_root)
        .chain(profile.readable_paths.iter())
        .chain(profile.writable_paths.iter())
    {
        for variant in expand_macos_path_variants(path) {
            push_unique_str(&mut read_targets, variant);
        }
    }
    for target in &read_targets {
        let escaped = escape_seatbelt_string(target);
        let _ = writeln!(
            sb,
            "(allow file-read* (subpath \"{escaped}\") (literal \"{escaped}\"))"
        );
    }
    sb.push('\n');

    // 2. Write permissions: character devices + mode-permitted writable paths.
    sb.push_str("; Allowed write paths\n");
    sb.push_str(
        "(allow file-write* (literal \"/dev/null\") (literal \"/dev/tty\") (literal \"/dev/zero\") (subpath \"/dev/fd\"))\n",
    );
    let mut write_targets = Vec::new();
    match &profile.mode {
        SandboxMode::WorkspaceWrite(_) | SandboxMode::Unrestricted => {
            for path in &profile.writable_paths {
                for variant in expand_macos_path_variants(path) {
                    push_unique_str(&mut write_targets, variant);
                }
            }
        }
        SandboxMode::ReadOnly => {
            // In ReadOnly mode, `writable_paths` is empty by default; if populated via one-shot
            // `ExtraWritablePath` escalation, allow ONLY those explicitly escalated paths.
            for path in &profile.writable_paths {
                for variant in expand_macos_path_variants(path) {
                    push_unique_str(&mut write_targets, variant);
                }
            }
        }
    }
    for target in &write_targets {
        let escaped = escape_seatbelt_string(target);
        let _ = writeln!(
            sb,
            "(allow file-write* (subpath \"{escaped}\") (literal \"{escaped}\"))"
        );
    }
    sb.push('\n');

    // 3. Network policy.
    sb.push_str("; Network policy\n");
    if profile.allow_network {
        sb.push_str("(allow network*)\n\n");
    } else {
        sb.push_str("(deny network*)\n\n");
    }

    // 4. Protected read-only paths MUST appear AFTER all `(allow file-write* ...)`.
    sb.push_str("; Protected read-only paths (overrides earlier file-write* allows)\n");
    let mut protected_targets = Vec::new();
    for path in &profile.protected_ro_paths {
        let full = if path.is_absolute() {
            path.clone()
        } else {
            profile.workspace_root.join(path)
        };
        for variant in expand_macos_path_variants(&full) {
            push_unique_str(&mut protected_targets, variant);
        }
    }
    for target in &protected_targets {
        let escaped = escape_seatbelt_string(target);
        let _ = writeln!(
            sb,
            "(deny file-write* (subpath \"{escaped}\") (literal \"{escaped}\"))"
        );
    }
    sb.push('\n');

    // 5. Sensitive denied-read paths MUST appear LAST so they override every earlier allow.
    sb.push_str("; Denied sensitive paths (overrides all earlier read/write allows)\n");
    let mut denied_targets = Vec::new();
    for path in &profile.denied_read_paths {
        for variant in expand_macos_path_variants(path) {
            push_unique_str(&mut denied_targets, variant);
        }
    }
    for target in &denied_targets {
        let escaped = escape_seatbelt_string(target);
        let _ = writeln!(
            sb,
            "(deny file-read* file-write* (subpath \"{escaped}\") (literal \"{escaped}\"))"
        );
    }

    sb
}

/// macOS Seatbelt [`SandboxRuntime`] backed by `/usr/bin/sandbox-exec`.
#[derive(Debug, Clone)]
pub struct MacOsSeatbeltRuntime {
    sandbox_exec_path: PathBuf,
}

impl MacOsSeatbeltRuntime {
    /// Creates a [`MacOsSeatbeltRuntime`] using `/usr/bin/sandbox-exec`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            sandbox_exec_path: PathBuf::from(SANDBOX_EXEC_PATH),
        }
    }

    /// Creates a [`MacOsSeatbeltRuntime`] with a custom `sandbox-exec` binary path (useful for tests).
    #[must_use]
    pub fn with_binary_path(path: impl Into<PathBuf>) -> Self {
        Self {
            sandbox_exec_path: path.into(),
        }
    }
}

impl Default for MacOsSeatbeltRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl SandboxRuntime for MacOsSeatbeltRuntime {
    fn probe_capabilities(&self) -> SandboxAvailability {
        if !cfg!(target_os = "macos") {
            return SandboxAvailability::Unavailable {
                reason: "macOS Seatbelt backend is only available on macOS".to_owned(),
            };
        }
        if is_executable_file(&self.sandbox_exec_path) {
            SandboxAvailability::Full {
                backend: "macos-seatbelt".to_owned(),
                notes: vec![format!(
                    "verified executable `{}`",
                    self.sandbox_exec_path.display()
                )],
            }
        } else {
            SandboxAvailability::Unavailable {
                reason: format!(
                    "macOS Seatbelt binary `{}` not found or not executable",
                    self.sandbox_exec_path.display()
                ),
            }
        }
    }

    fn execute<'a>(
        &'a self,
        cmd: &'a ShellExecSpec,
        profile: &'a SandboxProfile,
    ) -> SandboxFuture<'a, Result<SandboxExecOutput, SandboxError>> {
        let sandbox_exec_path = self.sandbox_exec_path.clone();
        Box::pin(async move {
            if cmd.command.is_empty() {
                return Err(SandboxError::InvalidSpec(
                    "shell command must not be empty".to_owned(),
                ));
            }
            if profile.mode == SandboxMode::Unrestricted {
                return run_unsandboxed_bash(cmd, profile).await;
            }
            if !is_executable_file(&sandbox_exec_path) {
                return Err(SandboxError::Unavailable(format!(
                    "macOS Seatbelt binary `{}` not found or not executable",
                    sandbox_exec_path.display()
                )));
            }

            validate_profile_paths(profile)?;

            // Ensure `cmd.cwd` is also readable inside the profile so `/bin/bash` can chdir cleanly.
            let mut effective_profile = profile.clone();
            let canonical_cwd = best_effort_canonicalize(&cmd.cwd);
            if !effective_profile.readable_paths.contains(&canonical_cwd) {
                effective_profile.readable_paths.push(canonical_cwd);
            }

            let rendered = render_seatbelt_profile(&effective_profile);
            let mut temp_sb = tempfile::Builder::new()
                .prefix("rpi-seatbelt-")
                .suffix(".sb")
                .tempfile()
                .map_err(|source| SandboxError::Io {
                    context: "create temporary Seatbelt profile".to_owned(),
                    source,
                })?;
            temp_sb
                .write_all(rendered.as_bytes())
                .and_then(|()| temp_sb.flush())
                .map_err(|source| SandboxError::Io {
                    context: "write temporary Seatbelt profile".to_owned(),
                    source,
                })?;

            let sb_path_str = temp_sb
                .path()
                .to_str()
                .ok_or_else(|| {
                    SandboxError::ProfileRender(
                        "temporary Seatbelt profile path is not valid UTF-8".to_owned(),
                    )
                })?
                .to_owned();

            let args = vec![
                "-f".to_owned(),
                sb_path_str,
                "--".to_owned(),
                "/bin/bash".to_owned(),
                "--noprofile".to_owned(),
                "--norc".to_owned(),
                "-c".to_owned(),
                cmd.command.clone(),
            ];

            // `temp_sb` remains alive until `run_process` completes, then drops and deletes the file.
            let result = run_process(&sandbox_exec_path, &args, cmd, &effective_profile).await;
            drop(temp_sb);
            result
        })
    }
}

/// Validates that no path in `profile` contains NUL or line-break control characters that could
/// corrupt a Seatbelt `.sb` document.
fn validate_profile_paths(profile: &SandboxProfile) -> Result<(), SandboxError> {
    let all_paths = std::iter::once(&profile.workspace_root)
        .chain(profile.readable_paths.iter())
        .chain(profile.writable_paths.iter())
        .chain(profile.denied_read_paths.iter())
        .chain(profile.protected_ro_paths.iter());

    for path in all_paths {
        let s = path.to_string_lossy();
        if s.contains('\0') || s.contains('\n') || s.contains('\r') {
            return Err(SandboxError::ProfileRender(format!(
                "path `{}` contains forbidden control characters",
                path.display()
            )));
        }
    }
    Ok(())
}

/// Escapes backslashes, double quotes, and control characters for Scheme string literals in `.sb`.
fn escape_seatbelt_string(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' | '\r' | '\0' => {}
            other => out.push(other),
        }
    }
    out
}

/// Expands a path into its canonicalized form plus macOS `/private/{var,tmp,etc}` symlink aliases
/// so rules match identically whether accessed via `/var/...` or `/private/var/...`.
fn expand_macos_path_variants(path: &Path) -> Vec<String> {
    let mut variants = Vec::new();
    let canon = best_effort_canonicalize(path);
    for candidate in [path, canon.as_path()] {
        let raw = candidate.to_string_lossy().into_owned();
        if raw.is_empty() {
            continue;
        }
        let trimmed = raw.trim_end_matches('/');
        let normalized = if trimmed.is_empty() { "/" } else { trimmed };
        push_unique_str(&mut variants, normalized.to_owned());

        for (short, priv_prefix) in [
            ("/var", "/private/var"),
            ("/tmp", "/private/tmp"),
            ("/etc", "/private/etc"),
        ] {
            if normalized == short {
                push_unique_str(&mut variants, priv_prefix.to_owned());
            } else if let Some(rest) = normalized.strip_prefix(&format!("{short}/")) {
                push_unique_str(&mut variants, format!("{priv_prefix}/{rest}"));
            } else if normalized == priv_prefix {
                push_unique_str(&mut variants, short.to_owned());
            } else if let Some(rest) = normalized.strip_prefix(&format!("{priv_prefix}/")) {
                push_unique_str(&mut variants, format!("{short}/{rest}"));
            }
        }
    }
    variants
}

fn push_unique_str(list: &mut Vec<String>, item: String) {
    if !list.contains(&item) {
        list.push(item);
    }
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
