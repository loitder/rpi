//! Transport-independent `ServerCore` orchestrating sessions, runs, approvals, events, and lifecycle.
//!
//! This module is strictly transport-independent so future Route 2 adapters (JSON-RPC 2.0 /
//! ACP over `stdio://` or `ws://`) can invoke every operation directly.

pub mod approvals;
pub mod events;
pub mod idempotency;
pub mod lifecycle;
pub mod models;

use crate::{
    config::ServerConfig,
    core::{
        approvals::ApprovalIndex,
        events::{EventHub, EventStream},
        idempotency::{IdempotencyBegin, IdempotencyStore},
        models::ModelRegistry,
    },
    error::{ServerError, StartupError},
};
use rpi_config::{ConfigValueSource, ResolvedSessionDefaults, ResolvedWorkspaceConfig};
use rpi_harness::{
    ApprovalChannel, ApprovalOptions, ForkOptions, ItemQuery, ResourceCatalog, RunQuery, Runtime,
    SessionHandle, SessionListFilter, SessionOptions, SessionPersistence, SessionStore,
    WorkspaceOptions, apply_model_options_patch, reasoning_level_from_effort, tools::BuiltinTool,
};
use rpi_policy::CliPolicyArgs;
use rpi_protocol::{
    ApprovalId, ApprovalReply, ApprovalRequest, ApprovalStatusFilter, ArchivedFilter,
    CheckoutRequest, CheckoutResponse, ClearInputsResponse, CloseSessionRequest,
    CloseSessionResponse, CompactSessionRequest, CompactSessionResponse, CreateSessionRequest,
    DeleteSessionResponse, EnqueueInputRequest, EnqueueInputResponse, ExpandSkillRequest,
    ExpandSkillResponse, ForkSessionRequest, HealthResponse, InputDelivery, Item, ListPage,
    ModelInfo, OpenSessionRequest, OpenSessionResponse, PermissionsConfigDto, PersistenceMode,
    PublicConfig, ReadyResponse, ResourceEntry, RevokeGrantResponse, Run, RunId, ServerInfo,
    Session, SessionCloseReason, SessionId, SessionPermissionsView, SessionResources,
    SessionScopeFilter, SessionStatus, SessionTreeView, SortOrder, StartRunRequest, StepSummary,
    UpdateSessionPermissionsRequest, UpdateSessionRequest, WorkspaceTrustActionDto,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{sync::Notify, task::JoinHandle};

const DEFAULT_PAGE_LIMIT: usize = 50;
const MAX_PAGE_LIMIT: usize = 200;

static SESSION_ID_COUNTER: AtomicU64 = AtomicU64::new(1);

fn fresh_session_id() -> SessionId {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let seq = SESSION_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    SessionId::from_suffix(format!("{millis:x}_{seq}")).expect("generated session id is valid")
}

/// Transport-independent control-plane service backing HTTP REST/SSE and future RPC/ACP adapters.
pub struct ServerCore {
    config: ServerConfig,
    runtime: Runtime,
    store: SessionStore,
    models: ModelRegistry,
    events: EventHub,
    approvals: Arc<ApprovalIndex>,
    idempotency: IdempotencyStore,
    shutting_down: AtomicBool,
    shutdown_notify: Notify,
}

impl std::fmt::Debug for ServerCore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerCore")
            .field("listen", &self.config.listen)
            .field("session_dir", &self.config.session_dir)
            .field("shutting_down", &self.shutting_down.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl ServerCore {
    /// Validates `config` and constructs a new [`ServerCore`].
    ///
    /// # Errors
    /// Returns [`StartupError`] if `config` violates security or runtime invariants.
    pub fn new(config: ServerConfig, models: ModelRegistry) -> Result<Self, StartupError> {
        config.validate()?;
        let store = SessionStore::new(config.session_dir.clone());
        let events = EventHub::new(config.event_replay_capacity, config.event_channel_capacity);
        Ok(Self {
            config,
            runtime: Runtime::new(),
            store,
            models,
            events,
            approvals: Arc::new(ApprovalIndex::new()),
            idempotency: IdempotencyStore::new(),
            shutting_down: AtomicBool::new(false),
            shutdown_notify: Notify::new(),
        })
    }

    /// Borrows the validated server configuration.
    #[must_use]
    pub fn config(&self) -> &ServerConfig {
        &self.config
    }

    /// Borrows the underlying `rpi-harness` [`Runtime`].
    #[must_use]
    pub(crate) fn runtime(&self) -> &Runtime {
        &self.runtime
    }

    /// Borrows the [`EventHub`].
    #[must_use]
    pub(crate) fn event_hub(&self) -> &EventHub {
        &self.events
    }

    /// Returns `true` once graceful shutdown has been initiated.
    #[must_use]
    pub fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::SeqCst)
    }

    /// Resolves once graceful shutdown begins.
    pub(crate) async fn shutdown_notified(&self) {
        if self.is_shutting_down() {
            return;
        }
        self.shutdown_notify.notified().await;
    }

    /// Starts the background idle session auto-unloader task if configured.
    #[must_use]
    pub fn start_idle_unloader(self: &Arc<Self>) -> Option<JoinHandle<()>> {
        lifecycle::spawn_idle_unloader(Arc::clone(self))
    }

    /// Triggers one immediate idle-unload sweep (useful for deterministic testing).
    pub async fn sweep_idle_now(&self) {
        if let Some(timeout) = self.config.idle_unload.idle_timeout {
            lifecycle::sweep_idle_sessions(self, timeout).await;
        }
    }

    /// Marks the server as shutting down (`GET /readyz` returns `503`), stops background tasks,
    /// and cleanly closes all loaded session owners.
    ///
    /// # Errors
    /// Returns [`ServerError`] if any loaded session task reports a shutdown fault.
    pub async fn shutdown(&self) -> Result<(), ServerError> {
        self.shutting_down.store(true, Ordering::SeqCst);
        self.shutdown_notify.notify_waiters();
        self.runtime.shutdown().await.map_err(ServerError::from)
    }

    fn ensure_accepting(&self) -> Result<(), ServerError> {
        if self.is_shutting_down() {
            Err(ServerError::ServerShuttingDown)
        } else {
            Ok(())
        }
    }

    // -------------------------------------------------------------------------
    // System, Config & Model Discovery
    // -------------------------------------------------------------------------

    /// Process liveness probe (`GET /healthz`).
    #[must_use]
    pub fn health(&self) -> HealthResponse {
        HealthResponse {
            status: "ok".into(),
        }
    }

    /// Readiness probe (`GET /readyz`), returning `503 server_shutting_down` once shutdown starts.
    ///
    /// # Errors
    /// Returns [`ServerError::ServerShuttingDown`] during graceful shutdown.
    pub fn ready(&self) -> Result<ReadyResponse, ServerError> {
        if self.is_shutting_down() {
            return Err(ServerError::ServerShuttingDown);
        }
        Ok(ReadyResponse {
            ready: true,
            status: "ready".into(),
        })
    }

    /// Returns service version, protocol version, capabilities, and active loaded session count.
    pub async fn info(&self) -> ServerInfo {
        let loaded_sessions = self.runtime.loaded_handles().await.len();
        ServerInfo {
            name: "rpi-server".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            protocol_version: "v1".into(),
            features: vec![
                "sse".into(),
                "openapi-3.1".into(),
                "idempotency".into(),
                "approvals".into(),
                "unix-socket".into(),
                "idle-unload".into(),
            ],
            loaded_sessions,
        }
    }

    /// Returns sanitized default server configuration (`GET /v1/config`, never contains secrets).
    #[must_use]
    pub fn public_config(&self) -> PublicConfig {
        let default_cwd = std::fs::canonicalize(&self.config.default_cwd)
            .unwrap_or_else(|_| self.config.default_cwd.clone())
            .display()
            .to_string();
        let allowed_roots = self
            .config
            .allowed_roots
            .iter()
            .map(|p| {
                std::fs::canonicalize(p)
                    .unwrap_or_else(|_| p.clone())
                    .display()
                    .to_string()
            })
            .collect();
        let builtin_tools = self
            .config
            .default_builtin_tools
            .iter()
            .map(|tool| tool.as_str().to_owned())
            .collect();
        PublicConfig {
            default_cwd,
            allowed_roots,
            default_model_id: self.models.default_model_id().map(str::to_owned),
            permissions_ceiling: self.config.policy_ceiling.to_dto(),
            allow_full_access: self.config.policy_ceiling.allow_full_access,
            builtin_tools,
            default_max_steps: self.config.default_max_steps,
            default_approval_timeout_ms: self
                .config
                .default_approval_timeout
                .map(|d| d.as_millis().min(u128::from(u64::MAX)) as u64),
            idle_unload_seconds: self.config.idle_unload.idle_timeout.map(|d| d.as_secs()),
            config_files: self.config.config_files.clone(),
        }
    }

    /// Lists available sanitized model profiles (`GET /v1/models`).
    ///
    /// # Errors
    /// Returns [`ServerError::InvalidParameter`] for zero `limit` or [`ServerError::InvalidCursor`]
    /// for an unknown cursor.
    pub fn list_models(
        &self,
        cursor: Option<&str>,
        limit: Option<usize>,
    ) -> Result<ListPage<ModelInfo>, ServerError> {
        let limit = resolve_limit(limit)?;
        let models = self.models.list_info();
        let start = if let Some(cursor) = cursor {
            let pos = models.iter().position(|m| m.id == cursor).ok_or_else(|| {
                ServerError::InvalidCursor(format!("model cursor not found: {cursor}"))
            })?;
            pos + 1
        } else {
            0
        };
        let slice: Vec<ModelInfo> = models.into_iter().skip(start).take(limit + 1).collect();
        let has_more = slice.len() > limit;
        let data: Vec<ModelInfo> = slice.into_iter().take(limit).collect();
        let next_cursor = if has_more {
            data.last().map(|m| m.id.clone())
        } else {
            None
        };
        Ok(ListPage {
            data,
            has_more,
            next_cursor,
            meta: None,
        })
    }

    // -------------------------------------------------------------------------
    // Sessions
    // -------------------------------------------------------------------------

    /// Lists loaded and/or persisted sessions without acquiring write locks on unloaded sessions.
    ///
    /// # Errors
    /// Returns [`ServerError::InvalidParameter`] or [`ServerError::InvalidCursor`] on bad query
    /// parameters, or [`ServerError::SessionCorrupt`] if a persisted log fails validation.
    pub async fn list_sessions(
        &self,
        scope: SessionScopeFilter,
        cwd: Option<String>,
        archived: ArchivedFilter,
        cursor: Option<&str>,
        limit: Option<usize>,
    ) -> Result<ListPage<Session>, ServerError> {
        let limit = resolve_limit(limit)?;
        let loaded_map: BTreeMap<SessionId, Session> = self
            .runtime
            .loaded_handles()
            .await
            .into_iter()
            .map(|h| {
                let s = h.session_snapshot();
                (s.id.clone(), s)
            })
            .collect();

        let canonical_filter_cwd = cwd.as_deref().map(|c| {
            std::fs::canonicalize(c).map_or_else(|_| c.to_owned(), |p| p.display().to_string())
        });
        let matches_filters = |session: &Session| -> bool {
            if let Some(expected_cwd) = &canonical_filter_cwd
                && &session.cwd != expected_cwd
                && cwd.as_deref() != Some(session.cwd.as_str())
                && !std::fs::canonicalize(&session.cwd)
                    .is_ok_and(|p| p.display().to_string() == *expected_cwd)
            {
                return false;
            }
            match archived {
                ArchivedFilter::False => session.archived_at.is_none(),
                ArchivedFilter::True => session.archived_at.is_some(),
                ArchivedFilter::All => true,
            }
        };

        let mut merged: BTreeMap<SessionId, Session> = BTreeMap::new();

        if matches!(
            scope,
            SessionScopeFilter::Persisted | SessionScopeFilter::All
        ) {
            let persisted = self.load_all_persisted_sessions(SessionListFilter {
                cwd: cwd.clone(),
                archived,
            })?;
            for session in persisted {
                merged.insert(session.id.clone(), session);
            }
        }

        match scope {
            SessionScopeFilter::Loaded => {
                for (id, session) in loaded_map {
                    if matches_filters(&session) {
                        merged.insert(id, session);
                    }
                }
            }
            SessionScopeFilter::Persisted => {
                // Keep only persisted sessions, overlaying live snapshots for those currently loaded.
                for (id, session) in loaded_map {
                    if merged.contains_key(&id) && matches_filters(&session) {
                        merged.insert(id, session);
                    }
                }
            }
            SessionScopeFilter::All => {
                for (id, session) in loaded_map {
                    if matches_filters(&session) {
                        merged.insert(id, session);
                    } else {
                        // Live metadata (e.g. archive state) supersedes stale disk view.
                        merged.remove(&id);
                    }
                }
            }
        }

        let mut sessions: Vec<Session> = merged.into_values().collect();
        sessions.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| b.id.cmp(&a.id))
        });

        let start = if let Some(cursor) = cursor {
            let cursor_id: SessionId = cursor.parse().map_err(|_| {
                ServerError::InvalidCursor(format!("invalid session cursor: {cursor}"))
            })?;
            let pos = sessions
                .iter()
                .position(|s| s.id == cursor_id)
                .ok_or_else(|| {
                    ServerError::InvalidCursor(format!("session cursor not found: {cursor}"))
                })?;
            pos + 1
        } else {
            0
        };
        let slice: Vec<Session> = sessions.into_iter().skip(start).take(limit + 1).collect();
        let has_more = slice.len() > limit;
        let data: Vec<Session> = slice.into_iter().take(limit).collect();
        let next_cursor = if has_more {
            data.last().map(|s| s.id.to_string())
        } else {
            None
        };
        Ok(ListPage {
            data,
            has_more,
            next_cursor,
            meta: None,
        })
    }

    fn load_all_persisted_sessions(
        &self,
        filter: SessionListFilter,
    ) -> Result<Vec<Session>, ServerError> {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let page = self.store.list_persisted(
                filter.clone(),
                cursor.as_deref(),
                Some(MAX_PAGE_LIMIT),
            )?;
            all.extend(page.data);
            if !page.has_more {
                break;
            }
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        Ok(all)
    }

    /// Creates and loads a new session (`POST /v1/sessions`).
    ///
    /// # Errors
    /// Validates workspace roots, policy ceiling, model profile, built-in tool names, and options.
    pub async fn create_session(&self, req: CreateSessionRequest) -> Result<Session, ServerError> {
        self.ensure_accepting()?;
        let requested_cwd = req
            .cwd
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_else(|| self.config.default_cwd.clone());
        let cwd = self.config.validate_workspace_cwd(&requested_cwd)?;
        let _ = self
            .config
            .policy_ceiling
            .resolve(req.permissions.as_ref())?;
        let resolved_ws = self.resolve_workspace_for_cwd(&cwd)?;
        let ws_defaults = resolved_ws.as_ref().map(|r| &r.resolved.session_defaults);

        let profile = self.resolve_session_model(req.model_id.as_deref(), ws_defaults)?;

        let builtin_tools = if let Some(names) = req.builtin_tools {
            parse_builtin_tools(&names, Some("builtinTools"))?
        } else if let Some(names) = ws_defaults.and_then(|d| d.builtin_tools.as_deref()) {
            parse_builtin_tools(names, Some("defaults.builtin_tools"))?
        } else {
            self.config.default_builtin_tools.clone()
        };

        let max_steps = req
            .max_steps
            .or_else(|| ws_defaults.and_then(|d| d.max_steps))
            .unwrap_or(self.config.default_max_steps);
        if max_steps == 0 {
            return Err(ServerError::invalid_param(
                Some("maxSteps"),
                "maxSteps must be positive",
            ));
        }

        let approval_timeout = match req.approval_timeout_ms {
            Some(0) => {
                return Err(ServerError::invalid_param(
                    Some("approvalTimeoutMs"),
                    "approvalTimeoutMs must be positive",
                ));
            }
            Some(ms) => Some(Duration::from_millis(ms)),
            None => self.config.default_approval_timeout,
        };

        let context_budget = req
            .context_budget
            .or_else(|| ws_defaults.and_then(|d| d.context_budget))
            .or(self.config.default_context_budget);
        let auto_compact = req
            .auto_compact
            .or_else(|| ws_defaults.and_then(|d| d.auto_compact))
            .unwrap_or(self.config.default_auto_compact);

        let persistence_mode = req.persistence.unwrap_or_default();
        let persistence = match persistence_mode {
            PersistenceMode::Memory => SessionPersistence::Memory,
            PersistenceMode::Jsonl => {
                tokio::fs::create_dir_all(self.store.root())
                    .await
                    .map_err(|err| {
                        ServerError::Internal(format!(
                            "failed to create session directory {}: {err}",
                            self.store.root().display()
                        ))
                    })?;
                let id = fresh_session_id();
                SessionPersistence::Jsonl(self.store.session_path(&id))
            }
        };

        let mut base_request_options = profile.default_options.clone();
        if let Some(effort) = ws_defaults.and_then(|d| d.reasoning) {
            base_request_options.reasoning = Some(reasoning_level_from_effort(effort));
        }
        let request_options = match req.options.as_ref() {
            Some(patch) => apply_model_options_patch(&base_request_options, patch),
            None => base_request_options,
        };

        let workspace = self.build_workspace_options(
            cwd,
            resolved_ws,
            req.permissions.as_ref(),
            max_steps,
            builtin_tools,
            context_budget,
            auto_compact,
        )?;

        let mut options = SessionOptions::new(profile.client.clone(), profile.model.clone());
        options.approval = ApprovalOptions {
            channel: ApprovalChannel::Handle,
            timeout: approval_timeout,
        };
        options.workspace = workspace;
        options.request_options = request_options;
        options.persistence = persistence;
        options.title = req.title;
        options.metadata = req.metadata.unwrap_or_default();

        let handle = self.runtime.create_session(options).await?;
        self.events
            .attach_session(&handle, Arc::clone(&self.approvals));
        Ok(handle.session_snapshot())
    }

    /// Reads a session's authoritative snapshot without loading unloaded sessions (`GET /v1/sessions/{id}`).
    ///
    /// # Errors
    /// Returns [`ServerError::SessionNotFound`] if the session exists neither in memory nor on disk.
    pub async fn get_session(&self, session_id: &SessionId) -> Result<Session, ServerError> {
        if let Ok(handle) = self.loaded_handle(session_id).await {
            return Ok(handle.session_snapshot());
        }
        self.store
            .read_session(session_id)
            .map_err(ServerError::from)
    }

    /// Applies partial metadata, archive, or idle-only model / option updates (`PATCH /v1/sessions/{id}`).
    ///
    /// # Errors
    /// Returns [`ServerError::SessionBusy`] if `options` or `model_id` is patched while busy,
    /// [`ServerError::ModelNotFound`] if `model_id` is unknown, [`ServerError::SessionNotFound`]
    /// if unknown, or [`ServerError::InvalidParameter`] if unloaded.
    pub async fn update_session(
        &self,
        session_id: &SessionId,
        req: UpdateSessionRequest,
    ) -> Result<Session, ServerError> {
        self.ensure_accepting()?;
        if let Ok(handle) = self.loaded_handle(session_id).await {
            let model_switch = if let Some(ref model_id) = req.model_id {
                let profile = self.models.resolve(Some(model_id))?;
                let opts = match req.options.as_ref() {
                    Some(patch) => apply_model_options_patch(&profile.default_options, patch),
                    None => profile.default_options.clone(),
                };
                Some((profile.client.clone(), profile.model.clone(), opts))
            } else {
                None
            };
            self.events.touch_activity(session_id);
            return handle
                .update_session(req, model_switch)
                .await
                .map_err(ServerError::from);
        }

        // Pure metadata updates (`title` / `metadata` / `archived`) work offline on unloaded
        // persisted sessions without loading MCP servers or model clients.
        if req.model_id.is_some() || req.options.is_some() {
            return Err(self.require_loaded_handle(session_id).await.unwrap_err());
        }
        self.store
            .update_persisted_metadata(session_id, req.title, req.metadata, req.archived)
            .map_err(ServerError::from)
    }

    /// Permanently deletes a session (`DELETE /v1/sessions/{sessionId}`).
    ///
    /// If the session is currently loaded in this server, it is first closed (honoring `force`
    /// when a run is active) so its file lock is released before unlinking the JSONL log.
    ///
    /// # Errors
    /// Returns [`ServerError::SessionNotFound`] if the session does not exist,
    /// [`ServerError::SessionBusy`] if loaded with an active run and `force == false`, or
    /// [`ServerError::SessionLocked`] if another process holds the log lock.
    pub async fn delete_session(
        &self,
        session_id: &SessionId,
        force: bool,
    ) -> Result<DeleteSessionResponse, ServerError> {
        self.ensure_accepting()?;
        let was_loaded = self.loaded_handle(session_id).await.is_ok();
        if was_loaded {
            self.close_session_with_reason(session_id, force, SessionCloseReason::ClientClosed)
                .await?;
            match self.store.delete_session(session_id) {
                Ok(()) | Err(rpi_harness::SessionError::NotFound(_)) => {
                    // In-memory sessions have no JSONL file on disk; closing already removed them.
                    return Ok(DeleteSessionResponse {
                        id: session_id.clone(),
                        deleted: true,
                    });
                }
                Err(err) => return Err(ServerError::from(err)),
            }
        }
        self.store
            .delete_session(session_id)
            .map_err(ServerError::from)?;
        Ok(DeleteSessionResponse {
            id: session_id.clone(),
            deleted: true,
        })
    }

    /// Queries the live `/permissions` diagnostic view for a loaded session
    /// (`GET /v1/sessions/{sessionId}/permissions`).
    ///
    /// # Errors
    /// Returns [`ServerError::SessionNotFound`] or [`ServerError::InvalidParameter`] if the
    /// session does not exist or is not currently loaded.
    pub async fn get_session_permissions(
        &self,
        session_id: &SessionId,
    ) -> Result<SessionPermissionsView, ServerError> {
        let handle = self.require_loaded_handle(session_id).await?;
        self.events.touch_activity(session_id);
        handle.permissions_view().await.map_err(ServerError::from)
    }

    /// Updates a loaded session's permission mode or workspace trust while enforcing the server
    /// [`crate::config::PolicyCeiling`] (`PATCH /v1/sessions/{sessionId}/permissions`).
    ///
    /// # Errors
    /// Returns [`ServerError::PolicyCeilingExceeded`] if the requested mode exceeds the server
    /// policy ceiling, or [`ServerError::SessionNotFound`] / [`ServerError::InvalidParameter`]
    /// for unknown or unloaded sessions.
    pub async fn update_session_permissions(
        &self,
        session_id: &SessionId,
        req: UpdateSessionPermissionsRequest,
    ) -> Result<SessionPermissionsView, ServerError> {
        self.ensure_accepting()?;
        let handle = self.require_loaded_handle(session_id).await?;
        if let Some(mode_dto) = req.mode {
            let resolved = self
                .config
                .policy_ceiling
                .resolve(Some(&PermissionsConfigDto {
                    mode: mode_dto,
                    rules: Vec::new(),
                }))?;
            handle
                .set_permission_mode(resolved.mode)
                .await
                .map_err(|err| match err {
                    rpi_harness::SessionError::Invalid(msg)
                        if msg.contains("full_access") || msg.contains("ceiling") =>
                    {
                        ServerError::PolicyCeilingExceeded(msg)
                    }
                    other => ServerError::from(other),
                })?;
        }
        if let Some(action) = req.workspace_trust {
            let cwd = PathBuf::from(handle.snapshot().session.cwd);
            let (trust, policy_snapshot, repo_policy_summary) =
                if let Some(ws_cfg) = &self.config.workspace_config {
                    let trust = ws_cfg
                        .update_trust(&cwd, action)
                        .map_err(|err| ServerError::Internal(err.to_string()))?;
                    let resolved = ws_cfg
                        .resolve(&cwd, trust, &CliPolicyArgs::default())
                        .map_err(|err| {
                            ServerError::invalid_param(
                                Some("workspaceTrust"),
                                format!("invalid workspace configuration: {err}"),
                            )
                        })?;
                    (
                        trust,
                        resolved.snapshot,
                        resolved.repo_summary.map(|s| s.to_dto()),
                    )
                } else {
                    let trust = match action {
                        WorkspaceTrustActionDto::Trust | WorkspaceTrustActionDto::TrustParent => {
                            rpi_policy::WorkspaceTrust::Trusted
                        }
                        WorkspaceTrustActionDto::Untrust
                        | WorkspaceTrustActionDto::SessionUntrusted => {
                            rpi_policy::WorkspaceTrust::Untrusted
                        }
                    };
                    (trust, rpi_policy::PolicySnapshot::empty(cwd, trust), None)
                };
            handle
                .set_workspace_trust(trust, true, policy_snapshot, repo_policy_summary)
                .await
                .map_err(ServerError::from)?;
        }
        self.events.touch_activity(session_id);
        handle.permissions_view().await.map_err(ServerError::from)
    }

    /// Revokes one live session approval grant by ID
    /// (`DELETE /v1/sessions/{sessionId}/permissions/grants/{grantId}`).
    ///
    /// # Errors
    /// Returns [`ServerError::InvalidParameter`] for a blank grant ID or unloaded session, or
    /// [`ServerError::SessionNotFound`] if the session does not exist.
    pub async fn revoke_session_grant(
        &self,
        session_id: &SessionId,
        grant_id: &str,
    ) -> Result<RevokeGrantResponse, ServerError> {
        self.ensure_accepting()?;
        let trimmed = grant_id.trim();
        if trimmed.is_empty() {
            return Err(ServerError::invalid_param(
                Some("grantId"),
                "grantId must not be blank",
            ));
        }
        let handle = self.require_loaded_handle(session_id).await?;
        let removed = handle
            .revoke_grant(trimmed)
            .await
            .map_err(ServerError::from)?;
        self.events.touch_activity(session_id);
        Ok(RevokeGrantResponse {
            session_id: session_id.clone(),
            revoked_count: usize::from(removed),
        })
    }

    /// Clears all live session approval grants for a loaded session
    /// (`DELETE /v1/sessions/{sessionId}/permissions/grants`).
    ///
    /// # Errors
    /// Returns [`ServerError::SessionNotFound`] or [`ServerError::InvalidParameter`] if the
    /// session does not exist or is not currently loaded.
    pub async fn clear_session_grants(
        &self,
        session_id: &SessionId,
    ) -> Result<RevokeGrantResponse, ServerError> {
        self.ensure_accepting()?;
        let handle = self.require_loaded_handle(session_id).await?;
        let revoked_count = handle.clear_grants().await.map_err(ServerError::from)?;
        self.events.touch_activity(session_id);
        Ok(RevokeGrantResponse {
            session_id: session_id.clone(),
            revoked_count,
        })
    }

    /// Loads or recovers a persisted session into memory, idempotently returning an already loaded session.
    ///
    /// # Errors
    /// Returns [`ServerError::SessionNotFound`], [`ServerError::SessionLocked`],
    /// [`ServerError::SessionCorrupt`], [`ServerError::WorkspaceNotAllowed`], or [`ServerError::ModelNotFound`].
    pub async fn open_session(
        &self,
        session_id: &SessionId,
        req: OpenSessionRequest,
    ) -> Result<OpenSessionResponse, ServerError> {
        self.ensure_accepting()?;
        if let Ok(handle) = self.loaded_handle(session_id).await {
            self.events.touch_activity(session_id);
            return Ok(OpenSessionResponse {
                session: handle.session_snapshot(),
                recovered: None,
            });
        }

        let persisted = self.store.read_session(session_id)?;
        let cwd = self
            .config
            .validate_workspace_cwd(&PathBuf::from(&persisted.cwd))?;
        let resolved_ws = self.resolve_workspace_for_cwd(&cwd)?;
        let ws_defaults = resolved_ws.as_ref().map(|r| &r.resolved.session_defaults);

        let profile = if let Some(requested_model) = req.model_id.as_deref() {
            self.models.resolve(Some(requested_model))?
        } else {
            match self.models.resolve(Some(&persisted.model.id)) {
                Ok(profile) => profile,
                Err(_) => self.resolve_session_model(None, ws_defaults)?,
            }
        };

        let builtin_tools =
            if let Some(names) = ws_defaults.and_then(|d| d.builtin_tools.as_deref()) {
                parse_builtin_tools(names, Some("defaults.builtin_tools"))?
            } else {
                self.config.default_builtin_tools.clone()
            };

        let max_steps = req
            .max_steps
            .or_else(|| ws_defaults.and_then(|d| d.max_steps))
            .unwrap_or(self.config.default_max_steps);
        if max_steps == 0 {
            return Err(ServerError::invalid_param(
                Some("maxSteps"),
                "maxSteps must be positive",
            ));
        }

        let approval_timeout = match req.approval_timeout_ms {
            Some(0) => {
                return Err(ServerError::invalid_param(
                    Some("approvalTimeoutMs"),
                    "approvalTimeoutMs must be positive",
                ));
            }
            Some(ms) => Some(Duration::from_millis(ms)),
            None => self.config.default_approval_timeout,
        };

        let context_budget = ws_defaults
            .and_then(|d| d.context_budget)
            .or(self.config.default_context_budget);
        let auto_compact = ws_defaults
            .and_then(|d| d.auto_compact)
            .unwrap_or(self.config.default_auto_compact);

        let mut base_request_options = profile.default_options.clone();
        if let Some(effort) = ws_defaults.and_then(|d| d.reasoning) {
            base_request_options.reasoning = Some(reasoning_level_from_effort(effort));
        }
        let request_options = match req.options.as_ref() {
            Some(patch) => apply_model_options_patch(&base_request_options, patch),
            None => base_request_options,
        };

        let workspace = self.build_workspace_options(
            cwd,
            resolved_ws,
            req.permissions.as_ref(),
            max_steps,
            builtin_tools,
            context_budget,
            auto_compact,
        )?;

        let mut options = SessionOptions::new(profile.client.clone(), profile.model.clone());
        options.approval = ApprovalOptions {
            channel: ApprovalChannel::Handle,
            timeout: approval_timeout,
        };
        options.workspace = workspace;
        options.request_options = request_options;

        let path = self.store.session_path(session_id);
        let handle = self.runtime.open_session(options, path).await?;
        self.events
            .attach_session(&handle, Arc::clone(&self.approvals));
        let view = handle.snapshot();
        Ok(OpenSessionResponse {
            session: view.session,
            recovered: view.recovered,
        })
    }

    /// Closes and unloads a session, releasing its exclusive JSONL write lock (`POST /v1/sessions/{id}/close`).
    ///
    /// # Errors
    /// Returns [`ServerError::SessionBusy`] when `req.force == false` and a run is active, or
    /// [`ServerError::SessionNotFound`] if the session does not exist.
    pub async fn close_session(
        &self,
        session_id: &SessionId,
        req: CloseSessionRequest,
    ) -> Result<CloseSessionResponse, ServerError> {
        if self.loaded_handle(session_id).await.is_err() {
            // Idempotent close for an already-unloaded persisted session; 404 if nonexistent.
            let _ = self.store.read_session(session_id)?;
            return Ok(CloseSessionResponse {
                id: session_id.clone(),
                closed: true,
            });
        }
        self.close_session_with_reason(session_id, req.force, SessionCloseReason::ClientClosed)
            .await?;
        Ok(CloseSessionResponse {
            id: session_id.clone(),
            closed: true,
        })
    }

    pub(crate) async fn close_session_with_reason(
        &self,
        session_id: &SessionId,
        force: bool,
        reason: SessionCloseReason,
    ) -> Result<(), ServerError> {
        self.runtime
            .close_session_with_reason(session_id, force, reason)
            .await?;
        self.approvals.remove_session(session_id);
        self.events.detach_session(session_id);
        Ok(())
    }

    /// Forks a persisted session from an optional item boundary into a new independent child session.
    ///
    /// # Errors
    /// Returns [`ServerError::SessionNotFound`], [`ServerError::ItemNotFound`], or
    /// [`ServerError::InvalidParameter`] if the session is memory-only or the boundary is invalid.
    pub async fn fork_session(
        &self,
        session_id: &SessionId,
        req: ForkSessionRequest,
    ) -> Result<Session, ServerError> {
        self.ensure_accepting()?;
        let path = self.store.session_path(session_id);
        if !path.exists() {
            if self.loaded_handle(session_id).await.is_ok() {
                return Err(ServerError::invalid_param(
                    Some("sessionId"),
                    "cannot fork an in-memory session without JSONL persistence",
                ));
            }
            return Err(ServerError::SessionNotFound(session_id.clone()));
        }
        self.store
            .fork_session(
                session_id,
                req.from_item_id,
                ForkOptions {
                    title: req.title,
                    metadata: req.metadata,
                },
            )
            .map_err(ServerError::from)
    }

    /// Queries workspace instructions, skills, and registered tool declarations.
    ///
    /// # Errors
    /// Returns [`ServerError::SessionNotFound`] if the session does not exist.
    pub async fn session_resources(
        &self,
        session_id: &SessionId,
    ) -> Result<SessionResources, ServerError> {
        if let Ok(handle) = self.loaded_handle(session_id).await {
            return handle.resources().await.map_err(ServerError::from);
        }
        let persisted = self.store.read_session(session_id)?;
        let mut workspace = WorkspaceOptions::new(&persisted.cwd);
        workspace.skill_directories = self.config.skill_directories.clone();
        let catalog = ResourceCatalog::discover(&workspace).await?;
        Ok(SessionResources {
            instructions: Vec::new(),
            skills: catalog
                .skills
                .iter()
                .map(|s| ResourceEntry {
                    name: s.name.clone(),
                    path: s.path.display().to_string(),
                    description: (!s.description.is_empty()).then(|| s.description.clone()),
                })
                .collect(),
            tools: Vec::new(),
        })
    }

    /// Expands a workspace skill by name for a loaded or unloaded session
    /// (`POST /v1/sessions/{id}/skills/{name}/expand`).
    ///
    /// For loaded sessions, expands via the in-memory session catalog. For unloaded sessions,
    /// reads persisted session metadata and discovers skills on disk without opening the session
    /// or taking a write lock.
    ///
    /// # Errors
    /// Returns [`ServerError::SessionNotFound`] if the session does not exist, or
    /// [`ServerError::SkillNotFound`] if the named skill is not available.
    pub async fn expand_skill(
        &self,
        session_id: &SessionId,
        name: &str,
        req: ExpandSkillRequest,
    ) -> Result<ExpandSkillResponse, ServerError> {
        if let Ok(handle) = self.loaded_handle(session_id).await {
            self.events.touch_activity(session_id);
            return handle
                .expand_skill(name, req.arguments.as_deref())
                .await
                .map_err(ServerError::from);
        }
        let persisted = self.store.read_session(session_id)?;
        let mut workspace = WorkspaceOptions::new(&persisted.cwd);
        workspace.skill_directories = self.config.skill_directories.clone();
        let catalog = ResourceCatalog::discover(&workspace).await?;
        let skill = catalog
            .skills
            .iter()
            .find(|s| s.name == name)
            .ok_or_else(|| ServerError::SkillNotFound(name.to_owned()))?;
        let expanded_text = skill.expand(req.arguments.as_deref()).await?;
        Ok(ExpandSkillResponse {
            name: skill.name.clone(),
            path: skill.path.display().to_string(),
            expanded_text,
        })
    }

    // -------------------------------------------------------------------------
    // Items, Compaction & Tree
    // -------------------------------------------------------------------------

    /// Lists paginated active-path items (lock-free read-only for unloaded sessions).
    ///
    /// # Errors
    /// Returns [`ServerError::SessionNotFound`], [`ServerError::InvalidCursor`], or
    /// [`ServerError::InvalidParameter`].
    pub async fn list_items(
        &self,
        session_id: &SessionId,
        query: ItemQuery,
    ) -> Result<ListPage<Item>, ServerError> {
        if let Ok(handle) = self.loaded_handle(session_id).await {
            return handle.items(query).await.map_err(ServerError::from);
        }
        self.store
            .read_items(session_id, query)
            .map_err(ServerError::from)
    }

    /// Compacts active context while idle (`POST /v1/sessions/{id}/compact`).
    ///
    /// # Errors
    /// Returns [`ServerError::SessionBusy`], [`ServerError::InvalidCompactionBoundary`],
    /// [`ServerError::SessionNotFound`], or [`ServerError::InvalidParameter`].
    pub async fn compact_session(
        &self,
        session_id: &SessionId,
        req: CompactSessionRequest,
    ) -> Result<CompactSessionResponse, ServerError> {
        self.ensure_accepting()?;
        let handle = self.require_loaded_handle(session_id).await?;
        self.events.touch_activity(session_id);
        let (compaction_item, record_seq) = handle
            .compact(req.summary, req.retained_from_item_id)
            .await?;
        Ok(CompactSessionResponse {
            compaction_item,
            record_seq,
        })
    }

    /// Reads the immutable conversation tree and active branch head (lock-free for unloaded sessions).
    ///
    /// # Errors
    /// Returns [`ServerError::SessionNotFound`] or [`ServerError::SessionCorrupt`].
    pub async fn session_tree(
        &self,
        session_id: &SessionId,
        include_items: bool,
    ) -> Result<SessionTreeView, ServerError> {
        if let Ok(handle) = self.loaded_handle(session_id).await {
            return handle.tree(include_items).await.map_err(ServerError::from);
        }
        self.store
            .read_tree(session_id, include_items)
            .map_err(ServerError::from)
    }

    /// Moves the active branch pointer in place while idle (`POST /v1/sessions/{id}/checkout`).
    ///
    /// # Errors
    /// Returns [`ServerError::SessionBusy`], [`ServerError::ItemNotFound`], or
    /// [`ServerError::InvalidParameter`].
    pub async fn checkout_session(
        &self,
        session_id: &SessionId,
        req: CheckoutRequest,
    ) -> Result<CheckoutResponse, ServerError> {
        self.ensure_accepting()?;
        let handle = self.require_loaded_handle(session_id).await?;
        self.events.touch_activity(session_id);
        let (head_item_id, record_seq) = handle.checkout(req.item_id).await?;
        Ok(CheckoutResponse {
            head_item_id,
            record_seq,
        })
    }

    // -------------------------------------------------------------------------
    // Runs & Multi-Step Control
    // -------------------------------------------------------------------------

    /// Lists paginated runs for a session (lock-free read-only for unloaded sessions).
    ///
    /// # Errors
    /// Returns [`ServerError::SessionNotFound`], [`ServerError::InvalidCursor`], or
    /// [`ServerError::InvalidParameter`].
    pub async fn list_runs(
        &self,
        session_id: &SessionId,
        query: RunQuery,
    ) -> Result<ListPage<Run>, ServerError> {
        if let Ok(handle) = self.loaded_handle(session_id).await {
            return handle
                .runs(query.order, query.cursor.as_deref(), query.limit)
                .await
                .map_err(ServerError::from);
        }
        self.store
            .read_runs(session_id, query)
            .map_err(ServerError::from)
    }

    /// Starts a new run while the session is idle (`POST /v1/sessions/{id}/runs`).
    ///
    /// Enforces `Idempotency-Key` deduplication and conflict detection (`409 idempotency_conflict`)
    /// as well as strict busy rejection (`409 session_busy` with `activeRunId`).
    ///
    /// # Errors
    /// Returns [`ServerError::SessionBusy`], [`ServerError::IdempotencyConflict`],
    /// [`ServerError::BlankInput`], [`ServerError::InvalidParameter`], or [`ServerError::SessionNotFound`].
    pub async fn start_run(
        &self,
        session_id: &SessionId,
        req: StartRunRequest,
        idempotency_key: Option<&str>,
    ) -> Result<Run, ServerError> {
        self.ensure_accepting()?;
        if let Some(0) = req.max_steps {
            return Err(ServerError::invalid_param(
                Some("maxSteps"),
                "maxSteps must be positive",
            ));
        }

        let reservation = if let Some(key) = idempotency_key {
            let trimmed = key.trim();
            if trimmed.is_empty() {
                return Err(ServerError::invalid_param(
                    Some("Idempotency-Key"),
                    "Idempotency-Key header must not be empty",
                ));
            }
            let fp = IdempotencyStore::fingerprint(&req)?;
            match self.idempotency.begin(session_id, trimmed, fp).await? {
                IdempotencyBegin::Replay(existing_run_id) => {
                    return self.get_run(session_id, &existing_run_id).await;
                }
                IdempotencyBegin::Proceed(res) => Some(res),
            }
        } else {
            None
        };

        let handle = self.require_loaded_handle(session_id).await?;
        self.events.touch_activity(session_id);

        let override_options = if let Some(patch) = req.options.as_ref() {
            let snap = handle.session_snapshot();
            let base = self
                .models
                .resolve(Some(&snap.model.id))
                .map(|p| p.default_options.clone())
                .unwrap_or_default();
            Some(apply_model_options_patch(&base, patch))
        } else {
            None
        };

        let run = handle
            .submit_with_options(req.input, req.max_steps, override_options)
            .await?;
        if let Some(res) = reservation {
            res.commit(run.id.clone());
        }
        Ok(run)
    }

    /// Queries the authoritative snapshot of a single run (`GET /v1/sessions/{id}/runs/{runId}`).
    ///
    /// # Errors
    /// Returns [`ServerError::SessionNotFound`] or [`ServerError::RunNotFound`].
    pub async fn get_run(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
    ) -> Result<Run, ServerError> {
        if let Ok(handle) = self.loaded_handle(session_id).await {
            return handle.run(run_id).await.map_err(ServerError::from);
        }
        let mut cursor: Option<String> = None;
        loop {
            let page = self.store.read_runs(
                session_id,
                RunQuery {
                    order: SortOrder::Desc,
                    cursor,
                    limit: Some(MAX_PAGE_LIMIT),
                },
            )?;
            if let Some(found) = page.data.into_iter().find(|r| &r.id == run_id) {
                return Ok(found);
            }
            if !page.has_more {
                return Err(ServerError::RunNotFound(run_id.clone()));
            }
            cursor = page.next_cursor;
            if cursor.is_none() {
                return Err(ServerError::RunNotFound(run_id.clone()));
            }
        }
    }

    /// Waits for `run_id` to reach a terminal state up to `timeout_ms` (`GET /runs/{runId}/wait`).
    ///
    /// Timing out returns [`ServerError::WaitTimeout`] (`408`) without cancelling the run.
    ///
    /// # Errors
    /// Returns [`ServerError::WaitTimeout`], [`ServerError::RunNotFound`],
    /// [`ServerError::SessionNotFound`], or [`ServerError::InvalidParameter`].
    pub async fn wait_run(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        timeout_ms: u64,
    ) -> Result<Run, ServerError> {
        if timeout_ms == 0 {
            return Err(ServerError::invalid_param(
                Some("timeoutMs"),
                "timeoutMs must be positive",
            ));
        }
        if let Ok(handle) = self.loaded_handle(session_id).await {
            self.events.touch_activity(session_id);
            match tokio::time::timeout(Duration::from_millis(timeout_ms), handle.wait(run_id)).await
            {
                Ok(result) => return result.map_err(ServerError::from),
                Err(_) => return Err(ServerError::WaitTimeout { timeout_ms }),
            }
        }
        let run = self.get_run(session_id, run_id).await?;
        if run.status.is_terminal() {
            Ok(run)
        } else {
            Err(ServerError::WaitTimeout { timeout_ms })
        }
    }

    /// Lists paginated [`StepSummary`] entries for a run (`GET /runs/{runId}/steps`).
    ///
    /// # Errors
    /// Returns [`ServerError::SessionNotFound`], [`ServerError::RunNotFound`],
    /// [`ServerError::InvalidCursor`], or [`ServerError::InvalidParameter`].
    pub async fn list_steps(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        cursor: Option<&str>,
        limit: Option<usize>,
    ) -> Result<ListPage<StepSummary>, ServerError> {
        if let Ok(handle) = self.loaded_handle(session_id).await {
            return handle
                .steps(run_id, cursor, limit)
                .await
                .map_err(ServerError::from);
        }
        self.store
            .read_steps(session_id, run_id, cursor, limit)
            .map_err(ServerError::from)
    }

    /// Enqueues steering or follow-up input for an active run (`POST /runs/{runId}/inputs`).
    ///
    /// # Errors
    /// Returns [`ServerError::StaleRun`], [`ServerError::BlankInput`],
    /// [`ServerError::InvalidParameter`], or [`ServerError::SessionNotFound`].
    pub async fn enqueue_input(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        req: EnqueueInputRequest,
    ) -> Result<EnqueueInputResponse, ServerError> {
        self.ensure_accepting()?;
        let handle = match self.loaded_handle(session_id).await {
            Ok(handle) => handle,
            Err(_) => {
                // Verify whether session/run exists on disk so we return 409 stale_run or 404 accurately.
                let _ = self.get_run(session_id, run_id).await?;
                return Err(ServerError::StaleRun {
                    expected: None,
                    actual: run_id.clone(),
                });
            }
        };
        self.events.touch_activity(session_id);
        let record_seq = match req.delivery {
            InputDelivery::Steer => handle.steer(run_id, req.input).await?,
            InputDelivery::FollowUp => handle.follow_up(run_id, req.input).await?,
            InputDelivery::Prompt => {
                return Err(ServerError::invalid_param(
                    Some("delivery"),
                    "delivery must be `steer` or `follow_up`",
                ));
            }
        };
        Ok(EnqueueInputResponse {
            accepted: true,
            record_seq,
        })
    }

    /// Clears unconsumed queued inputs for an active run (`DELETE /runs/{runId}/inputs`).
    ///
    /// # Errors
    /// Returns [`ServerError::StaleRun`], [`ServerError::RunNotFound`], or [`ServerError::SessionNotFound`].
    pub async fn clear_inputs(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
    ) -> Result<ClearInputsResponse, ServerError> {
        let handle = match self.loaded_handle(session_id).await {
            Ok(handle) => handle,
            Err(_) => {
                let _ = self.get_run(session_id, run_id).await?;
                return Err(ServerError::StaleRun {
                    expected: None,
                    actual: run_id.clone(),
                });
            }
        };
        self.events.touch_activity(session_id);
        handle.clear_inputs(run_id).await?;
        Ok(ClearInputsResponse { cleared: true })
    }

    /// Requests cooperative cancellation of an active run (`POST /runs/{runId}/cancel`).
    ///
    /// # Errors
    /// Returns [`ServerError::StaleRun`], [`ServerError::RunNotFound`], or [`ServerError::SessionNotFound`].
    pub async fn cancel_run(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
    ) -> Result<Run, ServerError> {
        let handle = match self.loaded_handle(session_id).await {
            Ok(handle) => handle,
            Err(_) => {
                let _ = self.get_run(session_id, run_id).await?;
                return Err(ServerError::StaleRun {
                    expected: None,
                    actual: run_id.clone(),
                });
            }
        };
        self.events.touch_activity(session_id);
        handle.cancel(run_id).await.map_err(ServerError::from)
    }

    // -------------------------------------------------------------------------
    // Approvals (Flat Routes)
    // -------------------------------------------------------------------------

    /// Lists pending or all approval requests across loaded sessions (`GET /v1/approvals`).
    ///
    /// # Errors
    /// Returns [`ServerError::SessionNotFound`], [`ServerError::InvalidCursor`], or
    /// [`ServerError::InvalidParameter`].
    pub async fn list_approvals(
        &self,
        session_id: Option<&SessionId>,
        status: ApprovalStatusFilter,
        cursor: Option<&str>,
        limit: Option<usize>,
    ) -> Result<ListPage<ApprovalRequest>, ServerError> {
        let limit = resolve_limit(limit)?;
        let mut approvals = Vec::new();
        if let Some(sid) = session_id {
            if let Ok(handle) = self.loaded_handle(sid).await {
                approvals = handle.approvals(status).await?;
            } else {
                // Ensure session exists on disk; unloaded sessions have no live pending approvals.
                let _ = self.store.read_session(sid)?;
            }
        } else {
            for handle in self.runtime.loaded_handles().await {
                if let Ok(list) = handle.approvals(status).await {
                    for item in list {
                        self.approvals
                            .insert(item.id.clone(), item.session_id.clone());
                        approvals.push(item);
                    }
                }
            }
        }

        approvals.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });

        let start = if let Some(cursor) = cursor {
            let cursor_id: ApprovalId = cursor.parse().map_err(|_| {
                ServerError::InvalidCursor(format!("invalid approval cursor: {cursor}"))
            })?;
            let pos = approvals
                .iter()
                .position(|a| a.id == cursor_id)
                .ok_or_else(|| {
                    ServerError::InvalidCursor(format!("approval cursor not found: {cursor}"))
                })?;
            pos + 1
        } else {
            0
        };

        let slice: Vec<ApprovalRequest> =
            approvals.into_iter().skip(start).take(limit + 1).collect();
        let has_more = slice.len() > limit;
        let data: Vec<ApprovalRequest> = slice.into_iter().take(limit).collect();
        let next_cursor = if has_more {
            data.last().map(|a| a.id.to_string())
        } else {
            None
        };
        Ok(ListPage {
            data,
            has_more,
            next_cursor,
            meta: None,
        })
    }

    /// Queries a single approval request by ID (`GET /v1/approvals/{approvalId}`).
    ///
    /// # Errors
    /// Returns [`ServerError::ApprovalNotFound`] if the approval does not exist in any loaded session.
    pub async fn get_approval(
        &self,
        approval_id: &ApprovalId,
    ) -> Result<ApprovalRequest, ServerError> {
        let handle = self.resolve_approval_handle(approval_id).await?;
        handle
            .approval(approval_id)
            .await
            .map_err(ServerError::from)
    }

    /// Submits a client decision for an approval request (`POST /v1/approvals/{approvalId}/reply`).
    ///
    /// Identical repeated decisions succeed idempotently (`200`); conflicting decisions return
    /// [`ServerError::ApprovalConflict`] (`409`); disallowed decisions return
    /// [`ServerError::InvalidApprovalDecision`] (`422`).
    ///
    /// # Errors
    /// Returns [`ServerError::ApprovalNotFound`], [`ServerError::ApprovalConflict`], or
    /// [`ServerError::InvalidApprovalDecision`].
    pub async fn reply_approval(
        &self,
        approval_id: &ApprovalId,
        reply: ApprovalReply,
    ) -> Result<ApprovalRequest, ServerError> {
        let handle = self.resolve_approval_handle(approval_id).await?;
        self.events.touch_activity(handle.session_id());
        handle
            .respond_approval(approval_id, reply)
            .await
            .map_err(ServerError::from)
    }

    async fn resolve_approval_handle(
        &self,
        approval_id: &ApprovalId,
    ) -> Result<SessionHandle, ServerError> {
        if let Some(sid) = self.approvals.get(approval_id)
            && let Ok(handle) = self.loaded_handle(&sid).await
        {
            return Ok(handle);
        }
        // Fallback scan eliminates any race between owner emitting approval.requested
        // and the EventHub bridge task updating ApprovalIndex.
        for handle in self.runtime.loaded_handles().await {
            if handle.approval(approval_id).await.is_ok() {
                self.approvals
                    .insert(approval_id.clone(), handle.session_id().clone());
                return Ok(handle);
            }
        }
        Err(ServerError::ApprovalNotFound(approval_id.clone()))
    }

    // -------------------------------------------------------------------------
    // Real-time Event Subscriptions
    // -------------------------------------------------------------------------

    /// Subscribes to real-time [`rpi_protocol::ServerEvent`] frames for one loaded session.
    ///
    /// # Errors
    /// Returns [`ServerError::SessionNotFound`] if the session does not exist, or
    /// [`ServerError::InvalidParameter`] if the session is persisted on disk but not loaded.
    pub async fn subscribe_session(
        &self,
        session_id: &SessionId,
        last_event_id: Option<&str>,
    ) -> Result<EventStream, ServerError> {
        let handle = self.require_loaded_handle(session_id).await?;
        Ok(self.events.subscribe_session(&handle, last_event_id))
    }

    /// Subscribes to real-time [`rpi_protocol::ServerEvent`] frames across all (or filtered) sessions.
    ///
    /// # Errors
    /// Returns [`ServerError::ServerShuttingDown`] if the server is shutting down.
    pub async fn subscribe_global(
        &self,
        session_ids: &[SessionId],
        last_event_id: Option<&str>,
    ) -> Result<EventStream, ServerError> {
        self.ensure_accepting()?;
        let filter: BTreeSet<SessionId> = session_ids.iter().cloned().collect();
        let handles = self.runtime.loaded_handles().await;
        Ok(self.events.subscribe_global(handles, filter, last_event_id))
    }

    // -------------------------------------------------------------------------
    // Internal Helpers
    // -------------------------------------------------------------------------

    async fn loaded_handle(&self, session_id: &SessionId) -> Result<SessionHandle, ServerError> {
        let handle = self.runtime.session(session_id).await?;
        if handle.snapshot().session.status == SessionStatus::Closed {
            return Err(ServerError::SessionNotFound(session_id.clone()));
        }
        Ok(handle)
    }

    async fn require_loaded_handle(
        &self,
        session_id: &SessionId,
    ) -> Result<SessionHandle, ServerError> {
        if let Ok(handle) = self.loaded_handle(session_id).await {
            return Ok(handle);
        }
        // Distinguish nonexistent session (404) from unloaded persisted session (400).
        let _ = self.store.read_session(session_id)?;
        Err(ServerError::invalid_param(
            Some("sessionId"),
            format!(
                "session `{session_id}` is not loaded; open it via POST /v1/sessions/{session_id}/open first"
            ),
        ))
    }
    fn resolve_workspace_for_cwd(
        &self,
        cwd: &Path,
    ) -> Result<Option<ResolvedWorkspaceState>, ServerError> {
        let Some(ws_cfg) = &self.config.workspace_config else {
            return Ok(None);
        };
        let (trust, known) = ws_cfg.resolve_trust(cwd);
        let resolved = ws_cfg
            .resolve(cwd, trust, &CliPolicyArgs::default())
            .map_err(|err| {
                ServerError::invalid_param(
                    Some("cwd"),
                    format!("invalid workspace configuration: {err}"),
                )
            })?;
        Ok(Some(ResolvedWorkspaceState {
            trust,
            trust_known: known,
            resolved,
        }))
    }

    fn resolve_session_model(
        &self,
        requested_model: Option<&str>,
        ws_defaults: Option<&ResolvedSessionDefaults>,
    ) -> Result<&crate::core::models::ModelProfile, ServerError> {
        if let Some(model_id) = requested_model {
            return self.models.resolve(Some(model_id));
        }
        if let Some(ws_model) = ws_defaults.and_then(|d| d.model.as_deref()) {
            match self.models.resolve(Some(ws_model)) {
                Ok(profile) => return Ok(profile),
                Err(_)
                    if ws_defaults.and_then(|d| d.model_source)
                        == Some(ConfigValueSource::ProjectShared) =>
                {
                    // Repository-shared `.rpi/config.toml` may name a model from a provider the
                    // current developer has not configured; fall back safely to the host default.
                }
                Err(err) => return Err(err),
            }
        }
        self.models.resolve(None)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_workspace_options(
        &self,
        cwd: PathBuf,
        resolved_ws: Option<ResolvedWorkspaceState>,
        requested_permissions: Option<&PermissionsConfigDto>,
        max_steps: usize,
        builtin_tools: Vec<BuiltinTool>,
        context_budget: Option<usize>,
        auto_compact: bool,
    ) -> Result<WorkspaceOptions, ServerError> {
        let (
            workspace_trust,
            workspace_trust_known,
            policy_snapshot,
            repo_policy_summary,
            rule_persister,
            home_dir,
            model_retries,
            bash_timeout,
            skill_directories,
        ) = if let (Some(ws_cfg), Some(state)) = (&self.config.workspace_config, resolved_ws) {
            let persister: Arc<dyn rpi_harness::RulePersister> =
                Arc::new(WorkspaceRulePersister(ws_cfg.clone()));
            let home = ws_cfg
                .home_dir()
                .map(Path::to_path_buf)
                .or_else(|| self.config.home_dir.clone());
            let ws_defaults = state.resolved.session_defaults;
            let bash_timeout = match ws_defaults.bash_timeout_seconds {
                Some(0) => {
                    return Err(ServerError::invalid_param(
                        Some("defaults.bash_timeout_seconds"),
                        "defaults.bash_timeout_seconds must be positive",
                    ));
                }
                Some(secs) => Duration::from_secs(secs),
                None => self.config.default_bash_timeout,
            };
            let model_retries = ws_defaults
                .model_retries
                .unwrap_or(self.config.default_model_retries);
            let mut skill_dirs = ws_defaults.skill_directories;
            for dir in &self.config.skill_directories {
                if !skill_dirs.contains(dir) {
                    skill_dirs.push(dir.clone());
                }
            }
            (
                state.trust,
                state.trust_known,
                state.resolved.snapshot,
                state.resolved.repo_summary.map(|s| s.to_dto()),
                Some(persister),
                home,
                model_retries,
                bash_timeout,
                skill_dirs,
            )
        } else {
            let trust = rpi_policy::WorkspaceTrust::Untrusted;
            (
                trust,
                false,
                rpi_policy::PolicySnapshot::empty(cwd.clone(), trust),
                None,
                None,
                self.config.home_dir.clone(),
                self.config.default_model_retries,
                self.config.default_bash_timeout,
                self.config.skill_directories.clone(),
            )
        };

        let host_rules_in_snapshot = self.config.workspace_config.is_some();
        let permissions = self.resolve_session_permissions(
            requested_permissions,
            &policy_snapshot,
            host_rules_in_snapshot,
        )?;

        let mut workspace = WorkspaceOptions::new(cwd);
        workspace.permissions = permissions;
        workspace.policy_snapshot = Some(policy_snapshot);
        workspace.repo_policy_summary = repo_policy_summary;
        workspace.rule_persister = rule_persister;
        workspace.home_dir = home_dir;
        workspace.workspace_trust = workspace_trust;
        workspace.workspace_trust_known = workspace_trust_known;
        workspace.allow_full_access = self.config.policy_ceiling.allow_full_access;
        workspace.max_steps = max_steps;
        workspace.model_retries = model_retries;
        workspace.bash_timeout = bash_timeout;
        workspace.builtin_tools = builtin_tools;
        workspace.context_budget = context_budget;
        workspace.auto_compact = auto_compact;
        workspace.global_instruction_files = self.config.global_instruction_files.clone();
        workspace.global_skill_directories = self.config.global_skill_directories.clone();
        workspace.skill_directories = skill_directories;
        workspace.extensions = self.config.extensions.clone();
        Ok(workspace)
    }

    fn resolve_session_permissions(
        &self,
        requested: Option<&PermissionsConfigDto>,
        policy_snapshot: &rpi_policy::PolicySnapshot,
        host_rules_in_snapshot: bool,
    ) -> Result<rpi_harness::PermissionOptions, ServerError> {
        let mut permissions = if host_rules_in_snapshot {
            self.config
                .policy_ceiling
                .resolve_client_overlay(requested)?
        } else {
            self.config.policy_ceiling.resolve(requested)?
        };
        if requested.is_none() {
            let configured =
                rpi_harness::ApprovalMode::from_policy_mode(policy_snapshot.default_mode);
            let within_ceiling =
                !configured.is_full_access() || self.config.policy_ceiling.allow_full_access;
            if within_ceiling
                && (configured.strictness_rank() >= permissions.mode.strictness_rank()
                    || self.config.policy_ceiling.permissions.mode
                        != rpi_harness::ApprovalMode::ReadOnly)
            {
                permissions.mode = configured;
            }
        }
        Ok(permissions)
    }
}

