//! Pure-injection local `rpi serve` daemon lifecycle engine (`connect_or_spawn`, status, stop).
//!
//! `rpi-client::daemon` never reads environment variables or depends on `rpi-config`; callers
//! inject concrete paths (typically from `rpi_config::RpiHome`) through [`DaemonSpec`]. Both
//! `rpi-cli` and `rpi-desktop` share this exact state machine so local clients attach to the same
//! Unix domain socket without duplicate spawns or lock races.

use crate::{
    Client, CloseMode, Endpoint, ListSessionsQuery,
    error::{ClientError, DaemonError},
};
use rpi_protocol::{ArchivedFilter, SessionId, SessionScopeFilter};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

/// Wire protocol major version expected by this client build.
pub const EXPECTED_PROTOCOL_VERSION: &str = "v1";

/// Default idle session auto-unload timeout passed to spawned local daemons (10 minutes).
pub const DEFAULT_IDLE_UNLOAD_SECONDS: u64 = 600;

/// Timeout for single-shot `/readyz` and `/v1/info` probes against a local Unix socket.
const PROBE_TIMEOUT: Duration = Duration::from_millis(500);

/// Maximum time to wait for a newly spawned daemon to answer `/readyz`.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(5);

/// Initial polling interval while waiting for a newly spawned daemon.
const STARTUP_POLL_INITIAL: Duration = Duration::from_millis(20);

/// Maximum polling interval while waiting for a newly spawned daemon.
const STARTUP_POLL_MAX: Duration = Duration::from_millis(100);

/// Maximum time to wait for a daemon to exit cleanly after `SIGTERM`.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// Polling interval while waiting for a stopping daemon to exit.
const STOP_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Maximum tail bytes read from `daemon.log` when surfacing startup failure diagnostics.
const MAX_ERROR_LOG_BYTES: u64 = 8 * 1024;

/// Maximum tail lines included in startup failure diagnostics.
const MAX_ERROR_LOG_LINES: usize = 25;

/// Pure-injection configuration describing how to reach and spawn a local `rpi serve` daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonSpec {
    /// Path to the `rpi` executable used to launch `rpi serve` when no daemon is running.
    pub binary: PathBuf,
    /// Unix domain socket path (`$RPI_HOME/run/rpi.sock`).
    pub socket: PathBuf,
    /// Exclusive startup lock file path (`$RPI_HOME/run/daemon.lock`).
    pub lock: PathBuf,
    /// PID and runtime metadata file path (`$RPI_HOME/run/daemon.pid`).
    pub pid: PathBuf,
    /// Diagnostic stderr log file path (`$RPI_HOME/run/daemon.log`).
    pub log: PathBuf,
    /// Idle session auto-unload timeout in seconds (defaults to `Some(600)`).
    pub idle_unload_seconds: Option<u64>,
    /// Whether to pass `--allow-full-access` when spawning the local Unix socket daemon.
    pub allow_full_access: bool,
}

impl DaemonSpec {
    /// Returns the Unix domain socket [`Endpoint`] for this daemon.
    #[must_use]
    pub fn endpoint(&self) -> Endpoint {
        Endpoint::Unix(self.socket.clone())
    }

    /// Returns the `unix://...` endpoint string for this daemon.
    #[must_use]
    pub fn socket_endpoint(&self) -> String {
        format!("unix://{}", self.socket.display())
    }
}

/// JSON metadata persisted to `daemon.pid` by `rpi serve --pid-file`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonPidFile {
    /// Operating system process ID of the running `rpi serve` process.
    pub pid: u32,
    /// Running `rpi` package version string.
    pub version: String,
    /// Advertised wire protocol version (for example `"v1"`).
    pub protocol_version: String,
    /// Bound listen address string (for example `"unix:///.../rpi.sock"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen: Option<String>,
}

/// Snapshot of a local daemon's liveness, version compatibility, and loaded session counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonStatus {
    /// `true` when the daemon answered `/readyz` and `/v1/info` on `socket`.
    pub running: bool,
    /// Unix domain socket path probed for this daemon.
    pub socket: PathBuf,
    /// Daemon process ID read from `daemon.pid`, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// Running daemon version string reported by `/v1/info`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Wire protocol version reported by `/v1/info`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<String>,
    /// Number of sessions currently loaded in daemon memory.
    pub loaded_sessions: usize,
    /// Number of loaded sessions that currently have an active run.
    pub active_runs: usize,
    /// `true` when a running daemon advertises an incompatible protocol major version.
    pub version_mismatch: bool,
}

