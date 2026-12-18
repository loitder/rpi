//! Local daemon `DaemonSpec` construction, sidecar/dev binary discovery, and lifecycle helpers.

use crate::error::DesktopError;
use rpi_client::{
    Client, CloseMode,
    daemon::{
        DEFAULT_IDLE_UNLOAD_SECONDS, DaemonSpec, DaemonStatus, StopDaemonOutcome, connect_or_spawn,
        daemon_status, read_log_tail, stop_daemon,
    },
};
use rpi_config::{HostConfig, RpiHome};
use std::path::{Path, PathBuf};

/// Resolves the `rpi` executable to spawn when starting the local background daemon.
///
/// Search order:
/// 1. Explicit `RPI_DESKTOP_SIDECAR` override (useful for dev/CI);
/// 2. Bundled sidecar next to the desktop executable (`rpi` or `rpi-<triple>`);
/// 3. Workspace Cargo build outputs (`target/debug/rpi`, `target/release/rpi`) during development;
/// 4. `rpi` on `$PATH`.
#[must_use]
pub fn resolve_rpi_binary() -> PathBuf {
    if let Some(explicit) = std::env::var_os("RPI_DESKTOP_SIDECAR")
        && !explicit.is_empty()
    {
        let candidate = PathBuf::from(explicit);
        if candidate.is_file() {
            return candidate;
        }
    }

    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        for name in sidecar_candidate_names() {
            let candidate = dir.join(&name);
            if candidate.is_file() {
                return candidate;
            }
        }
    }

    // Workspace dev build paths relative to `apps/rpi-desktop/src-tauri`.
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    if let Some(repo_root) = manifest_dir
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
    {
        let bin_name = if cfg!(windows) { "rpi.exe" } else { "rpi" };
        for profile in ["debug", "release"] {
            let candidate = repo_root.join("target").join(profile).join(bin_name);
            if candidate.is_file() {
                return candidate;
            }
        }
    }

    PathBuf::from(if cfg!(windows) { "rpi.exe" } else { "rpi" })
}

fn sidecar_candidate_names() -> Vec<String> {
    let ext = if cfg!(windows) { ".exe" } else { "" };
    let mut names = vec![format!("rpi{ext}")];
    if let Some(triple) = option_env!("TAURI_ENV_TARGET_TRIPLE") {
        names.push(format!("rpi-{triple}{ext}"));
    }
    names
}

/// Builds a [`DaemonSpec`] from `home`, respecting `server.idle_unload_seconds` from
/// `$RPI_HOME/config.toml` when configured.
#[must_use]
pub fn build_daemon_spec(home: &RpiHome) -> DaemonSpec {
    let idle_unload_seconds = HostConfig::load(Some(home), None)
        .ok()
        .and_then(|cfg| cfg.merged.server.and_then(|s| s.idle_unload_seconds))
        .or(Some(DEFAULT_IDLE_UNLOAD_SECONDS));

    DaemonSpec {
        binary: resolve_rpi_binary(),
        socket: home.daemon_socket(),
        lock: home.daemon_lock(),
        pid: home.daemon_pid(),
        log: home.daemon_log(),
        idle_unload_seconds,
        allow_full_access: true,
    }
}

/// Connects to or atomically spawns the local daemon for `home`.
pub async fn connect_local_daemon(home: &RpiHome) -> Result<Client, DesktopError> {
    let spec = build_daemon_spec(home);
    connect_or_spawn(&spec).await.map_err(DesktopError::from)
}

/// Probes local daemon status without spawning.
pub async fn local_daemon_status(home: &RpiHome) -> Result<DaemonStatus, DesktopError> {
    let spec = build_daemon_spec(home);
    daemon_status(&spec).await.map_err(DesktopError::from)
}

/// Stops the local daemon (gracefully unless `force` is set).
pub async fn stop_local_daemon(
    home: &RpiHome,
    force: bool,
) -> Result<StopDaemonOutcome, DesktopError> {
    let spec = build_daemon_spec(home);
    let mode = if force {
        CloseMode::Force
    } else {
        CloseMode::Graceful
    };
    stop_daemon(&spec, mode).await.map_err(DesktopError::from)
}

/// Restarts the local daemon and returns the newly connected [`Client`] plus fresh [`DaemonStatus`].
pub async fn restart_local_daemon(
    home: &RpiHome,
    force: bool,
) -> Result<(Client, DaemonStatus), DesktopError> {
    let spec = build_daemon_spec(home);
    let mode = if force {
        CloseMode::Force
    } else {
        CloseMode::Graceful
    };
    if let StopDaemonOutcome::Busy {
        active_runs,
        session_ids,
    } = stop_daemon(&spec, mode).await?
    {
        let ids: Vec<&str> = session_ids.iter().map(|id| id.as_str()).collect();
        return Err(DesktopError::InvalidInput(format!(
            "Cannot restart daemon while {active_runs} active run(s) are executing ({}). Use Force Restart to interrupt them.",
            ids.join(", ")
        )));
    }
    let client = connect_or_spawn(&spec).await?;
    let status = daemon_status(&spec).await?;
    Ok((client, status))
}

/// Reads the trailing `lines` from `$RPI_HOME/run/daemon.log`.
pub fn local_daemon_logs(home: &RpiHome, lines: usize) -> Result<String, DesktopError> {
    Ok(read_log_tail(&home.daemon_log(), lines)?.unwrap_or_default())
}
