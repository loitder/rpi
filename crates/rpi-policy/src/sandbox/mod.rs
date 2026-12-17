//! OS-level sandbox runtimes and profile compilation.
//!
//! - [`profile`]: platform-independent [`SandboxProfile`], [`SandboxProfileBuilder`],
//!   [`SandboxCapability`], [`SandboxAvailability`], [`ShellExecSpec`], [`SandboxExecOutput`],
//!   environment scrubbing, and the object-safe [`SandboxRuntime`] trait.
//! - [`macos`]: macOS Seatbelt (`.sb`) profile renderer and `/usr/bin/sandbox-exec` runtime.
//! - [`linux`]: Linux Bubblewrap (`bwrap`) argument builder and procfs/sysfs capability probe.

pub mod linux;
pub mod macos;
pub mod profile;

pub use linux::{LinuxBwrapRuntime, build_bwrap_args};
pub use macos::{MacOsSeatbeltRuntime, SANDBOX_EXEC_PATH, render_seatbelt_profile};
pub use profile::{
    DEFAULT_MAX_OUTPUT_BYTES, DEFAULT_SECRET_ENV_SCRUB_KEYS, DEFAULT_SHELL_TIMEOUT,
    SandboxAvailability, SandboxCapability, SandboxExecOutput, SandboxFuture, SandboxProfile,
    SandboxProfileBuilder, SandboxRuntime, SandboxViolation, ShellExecSpec,
    UnavailableSandboxRuntime, default_sandbox_runtime, scrub_env,
};

/// Classifies a non-zero sandboxed command exit into a structured [`SandboxViolation`] when
/// stderr evidence indicates an OS sandbox denial (Seatbelt / bwrap EPERM / EACCES / EROFS / network).
#[must_use]
pub fn classify_sandbox_violation(
    exit_code: i32,
    stderr: &str,
    profile: &SandboxProfile,
) -> Option<SandboxViolation> {
    if exit_code == 0 || matches!(profile.mode, crate::model::SandboxMode::Unrestricted) {
        return None;
    }
    let lower = stderr.to_ascii_lowercase();
    let snippet: String = stderr.trim().chars().take(240).collect();

    let is_network = lower.contains("could not resolve host")
        || lower.contains("temporary failure in name resolution")
        || lower.contains("network is unreachable")
        || lower.contains("operation not permitted")
            && (lower.contains("connect") || lower.contains("socket") || lower.contains("curl"));
    if is_network && !profile.allow_network {
        return Some(SandboxViolation {
            capability: SandboxCapability::NetworkAccess,
            reason: "outbound network access blocked by OS sandbox".to_owned(),
            raw_evidence: snippet,
        });
    }

    let is_write_denied = lower.contains("read-only file system")
        || lower.contains("operation not permitted")
        || lower.contains("permission denied");
    if is_write_denied {
        return Some(SandboxViolation {
            capability: SandboxCapability::UnrestrictedExecution,
            reason: "filesystem or operation blocked by OS sandbox".to_owned(),
            raw_evidence: snippet,
        });
    }

    None
}

use crate::error::SandboxError;
use std::{path::Path, process::Stdio};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};

/// Executes `/bin/bash --noprofile --norc -c <command>` directly without OS sandboxing while
/// still enforcing environment scrubbing, timeout, process-group cleanup, and bounded output.
pub(crate) async fn run_unsandboxed_bash(
    cmd: &ShellExecSpec,
    profile: &SandboxProfile,
) -> Result<SandboxExecOutput, SandboxError> {
    if cmd.command.is_empty() {
        return Err(SandboxError::InvalidSpec(
            "shell command must not be empty".to_owned(),
        ));
    }
    let args = vec![
        "--noprofile".to_owned(),
        "--norc".to_owned(),
        "-c".to_owned(),
        cmd.command.clone(),
    ];
    run_process(Path::new("/bin/bash"), &args, cmd, profile).await
}