/// Outcome returned by [`stop_daemon`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
#[non_exhaustive]
pub enum StopDaemonOutcome {
    /// The daemon received `SIGTERM` and exited cleanly.
    Stopped {
        /// Process ID of the daemon that was stopped.
        pid: u32,
    },
    /// No live daemon was listening or running (stale runtime files were cleaned up if present).
    NotRunning,
    /// Graceful stop was refused because one or more sessions have active runs.
    Busy {
        /// Number of sessions currently executing a run.
        active_runs: usize,
        /// Identifiers of sessions with active runs.
        session_ids: Vec<SessionId>,
    },
}

/// Connects to an already-running local daemon or spawns one atomically behind `daemon.lock`.
///
/// State machine:
/// 1. Lock-free fast path probes `/readyz` (500ms timeout) and validates `/v1/info` protocol major version.
/// 2. Ensures runtime directories exist (`0o700` on Unix) and acquires an exclusive OS lock on `spec.lock`.
/// 3. Re-probes `/readyz` in case a concurrent client finished spawning while waiting on the lock.
/// 4. Spawns a detached `rpi serve` process redirecting stderr to `spec.log`.
/// 5. Polls `/readyz` with exponential backoff up to 5 seconds while monitoring early exit via `try_wait`.
///
/// # Errors
/// Returns [`DaemonError::VersionMismatch`] if an incompatible daemon is already running,
/// [`DaemonError::ExitedEarly`] or [`DaemonError::StartupTimeout`] (with recent log lines) if
/// startup fails, or [`DaemonError::Io`] / [`DaemonError::Spawn`] on filesystem or process errors.
pub async fn connect_or_spawn(spec: &DaemonSpec) -> Result<Client, DaemonError> {
    if let Some(client) = probe_compatible_client(&spec.socket).await? {
        return Ok(client);
    }

    ensure_runtime_dirs(spec)?;

    let lock_path = spec.lock.clone();
    let _lock_guard = tokio::task::spawn_blocking(move || acquire_exclusive_lock(&lock_path))
        .await
        .map_err(|err| DaemonError::StopFailed(format!("daemon lock worker panicked: {err}")))??;

    // Re-probe after acquiring the lock: a parallel client may have finished spawning the daemon.
    if let Some(client) = probe_compatible_client(&spec.socket).await? {
        return Ok(client);
    }

    let (mut child, log_start_offset) = spawn_detached_daemon(spec)?;

    let deadline = Instant::now() + STARTUP_TIMEOUT;
    let mut poll_delay = STARTUP_POLL_INITIAL;

    loop {
        if let Some(status) = child.try_wait().map_err(|source| DaemonError::Io {
            path: spec.binary.clone(),
            source,
        })? {
            let log_tail = read_log_tail_since(&spec.log, log_start_offset);
            return Err(DaemonError::ExitedEarly {
                status: status.to_string(),
                log_tail,
            });
        }

        if let Some(client) = probe_compatible_client(&spec.socket).await? {
            // Reap the detached child if it ever exits while this client process is still alive
            // (for example a long-lived desktop app restarting the daemon), avoiding zombies.
            spawn_reaper_thread(child);
            return Ok(client);
        }

        if Instant::now() >= deadline {
            if let Some(status) = child.try_wait().map_err(|source| DaemonError::Io {
                path: spec.binary.clone(),
                source,
            })? {
                let log_tail = read_log_tail_since(&spec.log, log_start_offset);
                return Err(DaemonError::ExitedEarly {
                    status: status.to_string(),
                    log_tail,
                });
            }
            let log_tail = read_log_tail_since(&spec.log, log_start_offset);
            spawn_reaper_thread(child);
            return Err(DaemonError::StartupTimeout {
                socket: spec.socket.clone(),
                log_tail,
            });
        }

        tokio::time::sleep(poll_delay).await;
        poll_delay = (poll_delay * 2).min(STARTUP_POLL_MAX);
    }
}

