//! Tauri IPC commands bridging `rpi_client::Client`, local daemon lifecycle, connection profiles,
//! `$RPI_HOME/desktop.json` UI preferences, and redacted `$RPI_HOME/config.toml` settings.

use crate::{
    config_editor::{
        FetchProviderModelsInput, HostSettingsUpdate, HostSettingsView, fetch_provider_models,
        read_host_settings, save_host_settings,
    },
    daemon,
    error::DesktopError,
    keychain,
    state::{
        AccentPreset, ConnectionProfile, ConnectionProfileView, ConnectionSnapshot,
        ContentWidthPreset, DarkThemePreset, DesktopPreferences, DesktopState, FontSizePreset,
        LOCAL_PROFILE_ID, LightThemePreset, ProfileKind, SendShortcut, ThemeMode,
    },
};
use futures_util::StreamExt;
use rpi_client::{
    ArtifactLinesQuery, CloseMode, ListApprovalsQuery, ListItemsQuery, ListRunsQuery,
    ListSessionsQuery, ListStepsQuery, PageQuery,
    daemon::{DaemonStatus, StopDaemonOutcome},
};
use rpi_protocol::node::HistoryNode;
use rpi_protocol::{
    ApprovalId, ApprovalReply, ApprovalRequest, ApprovalStatusFilter, ArchivedFilter, ArtifactId,
    ArtifactLinesPage, CheckoutRequest, CheckoutResponse, ClearInputsResponse,
    CloseSessionResponse, CompactSessionRequest, CompactSessionResponse, CreateSessionRequest,
    DeleteSessionResponse, EnqueueInputRequest, EnqueueInputResponse, ExpandSkillRequest,
    ExpandSkillResponse, ForkSessionRequest, Item, ItemId, ListPage, ModelInfo, OpenSessionRequest,
    OpenSessionResponse, PruneSessionRequest, PruneSessionResponse, PublicConfig,
    RevokeGrantResponse, Run, RunId, ServerEvent, ServerInfo, Session, SessionContextView,
    SessionId, SessionPermissionsView, SessionResources, SessionScopeFilter, SessionTreeView,
    SortOrder, StartRunRequest, StepSummary, UpdateSessionPermissionsRequest, UpdateSessionRequest,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, State, ipc::Channel};

/// Event pushed over the Tauri Channel for real-time global SSE delivery.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StreamMessage {
    /// Standard control-plane `ServerEvent` frame.
    Event { event: Box<ServerEvent> },
    /// Transport stream error (the frontend should resync after reconnecting).
    Error { message: String },
    /// Global event stream closed cleanly.
    Closed,
}

fn parse_session_id(raw: &str) -> Result<SessionId, DesktopError> {
    raw.parse()
        .map_err(|err| DesktopError::InvalidInput(format!("invalid session id `{raw}`: {err}")))
}

fn parse_run_id(raw: &str) -> Result<RunId, DesktopError> {
    raw.parse()
        .map_err(|err| DesktopError::InvalidInput(format!("invalid run id `{raw}`: {err}")))
}

fn parse_approval_id(raw: &str) -> Result<ApprovalId, DesktopError> {
    raw.parse()
        .map_err(|err| DesktopError::InvalidInput(format!("invalid approval id `{raw}`: {err}")))
}

fn parse_artifact_id(raw: &str) -> Result<ArtifactId, DesktopError> {
    raw.parse()
        .map_err(|err| DesktopError::InvalidInput(format!("invalid artifact id `{raw}`: {err}")))
}

fn parse_item_id(raw: &str) -> Result<ItemId, DesktopError> {
    raw.parse()
        .map_err(|err| DesktopError::InvalidInput(format!("invalid node id `{raw}`: {err}")))
}

// =============================================================================
// Connection, Profiles & Local Daemon Lifecycle
// =============================================================================

#[tauri::command]
pub async fn connect_active_profile(
    state: State<'_, DesktopState>,
) -> Result<ConnectionSnapshot, DesktopError> {
    let profile_id = state.prefs.read().await.active_profile_id.clone();
    state.connect_profile(&profile_id).await
}

#[tauri::command]
pub async fn connect_profile(
    state: State<'_, DesktopState>,
    profile_id: String,
) -> Result<ConnectionSnapshot, DesktopError> {
    state.abort_event_stream().await;
    state.connect_profile(&profile_id).await
}