/// Spawns `program` with `args` under scrubbed environment, process-group isolation, timeout,
/// bounded stdout/stderr capture, and automatic [`SandboxViolationClassifier`] inspection.
pub(crate) async fn run_process(
    program: &Path,
    args: &[String],
    cmd: &ShellExecSpec,
    profile: &SandboxProfile,
) -> Result<SandboxExecOutput, SandboxError> {
    let mut merged_env: std::collections::BTreeMap<String, String> = std::env::vars().collect();
    for (k, v) in &cmd.env {
        merged_env.insert(k.clone(), v.clone());
    }
    let scrubbed_env = scrub_env(merged_env, profile);

    let mut process = Command::new(program);
    process
        .args(args)
        .current_dir(&cmd.cwd)
        .env_clear()
        .envs(scrubbed_env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    #[cfg(unix)]
    process.process_group(0);

    let mut child = process.spawn().map_err(|source| SandboxError::Spawn {
        command: program.display().to_string(),
        source,
    })?;

    let pid = child.id();
    let stdout_pipe = child.stdout.take().ok_or_else(|| SandboxError::Io {
        context: "capture child stdout pipe".to_owned(),
        source: std::io::Error::other("missing stdout pipe"),
    })?;
    let stderr_pipe = child.stderr.take().ok_or_else(|| SandboxError::Io {
        context: "capture child stderr pipe".to_owned(),
        source: std::io::Error::other("missing stderr pipe"),
    })?;

    let per_stream_limit = (cmd.max_output_bytes / 2).max(1024);
    let mut timed_out = false;

    let (status_res, stdout_res, stderr_res) = {
        let execution = async {
            tokio::join!(
                async {
                    let status = child.wait().await.map_err(|source| SandboxError::Io {
                        context: "wait for sandboxed child process".to_owned(),
                        source,
                    });
                    if let Some(pgid) = pid {
                        let _ = kill_process_group(pgid).await;
                    }
                    status
                },
                read_bounded(stdout_pipe, per_stream_limit),
                read_bounded(stderr_pipe, per_stream_limit),
            )
        };
        tokio::pin!(execution);
        tokio::select! {
            res = &mut execution => res,
            _ = tokio::time::sleep(cmd.timeout) => {
                timed_out = true;
                if let Some(pgid) = pid {
                    let _ = kill_process_group(pgid).await;
                }
                execution.await
            }
        }
    };

    let status = status_res?;
    let stdout = stdout_res?;
    let stderr = stderr_res?;

    let exit_code = if timed_out {
        -1
    } else {
        status.code().unwrap_or(-1)
    };
    let stderr_text = String::from_utf8_lossy(&stderr);
    let violation = if timed_out {
        None
    } else {
        classify_sandbox_violation(exit_code, &stderr_text, profile)
    };

    Ok(SandboxExecOutput {
        exit_code,
        stdout,
        stderr,
        timed_out,
        cancelled: false,
        violation,
    })
}

async fn read_bounded(
    mut reader: impl AsyncRead + Unpin,
    limit: usize,
) -> Result<Vec<u8>, SandboxError> {
    let mut collected = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = reader
            .read(&mut buf)
            .await
            .map_err(|source| SandboxError::Io {
                context: "read sandboxed child output".to_owned(),
                source,
            })?;
        if n == 0 {
            break;
        }
        if collected.len() < limit {
            let remaining = limit - collected.len();
            let take = remaining.min(n);
            collected.extend_from_slice(&buf[..take]);
        }
        // Keep draining until EOF so the child never blocks on a full pipe buffer.
    }
    Ok(collected)
}

async fn kill_process_group(pid: u32) -> Result<(), SandboxError> {
    #[cfg(unix)]
    {
        let _ = Command::new("/bin/kill")
            .args(["-KILL", "--", &format!("-{pid}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        Ok(())
    }
}