/// Inspects the current local daemon status without spawning a daemon.
///
/// # Errors
/// Returns [`DaemonError::Client`] only if constructing the Unix socket client fails.
pub async fn daemon_status(spec: &DaemonSpec) -> Result<DaemonStatus, DaemonError> {
    let pid_meta = read_pid_file(&spec.pid);
    let client = build_unix_client(&spec.socket)?;

    let ready = tokio::time::timeout(PROBE_TIMEOUT, client.ready()).await;
    let Ok(Ok(ready)) = ready else {
        return Ok(DaemonStatus {
            running: false,
            socket: spec.socket.clone(),
            pid: None,
            version: None,
            protocol_version: None,
            loaded_sessions: 0,
            active_runs: 0,
            version_mismatch: false,
        });
    };
    if !ready.ready {
        return Ok(DaemonStatus {
            running: false,
            socket: spec.socket.clone(),
            pid: pid_meta.map(|m| m.pid),
            version: None,
            protocol_version: None,
            loaded_sessions: 0,
            active_runs: 0,
            version_mismatch: false,
        });
    }

    let info = match tokio::time::timeout(PROBE_TIMEOUT, client.info()).await {
        Ok(Ok(info)) => info,
        _ => {
            return Ok(DaemonStatus {
                running: false,
                socket: spec.socket.clone(),
                pid: pid_meta.map(|m| m.pid),
                version: None,
                protocol_version: None,
                loaded_sessions: 0,
                active_runs: 0,
                version_mismatch: false,
            });
        }
    };

    let version_mismatch = !is_protocol_compatible(&info.protocol_version);
    let active_runs = if version_mismatch {
        0
    } else {
        list_active_run_sessions(&client)
            .await
            .map(|ids| ids.len())
            .unwrap_or(0)
    };

    Ok(DaemonStatus {
        running: true,
        socket: spec.socket.clone(),
        pid: pid_meta.map(|m| m.pid),
        version: Some(info.version),
        protocol_version: Some(info.protocol_version),
        loaded_sessions: info.loaded_sessions,
        active_runs,
        version_mismatch,
    })
}

/// Stops the local daemon referenced by `spec`.
///
/// When `mode` is [`CloseMode::Graceful`], active runs are queried via
/// `GET /v1/sessions?scope=loaded` first; if any session has an active run, returns
/// [`StopDaemonOutcome::Busy`] without signaling the daemon. When `mode` is [`CloseMode::Force`],
/// sends `SIGTERM` immediately (falling back to `SIGKILL` only if the process refuses to exit
/// within the shutdown window).
///
/// # Errors
/// Returns [`DaemonError::StopFailed`] if the daemon is running without a readable PID file,
/// cannot be signaled, or does not exit within the timeout.
pub async fn stop_daemon(
    spec: &DaemonSpec,
    mode: CloseMode,
) -> Result<StopDaemonOutcome, DaemonError> {
    if !spec.socket.exists() && !spec.pid.exists() {
        return Ok(StopDaemonOutcome::NotRunning);
    }

    let pid_meta = read_pid_file(&spec.pid);
    let client = build_unix_client(&spec.socket)?;
    let reachable = matches!(
        tokio::time::timeout(PROBE_TIMEOUT, client.ready()).await,
        Ok(Ok(ready)) if ready.ready
    );

    if reachable
        && !mode.is_force()
        && let Ok(active_sessions) = list_active_run_sessions(&client).await
        && !active_sessions.is_empty()
    {
        return Ok(StopDaemonOutcome::Busy {
            active_runs: active_sessions.len(),
            session_ids: active_sessions,
        });
    }

    let Some(pid) = pid_meta.map(|m| m.pid) else {
        if !reachable {
            cleanup_stale_files(spec);
            return Ok(StopDaemonOutcome::NotRunning);
        }
        return Err(DaemonError::StopFailed(format!(
            "daemon is listening on `{}` but PID file `{}` is missing or unreadable",
            spec.socket.display(),
            spec.pid.display()
        )));
    };

    if !is_pid_alive(pid) {
        cleanup_stale_files(spec);
        return Ok(StopDaemonOutcome::NotRunning);
    }

    send_terminate_signal(pid)?;

    let deadline = Instant::now() + STOP_TIMEOUT;
    while Instant::now() < deadline {
        if !is_pid_alive(pid) {
            cleanup_stale_files(spec);
            return Ok(StopDaemonOutcome::Stopped { pid });
        }
        tokio::time::sleep(STOP_POLL_INTERVAL).await;
    }

    if mode.is_force() {
        let _ = send_kill_signal(pid);
        let kill_deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < kill_deadline {
            if !is_pid_alive(pid) {
                cleanup_stale_files(spec);
                return Ok(StopDaemonOutcome::Stopped { pid });
            }
            tokio::time::sleep(STOP_POLL_INTERVAL).await;
        }
    }

    Err(DaemonError::StopFailed(format!(
        "daemon (pid {pid}) did not exit within {}s",
        STOP_TIMEOUT.as_secs()
    )))
}