#[tauri::command]
pub async fn get_connection_snapshot(
    state: State<'_, DesktopState>,
) -> Result<Option<ConnectionSnapshot>, DesktopError> {
    let active = state.active.read().await.clone();
    let Some(conn) = active else {
        return Ok(None);
    };
    let info = conn.client.info().await.ok();
    Ok(Some(ConnectionSnapshot {
        connected: info.is_some(),
        profile_id: conn.profile_id,
        profile_name: conn.profile_name,
        kind: conn.kind,
        endpoint: conn.endpoint,
        server_version: info.as_ref().map(|i| i.version.clone()),
        protocol_version: info.as_ref().map(|i| i.protocol_version.clone()),
        loaded_sessions: info.map_or(0, |i| i.loaded_sessions),
    }))
}

#[tauri::command]
pub async fn list_profiles(
    state: State<'_, DesktopState>,
) -> Result<Vec<ConnectionProfileView>, DesktopError> {
    let prefs = state.prefs.read().await;
    Ok(prefs
        .profiles
        .iter()
        .map(|p| p.to_view(&state.home))
        .collect())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpsertProfileInput {
    pub id: String,
    pub name: String,
    pub kind: ProfileKind,
    #[serde(default)]
    pub endpoint: Option<String>,
    /// Optional Bearer token written to OS Keychain (omitted leaves existing token untouched).
    #[serde(default)]
    pub token: Option<String>,
}

#[tauri::command]
pub async fn upsert_profile(
    state: State<'_, DesktopState>,
    input: UpsertProfileInput,
) -> Result<Vec<ConnectionProfileView>, DesktopError> {
    let id = input.id.trim().to_owned();
    let name = input.name.trim().to_owned();
    if id.is_empty() || name.is_empty() {
        return Err(DesktopError::InvalidInput(
            "profile id and name must not be empty".into(),
        ));
    }
    if id == LOCAL_PROFILE_ID {
        return Err(DesktopError::InvalidInput(
            "the built-in Local Daemon profile cannot be overwritten".into(),
        ));
    }
    if input.kind == ProfileKind::LocalDaemon {
        return Err(DesktopError::InvalidInput(
            "only one Local Daemon profile is supported".into(),
        ));
    }
    let endpoint = input
        .endpoint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| DesktopError::InvalidInput("endpoint URL is required".into()))?
        .to_owned();
    // Validate URI syntax up front via rpi-client Endpoint parser.
    let _ = rpi_client::Endpoint::parse(&endpoint)?;

    if let Some(token) = input.token {
        keychain::save_token(&id, &token)?;
    }

    let mut prefs = state.prefs.write().await;
    let profile = ConnectionProfile {
        id: id.clone(),
        name,
        kind: input.kind,
        endpoint: Some(endpoint),
    };
    if let Some(existing) = prefs.profiles.iter_mut().find(|p| p.id == id) {
        *existing = profile;
    } else {
        prefs.profiles.push(profile);
    }
    prefs.ensure_invariants();
    prefs.save(&state.home.desktop_state_file())?;
    Ok(prefs
        .profiles
        .iter()
        .map(|p| p.to_view(&state.home))
        .collect())
}

#[tauri::command]
pub async fn delete_profile(
    state: State<'_, DesktopState>,
    profile_id: String,
) -> Result<Vec<ConnectionProfileView>, DesktopError> {
    if profile_id == LOCAL_PROFILE_ID {
        return Err(DesktopError::InvalidInput(
            "the built-in Local Daemon profile cannot be deleted".into(),
        ));
    }
    let _ = keychain::delete_token(&profile_id);
    let mut prefs = state.prefs.write().await;
    prefs.profiles.retain(|p| p.id != profile_id);
    prefs.ensure_invariants();
    prefs.save(&state.home.desktop_state_file())?;
    Ok(prefs
        .profiles
        .iter()
        .map(|p| p.to_view(&state.home))
        .collect())
}

#[tauri::command]
pub async fn get_daemon_status(
    state: State<'_, DesktopState>,
) -> Result<DaemonStatus, DesktopError> {
    daemon::local_daemon_status(&state.home).await
}