struct ResolvedWorkspaceState {
    trust: rpi_policy::WorkspaceTrust,
    trust_known: bool,
    resolved: ResolvedWorkspaceConfig,
}

fn parse_builtin_tools(
    names: &[String],
    param: Option<&str>,
) -> Result<Vec<BuiltinTool>, ServerError> {
    let mut parsed = Vec::with_capacity(names.len());
    for name in names {
        let tool = BuiltinTool::from_name(name).ok_or_else(|| {
            ServerError::invalid_param(param, format!("unknown builtin tool `{name}`"))
        })?;
        if parsed.contains(&tool) {
            return Err(ServerError::invalid_param(
                param,
                format!("duplicate builtin tool `{name}`"),
            ));
        }
        parsed.push(tool);
    }
    Ok(parsed)
}

struct WorkspaceRulePersister(rpi_config::WorkspaceConfig);

impl rpi_harness::RulePersister for WorkspaceRulePersister {
    fn persist_rule(
        &self,
        cwd: &Path,
        scope: rpi_policy::PersistScope,
        draft: &rpi_policy::RuleDraft,
    ) -> Result<PathBuf, String> {
        self.0
            .persist_rule(cwd, scope, draft)
            .map_err(|err| err.to_string())
    }
}

fn resolve_limit(limit: Option<usize>) -> Result<usize, ServerError> {
    match limit {
        Some(0) => Err(ServerError::invalid_param(
            Some("limit"),
            "limit must be positive",
        )),
        Some(n) => Ok(n.min(MAX_PAGE_LIMIT)),
        None => Ok(DEFAULT_PAGE_LIMIT),
    }
}
