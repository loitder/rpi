//! Unified client assembly (`LocalClient` + `ServerHost` vs `HttpClient`) and session resolution.

use crate::{
    args::{LocalHostArgs, RunOptionsArgs, TargetArgs},
    doctor_cmd,
    error::CliError,
};
use anyhow::{Context, bail};
use rpi_client::{
    Client, ClientError, ListSessionsQuery,
    daemon::{DEFAULT_IDLE_UNLOAD_SECONDS, DaemonSpec, connect_or_spawn},
};
use rpi_config::RpiHome;
use rpi_protocol::{
    ArchivedFilter, CreateSessionRequest, ErrorCode, ForkSessionRequest, ModelOptionsPatch,
    OpenSessionRequest, PermissionModeDto, PermissionsConfigDto, Session, SessionId,
    SessionStorage,
};
use rpi_server::{BootstrapOverrides, ServerHost};
use std::path::{Path, PathBuf};

/// Connected control-plane client alongside optional in-process embedded [`ServerHost`].
pub(crate) struct ConnectedClient {
    pub client: Client,
    host: Option<ServerHost>,
    pub label: String,
    pub cwd: PathBuf,
}

impl ConnectedClient {
    /// Returns `true` when connected to an in-process embedded host.
    pub(crate) fn is_embedded(&self) -> bool {
        self.host.is_some()
    }

    /// Gracefully shuts down the local embedded [`ServerHost`] if present.
    ///
    /// Remote connections simply drop the client without cancelling server-side runs.
    pub(crate) async fn shutdown(self) -> anyhow::Result<()> {
        if let Some(host) = self.host {
            host.shutdown().await?;
        }
        Ok(())
    }
}

/// Strategy for selecting or creating the initial session.
pub(crate) enum SessionTarget<'a> {
    /// Always create a fresh session with optional explicit storage mode.
    CreateNew { persistence: Option<SessionStorage> },
    /// Open a specific session by full ID or unique prefix (`ses_*`), optionally forking first.
    OpenId { id_or_prefix: &'a str, fork: bool },
    /// Open the most recently updated non-archived session in project/cwd, or fail if none exists.
    ResumeLatest { exact_cwd: bool, fork: bool },
    /// Open the most recently updated non-archived session in project/cwd, or create a new one if none exists.
    AttachLatestOrCreate { exact_cwd: bool },
}

/// Resolves a full `ses_*` session ID or unique short prefix via the control plane,
/// formatting candidate IDs nicely on `409 ambiguous_prefix`.
pub(crate) async fn resolve_session_id(client: &Client, raw: &str) -> anyhow::Result<SessionId> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CliError::invalid_arg("session id must not be blank").into());
    }
    match client.resolve_session_prefix(trimmed).await {
        Ok(resolved) => Ok(resolved.session_id),
        Err(ClientError::Api(body)) if body.known_code() == Some(ErrorCode::AmbiguousPrefix) => {
            let candidates = body
                .details
                .as_ref()
                .and_then(|d| d.get("candidates"))
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str())
                        .map(|id| format!("  - {id}"))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            if candidates.is_empty() {
                bail!("{}", body.message);
            }
            bail!(
                "ambiguous session prefix `{trimmed}`; matching sessions:\n{candidates}\nSpecify a longer prefix."
            );
        }
        Err(err) => Err(err.into()),
    }
}

/// Resolves the canonical working directory from an optional CLI `-C/--cwd` path.
pub(crate) fn resolve_cwd(explicit: Option<&Path>) -> anyhow::Result<PathBuf> {
    let raw = match explicit {
        Some(path) => path.to_path_buf(),
        None => std::env::current_dir().context("resolving current working directory")?,
    };
    Ok(raw.canonicalize().unwrap_or(raw))
}

/// Builds the canonical [`DaemonSpec`] from `$RPI_HOME` and the current `rpi` binary path.
pub(crate) fn default_daemon_spec() -> anyhow::Result<DaemonSpec> {
    let home = RpiHome::discover()
        .context("could not resolve $RPI_HOME or $HOME for the local rpi daemon")?;
    let binary = std::env::current_exe().context("resolving current `rpi` executable path")?;
    Ok(DaemonSpec {
        binary,
        socket: home.daemon_socket(),
        lock: home.daemon_lock(),
        pid: home.daemon_pid(),
        log: home.daemon_log(),
        idle_unload_seconds: Some(DEFAULT_IDLE_UNLOAD_SECONDS),
        allow_full_access: true,
    })
}

/// Resolves the default local daemon Unix socket endpoint (`unix://$RPI_HOME/run/rpi.sock`).
pub(crate) fn default_daemon_endpoint() -> anyhow::Result<String> {
    let home = RpiHome::discover()
        .context("could not resolve $RPI_HOME or $HOME for default daemon socket")?;
    Ok(home.daemon_socket_endpoint())
}