/// Reads the last `max_lines` lines from a daemon log file.
///
/// Returns `Ok(None)` when the log file does not exist yet.
///
/// # Errors
/// Returns [`DaemonError::Io`] if the log file exists but cannot be read.
pub fn read_log_tail(path: &Path, max_lines: usize) -> Result<Option<String>, DaemonError> {
    match fs::read_to_string(path) {
        Ok(contents) => {
            if max_lines == 0 {
                return Ok(Some(String::new()));
            }
            let lines: Vec<&str> = contents.lines().collect();
            let start = lines.len().saturating_sub(max_lines);
            Ok(Some(lines[start..].join("\n")))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(DaemonError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Reads and parses a `daemon.pid` metadata file if it exists and is valid JSON.
#[must_use]
pub fn read_pid_file(path: &Path) -> Option<DaemonPidFile> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Checks whether an advertised wire protocol version matches [`EXPECTED_PROTOCOL_VERSION`].
#[must_use]
pub fn is_protocol_compatible(running_protocol: &str) -> bool {
    protocol_major(running_protocol) == protocol_major(EXPECTED_PROTOCOL_VERSION)
}

fn protocol_major(version: &str) -> &str {
    version.trim().split('.').next().unwrap_or("")
}

fn build_unix_client(socket: &Path) -> Result<Client, ClientError> {
    Client::http(Endpoint::unix(socket.to_path_buf())?, None)
}

async fn probe_compatible_client(socket: &Path) -> Result<Option<Client>, DaemonError> {
    let client = build_unix_client(socket)?;
    let ready = match tokio::time::timeout(PROBE_TIMEOUT, client.ready()).await {
        Ok(Ok(ready)) if ready.ready => ready,
        _ => return Ok(None),
    };
    let _ = ready;

    let info = match tokio::time::timeout(PROBE_TIMEOUT, client.info()).await {
        Ok(Ok(info)) => info,
        _ => return Ok(None),
    };

    if !is_protocol_compatible(&info.protocol_version) {
        return Err(DaemonError::VersionMismatch {
            running: info.protocol_version,
            expected: EXPECTED_PROTOCOL_VERSION.to_owned(),
        });
    }

    Ok(Some(client))
}

async fn list_active_run_sessions(client: &Client) -> Result<Vec<SessionId>, ClientError> {
    let mut active = Vec::new();
    let mut cursor: Option<String> = None;

    loop {
        let mut query = ListSessionsQuery::new()
            .with_scope(SessionScopeFilter::Loaded)
            .with_archived(ArchivedFilter::All)
            .with_limit(200);
        if let Some(ref cur) = cursor {
            query = query.with_cursor(cur.clone());
        }
        let page = tokio::time::timeout(PROBE_TIMEOUT, client.list_sessions(query))
            .await
            .map_err(|_| ClientError::Transport("timed out listing loaded sessions".into()))??;

        for session in page.data {
            if session.active_run_id.is_some() {
                active.push(session.id);
            }
        }
        if page.has_more {
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        } else {
            break;
        }
    }

    Ok(active)
}

fn ensure_runtime_dirs(spec: &DaemonSpec) -> Result<(), DaemonError> {
    for path in [&spec.socket, &spec.lock, &spec.pid, &spec.log] {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|source| DaemonError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                // Restrict the ephemeral runtime directory containing sockets/PIDs to the owner.
                let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
            }
        }
    }
    Ok(())
}

fn acquire_exclusive_lock(lock_path: &Path) -> Result<File, DaemonError> {
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(lock_path)
        .map_err(|source| DaemonError::Io {
            path: lock_path.to_path_buf(),
            source,
        })?;
    // Rust 1.94 standard library exclusive OS advisory lock serializes concurrent daemon launches.
    file.lock().map_err(|source| DaemonError::Io {
        path: lock_path.to_path_buf(),
        source,
    })?;
    Ok(file)
}

fn spawn_detached_daemon(spec: &DaemonSpec) -> Result<(Child, u64), DaemonError> {
    let log_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&spec.log)
        .map_err(|source| DaemonError::Io {
            path: spec.log.clone(),
            source,
        })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&spec.log, fs::Permissions::from_mode(0o600));
    }
    let log_start_offset = log_file.metadata().map(|m| m.len()).unwrap_or(0);

    let mut cmd = Command::new(&spec.binary);
    cmd.arg("serve")
        .arg("--listen")
        .arg(spec.socket_endpoint())
        .arg("--pid-file")
        .arg(&spec.pid);

    if spec.allow_full_access {
        cmd.arg("--allow-full-access");
    }
    if let Some(idle_seconds) = spec.idle_unload_seconds {
        cmd.arg("--idle-unload-seconds")
            .arg(idle_seconds.to_string());
    }

    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(log_file));

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Isolate the daemon in its own process group so terminal Ctrl-C/SIGINT in a CLI client
        // does not terminate the shared background daemon.
        cmd.process_group(0);
    }

    let child = cmd.spawn().map_err(|source| DaemonError::Spawn {
        binary: spec.binary.clone(),
        source,
    })?;
    Ok((child, log_start_offset))
}

