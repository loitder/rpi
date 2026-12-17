//! Unified client assembly (`LocalClient` + `ServerHost` vs `HttpClient`) and session resolution.

use crate::{
    args::{LocalHostArgs, RunOptionsArgs, TargetArgs},
    doctor_cmd,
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

/// Strategy for selecting or creating the initial session.
pub(crate) enum SessionTarget<'a> {
    /// Always create a fresh session.
    CreateNew,
    /// Open a specific session by ID (`ses_*`).
    OpenId(&'a str),
    /// Open the most recently updated non-archived session in `cwd`, or fail if none exists.
    ResumeLatest,
    /// Open the most recently updated non-archived session in `cwd`, or create a new one if none exists.
    AttachLatestOrCreate,
}

/// Resolves the canonical working directory from an optional CLI `-C/--cwd` path.
pub(crate) fn resolve_cwd(explicit: Option<&Path>) -> anyhow::Result<PathBuf> {
    let raw = match explicit {
        Some(path) => path.to_path_buf(),
        None => std::env::current_dir().context("resolving current working directory")?,
    };
    Ok(raw.canonicalize().unwrap_or(raw))
}

/// Starts a local in-process embedded [`ServerHost`] backed by unified `config.toml` layers.
///
/// Local embedded sessions default `allow_full_access = true` so the local user can opt into
/// `Full Access` from `/permissions` or `--mode full-access`; remote `rpi serve` daemons keep
/// `allow_full_access = false` unless explicitly opted in.
pub(crate) async fn connect_local(args: &LocalHostArgs) -> anyhow::Result<ConnectedClient> {
    let cwd = resolve_cwd(args.cwd.as_deref())?;
    let overrides = BootstrapOverrides {
        cwd: Some(cwd.clone()),
        session_dir: args.session_dir.clone(),
        allow_full_access: Some(true),
        ..BootstrapOverrides::default()
    };

    let loaded = doctor_cmd::load_host_config(args.config.as_deref(), &cwd)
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

/// Connects to a remote `rpi-server` when `--attach` / `RPI_SERVER` is set, or starts a local
/// embedded [`ServerHost`] otherwise.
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
        SessionTarget::OpenId(raw_id) => {
            let session_id: SessionId = raw_id.parse().map_err(|err| {
                CliError::invalid_arg(format!("invalid session id `{raw_id}`: {err}"))
            })?;
            let opened = client.open_session(&session_id, open_request()).await?;
            Ok(opened.session)
        }
        SessionTarget::ResumeLatest => {
            let latest = find_latest_session(client, &cwd_str).await?;
            let Some(latest) = latest else {
                bail!("no previous session found for `{cwd_str}`; start a new session with `rpi`");
            };
            let opened = client.open_session(&latest.id, open_request()).await?;
            Ok(opened.session)
        }
        SessionTarget::AttachLatestOrCreate => {
            if let Some(latest) = find_latest_session(client, &cwd_str).await? {
                let opened = client.open_session(&latest.id, open_request()).await?;
                return Ok(opened.session);
            }
            create_session(client, cwd_str, options, model_options, permissions).await
        }
        SessionTarget::CreateNew => {
            create_session(client, cwd_str, options, model_options, permissions).await
        }
    }
}

async fn find_latest_session(client: &Client, cwd_str: &str) -> anyhow::Result<Option<Session>> {
    let page = client
        .list_sessions(
            ListSessionsQuery::new()
                .with_cwd(cwd_str.to_owned())
                .with_archived(ArchivedFilter::False)
                .with_limit(1),
        )
        .await?;
    Ok(page.data.into_iter().next())
}

async fn create_session(
    client: &Client,
    cwd_str: String,
    options: &RunOptionsArgs,
    model_options: Option<ModelOptionsPatch>,
    permissions: Option<PermissionsConfigDto>,
) -> anyhow::Result<Session> {
    let session = client
        .create_session(CreateSessionRequest {
            cwd: Some(cwd_str),
            model_id: options.model.clone(),
            options: model_options,
            permissions,
            max_steps: options.max_steps,
            ..CreateSessionRequest::default()
        })
        .await?;
    Ok(session)
}