/// Connects to the shared local daemon by default, or starts an in-process embedded [`ServerHost`]
/// when `--embedded` is explicitly requested.
///
/// Passing `-c/--config` or `--session-dir` without `--embedded` fails closed instead of silently
/// ignoring overrides against an already-running daemon.
pub(crate) async fn connect_local(args: &LocalHostArgs) -> anyhow::Result<ConnectedClient> {
    let cwd = resolve_cwd(args.cwd.as_deref())?;
    if !args.embedded {
        if args.config.is_some() || args.session_dir.is_some() {
            return Err(CliError::invalid_arg(
                "`-c/--config` and `--session-dir` require `--embedded` (for daemon config changes, edit `$RPI_HOME/config.toml` and run `rpi daemon restart`)",
            )
            .into());
        }
        let spec = default_daemon_spec()?;
        let client = connect_or_spawn(&spec)
            .await
            .with_context(|| format!("connecting to local daemon at {}", spec.socket.display()))?;
        return Ok(ConnectedClient {
            client,
            host: None,
            label: "daemon".into(),
            cwd,
        });
    }

    let overrides = BootstrapOverrides {
        cwd: Some(cwd.clone()),
        session_dir: args.session_dir.clone(),
        allow_full_access: Some(true),
        ..BootstrapOverrides::default()
    };

    let host_cfg = doctor_cmd::load_host_config(args.config.as_deref())
        .context("loading host configuration")?;
    let host = ServerHost::from_host_config(host_cfg, overrides)
        .await
        .with_context(|| format!("starting embedded host in {}", cwd.display()))?;
    let client = Client::local(std::sync::Arc::clone(host.core()));
    Ok(ConnectedClient {
        client,
        host: Some(host),
        label: "embedded".into(),
        cwd,
    })
}

/// Connects to a remote `rpi-server` when `--attach` / `RPI_SERVER` is set, or uses the local
/// daemon / embedded host according to `args.local`.
pub(crate) async fn connect_target(args: &TargetArgs) -> anyhow::Result<ConnectedClient> {
    if let Some(target) = args.attach.as_deref() {
        return connect_remote(target, args.token.clone(), args.local.cwd.as_deref());
    }
    connect_local(&args.local).await
}

/// Connects directly to a remote `rpi-server` endpoint without loading local `config.toml`.
pub(crate) fn connect_remote(
    target: &str,
    token: Option<String>,
    cwd: Option<&Path>,
) -> anyhow::Result<ConnectedClient> {
    let cwd = resolve_cwd(cwd)?;
    let client = Client::connect(target, token)
        .with_context(|| format!("connecting to server `{target}`"))?;
    Ok(ConnectedClient {
        client,
        host: None,
        label: target.to_owned(),
        cwd,
    })
}

/// Resolves or creates the initial session according to [`SessionTarget`].
pub(crate) async fn resolve_session(
    client: &Client,
    target: SessionTarget<'_>,
    options: &RunOptionsArgs,
    default_mode: Option<PermissionModeDto>,
    cwd: &Path,
) -> anyhow::Result<Session> {
    let model_options = options.reasoning.map(|reasoning| ModelOptionsPatch {
        reasoning: Some(reasoning.into()),
        ..ModelOptionsPatch::default()
    });

    let permissions = options
        .mode
        .map(PermissionModeDto::from)
        .or(default_mode)
        .map(|mode| PermissionsConfigDto {
            mode,
            rules: Vec::new(),
        });

    let open_request = || OpenSessionRequest {
        model_id: options.model.clone(),
        options: model_options.clone(),
        permissions: permissions.clone(),
        max_steps: options.max_steps,
        approval_timeout_ms: None,
    };

    let cwd_str = cwd.to_string_lossy().into_owned();
    match target {
        SessionTarget::OpenId { id_or_prefix, fork } => {
            let mut session_id = resolve_session_id(client, id_or_prefix).await?;
            if fork {
                let forked = client
                    .fork_session(&session_id, ForkSessionRequest::default())
                    .await?;
                session_id = forked.id;
            }
            let opened = client.open_session(&session_id, open_request()).await?;
            Ok(opened.session)
        }
        SessionTarget::ResumeLatest { exact_cwd, fork } => {
            let latest = find_latest_session(client, &cwd_str, exact_cwd).await?;
            let Some(latest) = latest else {
                bail!("no previous session found for `{cwd_str}`; start a new session with `rpi`");
            };
            let mut target_id = latest.id;
            if fork {
                let forked = client
                    .fork_session(&target_id, ForkSessionRequest::default())
                    .await?;
                target_id = forked.id;
            }
            let opened = client.open_session(&target_id, open_request()).await?;
            Ok(opened.session)
        }
        SessionTarget::AttachLatestOrCreate { exact_cwd } => {
            if let Some(latest) = find_latest_session(client, &cwd_str, exact_cwd).await? {
                let opened = client.open_session(&latest.id, open_request()).await?;
                return Ok(opened.session);
            }
            create_session(client, cwd_str, options, model_options, permissions, None).await
        }
        SessionTarget::CreateNew { persistence } => {
            create_session(
                client,
                cwd_str,
                options,
                model_options,
                permissions,
                persistence,
            )
            .await
        }
    }
}

async fn find_latest_session(
    client: &Client,
    cwd_str: &str,
    exact_cwd: bool,
) -> anyhow::Result<Option<Session>> {
    let mut query = ListSessionsQuery::new()
        .with_archived(ArchivedFilter::False)
        .with_limit(1);
    query = if exact_cwd {
        query.with_cwd(cwd_str.to_owned())
    } else {
        query.with_project_cwd(cwd_str.to_owned())
    };
    let page = client.list_sessions(query).await?;
    Ok(page.data.into_iter().next())
}

async fn create_session(
    client: &Client,
    cwd_str: String,
    options: &RunOptionsArgs,
    model_options: Option<ModelOptionsPatch>,
    permissions: Option<PermissionsConfigDto>,
    persistence: Option<SessionStorage>,
) -> anyhow::Result<Session> {
    let session = client
        .create_session(CreateSessionRequest {
            cwd: Some(cwd_str),
            model_id: options.model.clone(),
            options: model_options,
            permissions,
            max_steps: options.max_steps,
            persistence,
            ..CreateSessionRequest::default()
        })
        .await?;
    Ok(session)
}
