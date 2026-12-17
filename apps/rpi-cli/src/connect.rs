//! Unified client assembly (`LocalClient` + `ServerHost` vs `HttpClient`) and session resolution.

use crate::{
    args::{ConnectArgs, SessionArgs},
    config_cmd,
    error::CliError,
};
use anyhow::{Context, bail};
use rpi_client::{Client, ListSessionsQuery};
use rpi_protocol::{
    ArchivedFilter, CreateSessionRequest, ModelOptionsPatch, OpenSessionRequest, PermissionModeDto,
    PermissionsConfigDto, Session, SessionId,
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

/// Resolves the canonical working directory from an optional CLI `--cwd` path.
pub(crate) fn resolve_cwd(explicit: Option<&Path>) -> anyhow::Result<PathBuf> {
    let raw = match explicit {
        Some(path) => path.to_path_buf(),
        None => std::env::current_dir().context("resolving current working directory")?,
    };
    Ok(raw.canonicalize().unwrap_or(raw))
}

/// Connects to either a remote `rpi-server` (`--server` / `RPI_SERVER`) or starts a local
/// embedded [`ServerHost`] backed by unified `config.toml` layers.
///
/// Local embedded sessions default `allow_full_access = true` so the local user can opt into
/// `Full Access` from `/permissions` or `--approval full-access`; remote `rpi serve` daemons keep
/// `allow_full_access = false` unless explicitly opted in.
pub(crate) async fn connect(args: &ConnectArgs) -> anyhow::Result<ConnectedClient> {
    let cwd = resolve_cwd(args.cwd.as_deref())?;
    if let Some(server) = args.server.as_deref() {
        return connect_remote(server, args.token.clone(), Some(&cwd));
    }

    let overrides = BootstrapOverrides {
        cwd: Some(cwd.clone()),
        session_dir: args.session_dir.clone(),
        allow_full_access: Some(true),
        ..BootstrapOverrides::default()
    };

    let loaded = config_cmd::load_host_config(args.config.as_deref(), &cwd)
        .with_context(|| format!("loading configuration in {}", cwd.display()))?;
    let host = ServerHost::from_loaded(loaded, overrides)
        .await
        .with_context(|| format!("starting embedded host in {}", cwd.display()))?;
    let client = Client::local(std::sync::Arc::clone(host.core()));
    Ok(ConnectedClient {
        client,
        host: Some(host),
        label: "local".into(),
        cwd,
    })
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

/// Resolves or creates the initial session according to `-r`, `-c`, or fresh creation.
pub(crate) async fn resolve_session(
    client: &Client,
    session_args: &SessionArgs,
    default_approval: Option<PermissionModeDto>,
    cwd: &Path,
) -> anyhow::Result<Session> {
    let model_options = session_args.reasoning.map(|reasoning| ModelOptionsPatch {
        reasoning: Some(reasoning.into()),
        ..ModelOptionsPatch::default()
    });

    let permissions = session_args
        .approval
        .map(PermissionModeDto::from)
        .or(default_approval)
        .map(|mode| PermissionsConfigDto {
            mode,
            rules: Vec::new(),
        });

    if let Some(raw_id) = session_args.resume.as_deref() {
        let session_id: SessionId = raw_id.parse().map_err(|err| {
            CliError::invalid_arg(format!("invalid session id `{raw_id}`: {err}"))
        })?;
        let opened = client
            .open_session(
                &session_id,
                OpenSessionRequest {
                    model_id: session_args.model.clone(),
                    options: model_options,
                    permissions,
                    max_steps: session_args.max_steps,
                    approval_timeout_ms: None,
                },
            )
            .await?;
        return Ok(opened.session);
    }

    let cwd_str = cwd.to_string_lossy().into_owned();
    if session_args.continue_session {
        let page = client
            .list_sessions(
                ListSessionsQuery::new()
                    .with_cwd(cwd_str.clone())
                    .with_archived(ArchivedFilter::False)
                    .with_limit(1),
            )
            .await?;
        let Some(latest) = page.data.into_iter().next() else {
            bail!(
                "no previous session found for `{cwd_str}`; start a new session without `-c`/`--continue`"
            );
        };
        let opened = client
            .open_session(
                &latest.id,
                OpenSessionRequest {
                    model_id: session_args.model.clone(),
                    options: model_options,
                    permissions,
                    max_steps: session_args.max_steps,
                    approval_timeout_ms: None,
                },
            )
            .await?;
        return Ok(opened.session);
    }

    let session = client
        .create_session(CreateSessionRequest {
            cwd: Some(cwd_str),
            model_id: session_args.model.clone(),
            options: model_options,
            permissions,
            max_steps: session_args.max_steps,
            ..CreateSessionRequest::default()
        })
        .await?;
    Ok(session)
}