fn spawn_reaper_thread(mut child: Child) {
    let _ = std::thread::Builder::new()
        .name("rpi-daemon-reaper".into())
        .spawn(move || {
            let _ = child.wait();
        });
}

fn read_log_tail_since(path: &Path, start_offset: u64) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let effective_start = if len >= start_offset {
        start_offset.max(len.saturating_sub(MAX_ERROR_LOG_BYTES))
    } else {
        len.saturating_sub(MAX_ERROR_LOG_BYTES)
    };
    file.seek(SeekFrom::Start(effective_start)).ok()?;
    let mut buf = String::new();
    file.read_to_string(&mut buf).ok()?;
    let lines: Vec<&str> = buf
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.is_empty() {
        return None;
    }
    let start = lines.len().saturating_sub(MAX_ERROR_LOG_LINES);
    Some(lines[start..].join("\n"))
}

fn cleanup_stale_files(spec: &DaemonSpec) {
    let _ = fs::remove_file(&spec.pid);
    // Only unlink the socket if no live listener is bound to it.
    if spec.socket.exists() {
        #[cfg(unix)]
        {
            if std::os::unix::net::UnixStream::connect(&spec.socket).is_err() {
                let _ = fs::remove_file(&spec.socket);
            }
        }
        #[cfg(not(unix))]
        {
            let _ = fs::remove_file(&spec.socket);
        }
    }
}

#[cfg(unix)]
fn is_pid_alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(not(unix))]
fn is_pid_alive(_pid: u32) -> bool {
    false
}

#[cfg(unix)]
fn send_terminate_signal(pid: u32) -> Result<(), DaemonError> {
    let status = Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|err| {
            DaemonError::StopFailed(format!("failed to invoke `kill -TERM {pid}`: {err}"))
        })?;
    if !status.success() && is_pid_alive(pid) {
        return Err(DaemonError::StopFailed(format!(
            "`kill -TERM {pid}` failed with status {status}"
        )));
    }
    Ok(())
}

#[cfg(not(unix))]
fn send_terminate_signal(pid: u32) -> Result<(), DaemonError> {
    Err(DaemonError::StopFailed(format!(
        "stopping daemon pid {pid} is not supported on this platform"
    )))
}