#[tauri::command]
pub async fn restart_local_daemon(
    state: State<'_, DesktopState>,
    force: bool,
) -> Result<ConnectionSnapshot, DesktopError> {
    state.abort_event_stream().await;
    let (client, status) = daemon::restart_local_daemon(&state.home, force).await?;
    let endpoint = state.home.daemon_socket_endpoint();

    let is_local_active = state
        .active
        .read()
        .await
        .as_ref()
        .is_none_or(|conn| conn.kind == ProfileKind::LocalDaemon);
    if is_local_active {
        let mut active = state.active.write().await;
        *active = Some(crate::state::ActiveConnection {
            client,
            profile_id: LOCAL_PROFILE_ID.into(),
            profile_name: "Local Daemon".into(),
            kind: ProfileKind::LocalDaemon,
            endpoint: endpoint.clone(),
        });
    }

    Ok(ConnectionSnapshot {
        connected: status.running,
        profile_id: LOCAL_PROFILE_ID.into(),
        profile_name: "Local Daemon".into(),
        kind: ProfileKind::LocalDaemon,
        endpoint,
        server_version: status.version,
        protocol_version: status.protocol_version,
        loaded_sessions: status.loaded_sessions,
    })
}

#[tauri::command]
pub async fn stop_local_daemon(
    state: State<'_, DesktopState>,
    force: bool,
) -> Result<StopDaemonOutcome, DesktopError> {
    daemon::stop_local_daemon(&state.home, force).await
}

#[tauri::command]
pub async fn read_daemon_logs(
    state: State<'_, DesktopState>,
    lines: Option<usize>,
) -> Result<String, DesktopError> {
    daemon::local_daemon_logs(&state.home, lines.unwrap_or(120))
}

// =============================================================================
// Desktop UI Preferences (`$RPI_HOME/desktop.json`) & Host Settings (`config.toml`)
// =============================================================================