#[cfg(unix)]
fn send_kill_signal(pid: u32) -> Result<(), DaemonError> {
    let _ = Command::new("kill")
        .args(["-KILL", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    Ok(())
}

#[cfg(not(unix))]
fn send_kill_signal(_pid: u32) -> Result<(), DaemonError> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn protocol_compatibility_checks_major_version() {
        assert!(is_protocol_compatible("v1"));
        assert!(is_protocol_compatible("v1.0"));
        assert!(is_protocol_compatible("v1.4"));
        assert!(!is_protocol_compatible("v2"));
        assert!(!is_protocol_compatible("v0"));
        assert!(!is_protocol_compatible(""));
    }

    #[test]
    fn read_log_tail_handles_missing_and_truncates_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.log");
        assert_eq!(read_log_tail(&path, 10).unwrap(), None);

        fs::write(&path, "line1\nline2\nline3\nline4\n").unwrap();
        assert_eq!(
            read_log_tail(&path, 2).unwrap().as_deref(),
            Some("line3\nline4")
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn connect_or_spawn_surfaces_early_exit_log_diagnostics() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let fake_bin = dir.path().join("fake-rpi");
        fs::write(
            &fake_bin,
            "#!/bin/sh\necho 'missing API_KEY env var' >&2\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(&fake_bin, fs::Permissions::from_mode(0o755)).unwrap();

        let run_dir = dir.path().join("run");
        let spec = DaemonSpec {
            binary: fake_bin,
            socket: run_dir.join("rpi.sock"),
            lock: run_dir.join("daemon.lock"),
            pid: run_dir.join("daemon.pid"),
            log: run_dir.join("daemon.log"),
            idle_unload_seconds: Some(600),
            allow_full_access: true,
        };

        let err = connect_or_spawn(&spec).await.unwrap_err();
        match err {
            DaemonError::ExitedEarly { log_tail, .. } => {
                let tail = log_tail.expect("expected stderr tail");
                assert!(
                    tail.contains("missing API_KEY env var"),
                    "unexpected log tail: {tail}"
                );
            }
            other => panic!("expected ExitedEarly, got {other:?}"),
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn connect_or_spawn_reuses_running_server_and_reports_status() {
        use rpi_ai::{
            ApiKind, Auth, Client as AiClient, Model, ProviderOptions, Secret,
            api::scripted::ScriptedAdapter,
        };
        use rpi_protocol::CreateSessionRequest;
        use rpi_server::{
            HttpServer, ListenAddr, ModelProfile, ModelRegistry, ServerConfig, ServerCore,
        };

        let dir = tempfile::tempdir().unwrap();
        let run_dir = dir.path().join("run");
        fs::create_dir_all(&run_dir).unwrap();
        let sock_path = run_dir.join("rpi.sock");

        let mut model = Model::new("offline", "mock/default", ApiKind::OpenAiChat);
        model.capabilities.tool_calling = true;
        let ai_client = AiClient::builder()
            .provider(ProviderOptions::new(
                "offline",
                "http://localhost/v1",
                Auth::Bearer(Secret::new("test-key")),
            ))
            .model(model.clone())
            .adapter(ScriptedAdapter::new(ApiKind::OpenAiChat, vec![]))
            .build()
            .unwrap();
        let mut registry = ModelRegistry::new();
        registry.register(ModelProfile::new(model, ai_client).as_default());

        let mut cfg = ServerConfig::new(dir.path(), dir.path().join("sessions"));
        cfg.listen = ListenAddr::Unix(sock_path.clone());
        let core = Arc::new(ServerCore::new(cfg, registry).unwrap());
        let server = HttpServer::bind(Arc::clone(&core)).await.unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let server_task = tokio::spawn(async move {
            server
                .serve_with_shutdown(async move {
                    let _ = rx.await;
                })
                .await
                .unwrap();
        });

        let pid_path = run_dir.join("daemon.pid");
        fs::write(
            &pid_path,
            serde_json::to_string(&DaemonPidFile {
                pid: std::process::id(),
                version: env!("CARGO_PKG_VERSION").into(),
                protocol_version: EXPECTED_PROTOCOL_VERSION.into(),
                listen: Some(format!("unix://{}", sock_path.display())),
            })
            .unwrap(),
        )
        .unwrap();

        let spec = DaemonSpec {
            // Nonexistent binary proves the fast path reused the running daemon without spawning.
            binary: dir.path().join("should-not-spawn"),
            socket: sock_path.clone(),
            lock: run_dir.join("daemon.lock"),
            pid: pid_path,
            log: run_dir.join("daemon.log"),
            idle_unload_seconds: Some(600),
            allow_full_access: true,
        };

        let client = connect_or_spawn(&spec).await.unwrap();
        let info = client.info().await.unwrap();
        assert_eq!(info.protocol_version, "v1");

        let _ = client
            .create_session(CreateSessionRequest::default())
            .await
            .unwrap();

        let status = daemon_status(&spec).await.unwrap();
        assert!(status.running);
        assert_eq!(status.pid, Some(std::process::id()));
        assert_eq!(status.loaded_sessions, 1);
        assert_eq!(status.active_runs, 0);
        assert!(!status.version_mismatch);

        let _ = tx.send(());
        server_task.await.unwrap();

        let stopped_status = daemon_status(&spec).await.unwrap();
        assert!(!stopped_status.running);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn connect_or_spawn_rejects_incompatible_protocol_version() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir = tempfile::tempdir().unwrap();
        let run_dir = dir.path().join("run");
        fs::create_dir_all(&run_dir).unwrap();
        let sock_path = run_dir.join("rpi.sock");
        let listener = tokio::net::UnixListener::bind(&sock_path).unwrap();

        let server = tokio::spawn(async move {
            for body in [
                r#"{"ready":true,"status":"ready"}"#,
                r#"{"name":"rpi-server","version":"9.0.0","protocolVersion":"v2","features":[],"loadedSessions":0}"#,
            ] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let spec = DaemonSpec {
            binary: dir.path().join("unused"),
            socket: sock_path,
            lock: run_dir.join("daemon.lock"),
            pid: run_dir.join("daemon.pid"),
            log: run_dir.join("daemon.log"),
            idle_unload_seconds: Some(600),
            allow_full_access: true,
        };

        let err = connect_or_spawn(&spec).await.unwrap_err();
        assert!(
            matches!(
                err,
                DaemonError::VersionMismatch {
                    ref running,
                    ref expected
                } if running == "v2" && expected == "v1"
            ),
            "unexpected error: {err:?}"
        );
        server.await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn connect_or_spawn_serializes_concurrent_spawns_via_lock() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let count_file = dir.path().join("spawn-count");
        let fake_bin = dir.path().join("fake-rpi");
        // Fake binary increments a counter file, sleeps briefly to widen the race window, then exits.
        // Because the first caller holds `daemon.lock` until it observes exit, each waiter acquires
        // sequentially rather than overlapping; with a real server the second caller hits re-probe.
        fs::write(
            &fake_bin,
            format!(
                "#!/bin/sh\necho 1 >> '{}'\nsleep 0.15\necho 'boom' >&2\nexit 1\n",
                count_file.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&fake_bin, fs::Permissions::from_mode(0o755)).unwrap();

        let run_dir = dir.path().join("run");
        let spec = Arc::new(DaemonSpec {
            binary: fake_bin,
            socket: run_dir.join("rpi.sock"),
            lock: run_dir.join("daemon.lock"),
            pid: run_dir.join("daemon.pid"),
            log: run_dir.join("daemon.log"),
            idle_unload_seconds: Some(600),
            allow_full_access: true,
        });

        let s1 = Arc::clone(&spec);
        let s2 = Arc::clone(&spec);
        let t0 = Instant::now();
        let (r1, r2) = tokio::join!(async move { connect_or_spawn(&s1).await }, async move {
            connect_or_spawn(&s2).await
        });
        assert!(matches!(r1, Err(DaemonError::ExitedEarly { .. })));
        assert!(matches!(r2, Err(DaemonError::ExitedEarly { .. })));
        // Serialized execution of two 150ms failures must take >= 250ms, proving lock mutual exclusion.
        assert!(
            t0.elapsed() >= Duration::from_millis(250),
            "expected serialized lock acquisition, elapsed {:?}",
            t0.elapsed()
        );
    }
}