#[tauri::command]
pub async fn get_desktop_preferences(
    state: State<'_, DesktopState>,
) -> Result<DesktopPreferences, DesktopError> {
    Ok(state.prefs.read().await.clone())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopPreferencesPatch {
    pub pinned_workspaces: Option<Vec<String>>,
    pub sidebar_collapsed: Option<bool>,
    pub right_surface_open: Option<bool>,
    pub right_surface_tab: Option<String>,
    pub right_surface_width: Option<u32>,
    pub stop_idle_daemon_on_exit: Option<bool>,
    pub theme_mode: Option<ThemeMode>,
    pub light_theme: Option<LightThemePreset>,
    pub dark_theme: Option<DarkThemePreset>,
    pub accent: Option<AccentPreset>,
    pub font_size: Option<FontSizePreset>,
    pub content_width: Option<ContentWidthPreset>,
    pub send_shortcut: Option<SendShortcut>,
    pub default_expand_reasoning: Option<bool>,
    pub default_expand_tools: Option<bool>,
    pub notify_on_approval: Option<bool>,
    pub notify_on_run_complete: Option<bool>,
}

#[tauri::command]
pub async fn update_desktop_preferences(
    state: State<'_, DesktopState>,
    patch: DesktopPreferencesPatch,
) -> Result<DesktopPreferences, DesktopError> {
    let mut prefs = state.prefs.write().await;
    if let Some(workspaces) = patch.pinned_workspaces {
        prefs.pinned_workspaces = workspaces;
    }
    if let Some(collapsed) = patch.sidebar_collapsed {
        prefs.sidebar_collapsed = collapsed;
    }
    if let Some(open) = patch.right_surface_open {
        prefs.right_surface_open = open;
    }
    if let Some(tab) = patch.right_surface_tab {
        prefs.right_surface_tab = tab;
    }
    if let Some(width) = patch.right_surface_width {
        prefs.right_surface_width = width.clamp(260, 720);
    }
    if let Some(stop_on_exit) = patch.stop_idle_daemon_on_exit {
        prefs.stop_idle_daemon_on_exit = stop_on_exit;
    }
    if let Some(theme_mode) = patch.theme_mode {
        prefs.theme_mode = theme_mode;
    }
    if let Some(light_theme) = patch.light_theme {
        prefs.light_theme = light_theme;
    }
    if let Some(dark_theme) = patch.dark_theme {
        prefs.dark_theme = dark_theme;
    }
    if let Some(accent) = patch.accent {
        prefs.accent = accent;
    }
    if let Some(font_size) = patch.font_size {
        prefs.font_size = font_size;
    }
    if let Some(content_width) = patch.content_width {
        prefs.content_width = content_width;
    }
    if let Some(send_shortcut) = patch.send_shortcut {
        prefs.send_shortcut = send_shortcut;
    }
    if let Some(expand_reasoning) = patch.default_expand_reasoning {
        prefs.default_expand_reasoning = expand_reasoning;
    }
    if let Some(expand_tools) = patch.default_expand_tools {
        prefs.default_expand_tools = expand_tools;
    }
    if let Some(notify_approval) = patch.notify_on_approval {
        prefs.notify_on_approval = notify_approval;
    }
    if let Some(notify_complete) = patch.notify_on_run_complete {
        prefs.notify_on_run_complete = notify_complete;
    }
    prefs.ensure_invariants();
    prefs.save(&state.home.desktop_state_file())?;
    Ok(prefs.clone())
}

#[tauri::command]
pub async fn get_host_settings(
    state: State<'_, DesktopState>,
) -> Result<HostSettingsView, DesktopError> {
    read_host_settings(&state.home)
}

#[tauri::command]
pub async fn update_host_settings(
    state: State<'_, DesktopState>,
    update: HostSettingsUpdate,
) -> Result<HostSettingsView, DesktopError> {
    save_host_settings(&state.home, update)
}

#[tauri::command]
pub async fn fetch_provider_models_cmd(
    state: State<'_, DesktopState>,
    input: FetchProviderModelsInput,
) -> Result<Vec<String>, DesktopError> {
    fetch_provider_models(&state.home, input).await
}

#[tauri::command]
pub fn update_tray_summary(app: AppHandle, active_runs: usize, pending_approvals: usize) {
    if let Some(tray) = app.tray_by_id("main-tray") {
        let tooltip = if pending_approvals > 0 {
            format!("rpi — {pending_approvals} approval(s) waiting · {active_runs} active")
        } else if active_runs > 0 {
            format!("rpi — {active_runs} active run(s)")
        } else {
            "rpi Desktop".to_owned()
        };
        let _ = tray.set_tooltip(Some(&tooltip));
    }
}

#[tauri::command]
pub fn focus_main_window(app: AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

// =============================================================================
// Global SSE Event Subscription
// =============================================================================

#[tauri::command]
pub async fn subscribe_global_events(
    state: State<'_, DesktopState>,
    channel: Channel<StreamMessage>,
) -> Result<(), DesktopError> {
    state.abort_event_stream().await;
    let client = state.client().await?;
    let mut stream = client.subscribe_global(&[], None).await?;

    let handle = tokio::spawn(async move {
        while let Some(frame) = stream.next().await {
            match frame {
                Ok(event) => {
                    if channel
                        .send(StreamMessage::Event {
                            event: Box::new(event),
                        })
                        .is_err()
                    {
                        break;
                    }
                }
                Err(err) => {
                    let _ = channel.send(StreamMessage::Error {
                        message: err.to_string(),
                    });
                    break;
                }
            }
        }
        let _ = channel.send(StreamMessage::Closed);
    });

    *state.event_stream_task.lock().await = Some(handle);
    Ok(())
}

// =============================================================================
// RpiClient Control-Plane Commands (1:1 Wire Parity)
// =============================================================================

#[tauri::command]
pub async fn server_info(state: State<'_, DesktopState>) -> Result<ServerInfo, DesktopError> {
    let client = state.client().await?;
    Ok(client.info().await?)
}

#[tauri::command]
pub async fn public_config(state: State<'_, DesktopState>) -> Result<PublicConfig, DesktopError> {
    let client = state.client().await?;
    Ok(client.public_config().await?)
}

#[tauri::command]
pub async fn list_models(
    state: State<'_, DesktopState>,
    cursor: Option<String>,
    limit: Option<usize>,
) -> Result<ListPage<ModelInfo>, DesktopError> {
    let client = state.client().await?;
    let mut query = PageQuery::new();
    if let Some(c) = cursor {
        query = query.with_cursor(c);
    }
    if let Some(l) = limit {
        query = query.with_limit(l);
    }
    Ok(client.list_models(query).await?)
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListSessionsInput {
    pub scope: Option<SessionScopeFilter>,
    pub cwd: Option<String>,
    pub archived: Option<ArchivedFilter>,
    pub cursor: Option<String>,
    pub limit: Option<usize>,
}

#[tauri::command]
pub async fn list_sessions(
    state: State<'_, DesktopState>,
    input: Option<ListSessionsInput>,
) -> Result<ListPage<Session>, DesktopError> {
    let client = state.client().await?;
    let input = input.unwrap_or_default();
    let mut query = ListSessionsQuery::new();
    if let Some(scope) = input.scope {
        query = query.with_scope(scope);
    }
    if let Some(cwd) = input.cwd {
        query = query.with_cwd(cwd);
    }
    if let Some(archived) = input.archived {
        query = query.with_archived(archived);
    }
    if let Some(cursor) = input.cursor {
        query = query.with_cursor(cursor);
    }
    if let Some(limit) = input.limit {
        query = query.with_limit(limit);
    }
    Ok(client.list_sessions(query).await?)
}

#[tauri::command]
pub async fn create_session(
    state: State<'_, DesktopState>,
    req: CreateSessionRequest,
) -> Result<Session, DesktopError> {
    let client = state.client().await?;
    Ok(client.create_session(req).await?)
}

#[tauri::command]
pub async fn get_session(
    state: State<'_, DesktopState>,
    session_id: String,
) -> Result<Session, DesktopError> {
    let client = state.client().await?;
    let id = parse_session_id(&session_id)?;
    Ok(client.get_session(&id).await?)
}

#[tauri::command]
pub async fn update_session(
    state: State<'_, DesktopState>,
    session_id: String,
    req: UpdateSessionRequest,
) -> Result<Session, DesktopError> {
    let client = state.client().await?;
    let id = parse_session_id(&session_id)?;
    Ok(client.update_session(&id, req).await?)
}

#[tauri::command]
pub async fn open_session(
    state: State<'_, DesktopState>,
    session_id: String,
    req: Option<OpenSessionRequest>,
) -> Result<OpenSessionResponse, DesktopError> {
    let client = state.client().await?;
    let id = parse_session_id(&session_id)?;
    Ok(client.open_session(&id, req.unwrap_or_default()).await?)
}

#[tauri::command]
pub async fn close_session(
    state: State<'_, DesktopState>,
    session_id: String,
    force: Option<bool>,
) -> Result<CloseSessionResponse, DesktopError> {
    let client = state.client().await?;
    let id = parse_session_id(&session_id)?;
    let mode = if force.unwrap_or(false) {
        CloseMode::Force
    } else {
        CloseMode::Graceful
    };
    Ok(client.close_session(&id, mode).await?)
}

#[tauri::command]
pub async fn delete_session(
    state: State<'_, DesktopState>,
    session_id: String,
    force: Option<bool>,
) -> Result<DeleteSessionResponse, DesktopError> {
    let client = state.client().await?;
    let id = parse_session_id(&session_id)?;
    let mode = if force.unwrap_or(false) {
        CloseMode::Force
    } else {
        CloseMode::Graceful
    };
    Ok(client.delete_session(&id, mode).await?)
}

#[tauri::command]
pub async fn fork_session(
    state: State<'_, DesktopState>,
    session_id: String,
    req: Option<ForkSessionRequest>,
) -> Result<Session, DesktopError> {
    let client = state.client().await?;
    let id = parse_session_id(&session_id)?;
    Ok(client.fork_session(&id, req.unwrap_or_default()).await?)
}

#[tauri::command]
pub async fn session_resources(
    state: State<'_, DesktopState>,
    session_id: String,
) -> Result<SessionResources, DesktopError> {
    let client = state.client().await?;
    let id = parse_session_id(&session_id)?;
    Ok(client.session_resources(&id).await?)
}

#[tauri::command]
pub async fn expand_skill(
    state: State<'_, DesktopState>,
    session_id: String,
    name: String,
    req: Option<ExpandSkillRequest>,
) -> Result<ExpandSkillResponse, DesktopError> {
    let client = state.client().await?;
    let id = parse_session_id(&session_id)?;
    Ok(client
        .expand_skill(&id, &name, req.unwrap_or_default())
        .await?)
}

#[tauri::command]
pub async fn get_session_permissions(
    state: State<'_, DesktopState>,
    session_id: String,
) -> Result<SessionPermissionsView, DesktopError> {
    let client = state.client().await?;
    let id = parse_session_id(&session_id)?;
    Ok(client.get_session_permissions(&id).await?)
}

#[tauri::command]
pub async fn update_session_permissions(
    state: State<'_, DesktopState>,
    session_id: String,
    req: UpdateSessionPermissionsRequest,
) -> Result<SessionPermissionsView, DesktopError> {
    let client = state.client().await?;
    let id = parse_session_id(&session_id)?;
    Ok(client.update_session_permissions(&id, req).await?)
}

#[tauri::command]
pub async fn revoke_session_grant(
    state: State<'_, DesktopState>,
    session_id: String,
    grant_id: String,
) -> Result<RevokeGrantResponse, DesktopError> {
    let client = state.client().await?;
    let id = parse_session_id(&session_id)?;
    Ok(client.revoke_session_grant(&id, &grant_id).await?)
}

#[tauri::command]
pub async fn clear_session_grants(
    state: State<'_, DesktopState>,
    session_id: String,
) -> Result<RevokeGrantResponse, DesktopError> {
    let client = state.client().await?;
    let id = parse_session_id(&session_id)?;
    Ok(client.clear_session_grants(&id).await?)
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListItemsInput {
    pub cursor: Option<String>,
    pub limit: Option<usize>,
    pub order: Option<SortOrder>,
}

#[tauri::command]
pub async fn list_items(
    state: State<'_, DesktopState>,
    session_id: String,
    input: Option<ListItemsInput>,
) -> Result<ListPage<Item>, DesktopError> {
    let client = state.client().await?;
    let id = parse_session_id(&session_id)?;
    let input = input.unwrap_or_default();
    let mut query = ListItemsQuery::new();
    if let Some(cursor) = input.cursor {
        query = query.with_cursor(cursor);
    }
    if let Some(limit) = input.limit {
        query = query.with_limit(limit);
    }
    if let Some(order) = input.order {
        query = query.with_order(order);
    }
    Ok(client.list_items(&id, query).await?)
}

#[tauri::command]
pub async fn get_session_context(
    state: State<'_, DesktopState>,
    session_id: String,
) -> Result<SessionContextView, DesktopError> {
    let client = state.client().await?;
    let id = parse_session_id(&session_id)?;
    Ok(client.get_session_context(&id).await?)
}

#[tauri::command]
pub async fn read_artifact_lines(
    state: State<'_, DesktopState>,
    session_id: String,
    artifact_id: String,
    offset: Option<usize>,
    limit: Option<usize>,
) -> Result<ArtifactLinesPage, DesktopError> {
    let client = state.client().await?;
    let sid = parse_session_id(&session_id)?;
    let aid = parse_artifact_id(&artifact_id)?;
    let mut query = ArtifactLinesQuery::new();
    if let Some(offset) = offset {
        query = query.with_offset(offset);
    }
    if let Some(limit) = limit {
        query = query.with_limit(limit);
    }
    Ok(client.read_artifact_lines(&sid, &aid, query).await?)
}

#[tauri::command]
pub async fn prune_session(
    state: State<'_, DesktopState>,
    session_id: String,
    req: Option<PruneSessionRequest>,
) -> Result<PruneSessionResponse, DesktopError> {
    let client = state.client().await?;
    let id = parse_session_id(&session_id)?;
    Ok(client.prune_session(&id, req.unwrap_or_default()).await?)
}

#[tauri::command]
pub async fn compact_session(
    state: State<'_, DesktopState>,
    session_id: String,
    req: Option<CompactSessionRequest>,
) -> Result<CompactSessionResponse, DesktopError> {
    let client = state.client().await?;
    let id = parse_session_id(&session_id)?;
    Ok(client.compact_session(&id, req.unwrap_or_default()).await?)
}

#[tauri::command]
pub async fn session_tree(
    state: State<'_, DesktopState>,
    session_id: String,
) -> Result<SessionTreeView, DesktopError> {
    let client = state.client().await?;
    let id = parse_session_id(&session_id)?;
    Ok(client.session_tree(&id).await?)
}

#[tauri::command]
pub async fn session_node(
    state: State<'_, DesktopState>,
    session_id: String,
    node_id: String,
) -> Result<HistoryNode, DesktopError> {
    let client = state.client().await?;
    let sid = parse_session_id(&session_id)?;
    let nid = parse_item_id(&node_id)?;
    Ok(client.session_node(&sid, &nid).await?)
}

#[tauri::command]
pub async fn checkout_session(
    state: State<'_, DesktopState>,
    session_id: String,
    req: CheckoutRequest,
) -> Result<CheckoutResponse, DesktopError> {
    let client = state.client().await?;
    let id = parse_session_id(&session_id)?;
    Ok(client.checkout_session(&id, req).await?)
}

#[tauri::command]
pub async fn list_runs(
    state: State<'_, DesktopState>,
    session_id: String,
    cursor: Option<String>,
    limit: Option<usize>,
) -> Result<ListPage<Run>, DesktopError> {
    let client = state.client().await?;
    let id = parse_session_id(&session_id)?;
    let mut query = ListRunsQuery::new();
    if let Some(c) = cursor {
        query = query.with_cursor(c);
    }
    if let Some(l) = limit {
        query = query.with_limit(l);
    }
    Ok(client.list_runs(&id, query).await?)
}

#[tauri::command]
pub async fn start_run(
    state: State<'_, DesktopState>,
    session_id: String,
    req: StartRunRequest,
    idempotency_key: Option<String>,
) -> Result<Run, DesktopError> {
    let client = state.client().await?;
    let id = parse_session_id(&session_id)?;
    Ok(client
        .start_run(&id, req, idempotency_key.as_deref())
        .await?)
}

#[tauri::command]
pub async fn list_steps(
    state: State<'_, DesktopState>,
    session_id: String,
    run_id: Option<String>,
    order: Option<SortOrder>,
    cursor: Option<String>,
    limit: Option<usize>,
) -> Result<ListPage<StepSummary>, DesktopError> {
    let client = state.client().await?;
    let sid = parse_session_id(&session_id)?;
    let mut query = ListStepsQuery::new();
    if let Some(raw_run) = run_id {
        query = query.with_run_id(parse_run_id(&raw_run)?);
    }
    if let Some(ord) = order {
        query = query.with_order(ord);
    }
    if let Some(c) = cursor {
        query = query.with_cursor(c);
    }
    if let Some(l) = limit {
        query = query.with_limit(l);
    }
    Ok(client.list_steps(&sid, query).await?)
}

#[tauri::command]
pub async fn enqueue_input(
    state: State<'_, DesktopState>,
    session_id: String,
    run_id: String,
    req: EnqueueInputRequest,
) -> Result<EnqueueInputResponse, DesktopError> {
    let client = state.client().await?;
    let sid = parse_session_id(&session_id)?;
    let rid = parse_run_id(&run_id)?;
    Ok(client.enqueue_input(&sid, &rid, req).await?)
}

#[tauri::command]
pub async fn clear_inputs(
    state: State<'_, DesktopState>,
    session_id: String,
    run_id: String,
) -> Result<ClearInputsResponse, DesktopError> {
    let client = state.client().await?;
    let sid = parse_session_id(&session_id)?;
    let rid = parse_run_id(&run_id)?;
    Ok(client.clear_inputs(&sid, &rid).await?)
}

#[tauri::command]
pub async fn cancel_run(
    state: State<'_, DesktopState>,
    session_id: String,
    run_id: String,
) -> Result<Run, DesktopError> {
    let client = state.client().await?;
    let sid = parse_session_id(&session_id)?;
    let rid = parse_run_id(&run_id)?;
    Ok(client.cancel_run(&sid, &rid).await?)
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListApprovalsInput {
    pub session_id: Option<String>,
    pub status: Option<ApprovalStatusFilter>,
    pub cursor: Option<String>,
    pub limit: Option<usize>,
}

#[tauri::command]
pub async fn list_approvals(
    state: State<'_, DesktopState>,
    input: Option<ListApprovalsInput>,
) -> Result<ListPage<ApprovalRequest>, DesktopError> {
    let client = state.client().await?;
    let input = input.unwrap_or_default();
    let mut query = ListApprovalsQuery::new();
    if let Some(sid) = input.session_id {
        query = query.with_session_id(parse_session_id(&sid)?);
    }
    if let Some(status) = input.status {
        query = query.with_status(status);
    }
    if let Some(cursor) = input.cursor {
        query = query.with_cursor(cursor);
    }
    if let Some(limit) = input.limit {
        query = query.with_limit(limit);
    }
    Ok(client.list_approvals(query).await?)
}

#[tauri::command]
pub async fn reply_approval(
    state: State<'_, DesktopState>,
    approval_id: String,
    reply: ApprovalReply,
) -> Result<ApprovalRequest, DesktopError> {
    let client = state.client().await?;
    let id = parse_approval_id(&approval_id)?;
    Ok(client.reply_approval(&id, reply).await?)
}
