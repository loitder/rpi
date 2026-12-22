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
use rpi_config::{
    ConfigValueSource, ResolvedContextConfig, ResolvedSessionDefaults, ResolvedWorkspaceConfig,
};
use rpi_harness::{
    ApprovalChannel, ApprovalOptions, ArtifactBlob, ContextOptions, ItemQuery,
    OpenSessionOverrides, ResourceCatalog, RunQuery, Runtime, SessionHandle, SessionOptions,
    SessionPersistence, StepQuery, WorkspaceOptions, apply_model_options_patch,
    reasoning_level_from_effort, tools::BuiltinTool,
};
use rpi_policy::CliPolicyArgs;
use rpi_protocol::{
    ApprovalId, ApprovalReply, ApprovalRequest, ApprovalStatusFilter, ArchivedFilter, ArtifactId,
    ArtifactLinesPage, CheckoutRequest, CheckoutResponse, ClearInputsResponse, CloseSessionRequest,
    CloseSessionResponse, CompactSessionRequest, CompactSessionResponse, CreateSessionRequest,
    DeleteSessionResponse, EffectiveRule, EnqueueInputRequest, EnqueueInputResponse,
    ExpandSkillRequest, ExpandSkillResponse, ExportFormat, ExportedSession, ForkSessionRequest,
    GcOptions, GcReport, HealthResponse, InputDelivery, Item, ItemId, ListPage, ModelInfo,
    OpenSessionRequest, OpenSessionResponse, PermissionEffect, PermissionsConfig, PolicyTier,
    PruneSessionRequest, PruneSessionResponse, PublicConfig, ReadyResponse, RepairReport,
    RepairTarget, ResolveSessionPrefixResponse, RevokeGrantResponse, Run, RunId, SandboxMode,
    ServerInfo, Session, SessionCloseReason, SessionContextView, SessionId, SessionKind,
    SessionPermissionsView, SessionResources, SessionScopeFilter, SessionStatus, SessionStorage,
    SessionTreeView, SkillRef, SortOrder, StartRunRequest, StepSummary,
    UpdateSessionPermissionsRequest, UpdateSessionRequest, WorkspaceTrust, WorkspaceTrustAction,
    node::HistoryNode,
};
use rpi_session::{
    ForkOptions, FrozenEnvironment, OfflineMetadataPatch, SessionListQuery, SessionStore,
    StoreError, detect_workspace_identity, fresh_session_id,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{sync::Notify, task::JoinHandle};

const DEFAULT_PAGE_LIMIT: usize = 50;
const MAX_PAGE_LIMIT: usize = 200;

/// Multi-dimensional filter and pagination criteria for [`ServerCore::list_sessions`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListSessionsFilter {
    /// Load/persistence scope (`all`, `loaded`, or `persisted`).
    pub scope: SessionScopeFilter,
    /// Optional explicit project fingerprint (`git:<12>` or `dir:<12>`).
    pub project_id: Option<String>,
    /// Optional directory path whose project identity is resolved server-side for project-root aggregation.
    pub project_cwd: Option<String>,
    /// Optional exact working directory filter.
    pub cwd: Option<String>,
    /// Optional session kind filter (`primary` by default unless `parent_session_id` is set).
    pub kind: Option<SessionKind>,
    /// Optional parent session filter (matches forks or subagents of that parent).
    pub parent_session_id: Option<SessionId>,
    /// Optional case-insensitive substring query matching ID, title, preview, cwd, or branch.
    pub q: Option<String>,
    /// Archive status filter (`false`, `true`, or `all`).
    pub archived: ArchivedFilter,
    /// Whether to include empty/unmaterialized sessions (`run_count == 0 && item_count == 0`).
    pub include_empty: bool,
    /// Opaque pagination cursor (`ses_*`).
    pub cursor: Option<String>,
    /// Maximum number of sessions per page (`1..=200`).
    pub limit: Option<usize>,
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

    /// Triggers one immediate idle/draft-unload sweep (useful for deterministic testing).
    pub async fn sweep_idle_now(&self) {
        lifecycle::sweep_sessions(
            self,
            self.config.idle_unload.idle_timeout,
            self.config.sessions.draft_ttl,
        )
        .await;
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

    fn overlay_live_session(&self, mut session: Session) -> Session {
        session.active_subscribers = self.events.active_subscribers(&session.id);
        session
    }

    /// Lists loaded and/or persisted sessions without acquiring write locks on unloaded sessions.
    ///
    /// # Errors
    /// Returns [`ServerError::InvalidParameter`] or [`ServerError::InvalidCursor`] on bad query
    /// parameters, or [`ServerError::SessionCorrupt`] if a persisted log fails validation.
    pub async fn list_sessions(
        &self,
        filter: ListSessionsFilter,
    ) -> Result<ListPage<Session>, ServerError> {
        let limit = resolve_limit(filter.limit)?;
        let loaded_map: BTreeMap<SessionId, Session> = self
            .runtime
            .loaded_handles()
            .await
            .into_iter()
            .map(|h| {
                let s = self.overlay_live_session(h.session_snapshot());
                (s.id.clone(), s)
            })
            .collect();

        // Derive project_id server-side when `project_cwd` is provided and `project_id` is absent.
        let mut effective_project_id = filter.project_id.clone();
        let mut fallback_exact_cwd = filter.cwd.clone();
        if effective_project_id.is_none()
            && let Some(ref project_cwd) = filter.project_cwd
        {
            let path = PathBuf::from(project_cwd);
            if path.exists() {
                if let Ok(ws) = detect_workspace_identity(&path) {
                    effective_project_id = Some(ws.project_id);
                }
            } else if fallback_exact_cwd.is_none() {
                fallback_exact_cwd = Some(project_cwd.clone());
            }
        }

        let effective_kind = match (filter.kind, filter.parent_session_id.as_ref()) {
            (Some(k), _) => Some(k),
            (None, Some(_)) => None,
            (None, None) => Some(SessionKind::Primary),
        };
        let include_empty = filter.include_empty || filter.scope == SessionScopeFilter::Loaded;

        let canonical_filter_cwd = fallback_exact_cwd.as_deref().map(|c| {
            std::fs::canonicalize(c).map_or_else(|_| c.to_owned(), |p| p.display().to_string())
        });
        let needle = filter
            .q
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);

        let matches_filters = |session: &Session| -> bool {
            if !include_empty
                && (session.storage == SessionStorage::Draft
                    || (session.run_count == 0 && session.item_count == 0))
            {
                return false;
            }
            if let Some(expected_pid) = &effective_project_id
                && &session.workspace.project_id != expected_pid
            {
                return false;
            }
            if let Some(expected_cwd) = &canonical_filter_cwd
                && &session.cwd != expected_cwd
                && fallback_exact_cwd.as_deref() != Some(session.cwd.as_str())
                && !std::fs::canonicalize(&session.cwd)
                    .is_ok_and(|p| p.display().to_string() == *expected_cwd)
            {
                return false;
            }
            if let Some(expected_kind) = effective_kind
                && session.origin.kind() != expected_kind
            {
                return false;
            }
            if let Some(expected_parent) = &filter.parent_session_id
                && session.origin.parent_session_id() != Some(expected_parent)
            {
                return false;
            }
            match filter.archived {
                ArchivedFilter::False if session.archived_at.is_some() => return false,
                ArchivedFilter::True if session.archived_at.is_none() => return false,
                _ => {}
            }
            if let Some(ref q) = needle {
                let hay_match = session.id.as_str().to_lowercase().contains(q)
                    || session
                        .title
                        .as_deref()
                        .is_some_and(|t| t.to_lowercase().contains(q))
                    || session
                        .last_message_preview
                        .as_deref()
                        .is_some_and(|p| p.to_lowercase().contains(q))
                    || session.cwd.to_lowercase().contains(q)
                    || session
                        .workspace
                        .git_branch
                        .as_deref()
                        .is_some_and(|b| b.to_lowercase().contains(q));
                if !hay_match {
                    return false;
                }
            }
            true
        };

        let mut merged: BTreeMap<SessionId, Session> = BTreeMap::new();

        if matches!(
            filter.scope,
            SessionScopeFilter::Persisted | SessionScopeFilter::All
        ) {
            let persisted = self.load_all_persisted_sessions(SessionListQuery {
                project_id: effective_project_id.clone(),
                cwd: fallback_exact_cwd.clone(),
                kind: effective_kind,
                parent_session_id: filter.parent_session_id.clone(),
                q: filter.q.clone(),
                archived: filter.archived,
                include_empty,
                cursor: None,
                limit: Some(MAX_PAGE_LIMIT),
            })?;
            for session in persisted {
                merged.insert(session.id.clone(), session);
            }
        }

        match filter.scope {
            SessionScopeFilter::Loaded => {
                for (id, session) in loaded_map {
                    if matches_filters(&session) {
                        merged.insert(id, session);
                    }
                }
            }
            SessionScopeFilter::Persisted => {
                for (id, session) in loaded_map {
                    if let std::collections::btree_map::Entry::Occupied(mut entry) =
                        merged.entry(id)
                    {
                        if matches_filters(&session) {
                            entry.insert(session);
                        } else {
                            entry.remove();
                        }
                    }
                }
            }
            SessionScopeFilter::All => {
                for (id, session) in loaded_map {
                    if matches_filters(&session) {
                        merged.insert(id, session);
                    } else {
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

        let start = if let Some(cursor) = filter.cursor.as_deref() {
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
        mut query: SessionListQuery,
    ) -> Result<Vec<Session>, ServerError> {
        let mut all = Vec::new();
        loop {
            let page = self.store.list(query.clone())?;
            all.extend(page.data);
            if !page.has_more {
                break;
            }
            query.cursor = page.next_cursor;
            if query.cursor.is_none() {
                break;
            }
        }
        Ok(all)
    }

    /// Resolves a short session ID prefix across both live loaded (including `Draft` / `Memory`)
    /// and persisted on-disk sessions (`GET /v1/sessions/resolve?prefix=...`).
    ///
    /// # Errors
    /// Returns [`ServerError::InvalidParameter`] if `prefix` is blank, [`ServerError::SessionNotFound`]
    /// if no session matches, or [`ServerError::AmbiguousPrefix`] (`409`) if multiple match.
    pub async fn resolve_session_prefix(
        &self,
        prefix: &str,
    ) -> Result<ResolveSessionPrefixResponse, ServerError> {
        let trimmed = prefix.trim();
        if trimmed.is_empty() {
            return Err(ServerError::invalid_param(
                Some("prefix"),
                "prefix must not be blank",
            ));
        }
        let mut matches: BTreeSet<SessionId> = BTreeSet::new();
        for handle in self.runtime.loaded_handles().await {
            let id = handle.session_id();
            if id.as_str().starts_with(trimmed)
                || (!trimmed.starts_with(SessionId::PREFIX) && id.suffix().starts_with(trimmed))
            {
                matches.insert(id.clone());
            }
        }
        for id in self.store.find_by_prefix(trimmed)? {
            matches.insert(id);
        }
        match matches.len() {
            0 => {
                let fallback_id = trimmed.parse::<SessionId>().unwrap_or_else(|_| {
                    let sanitized: String = trimmed
                        .chars()
                        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                        .collect();
                    let suffix = if sanitized.is_empty() {
                        "unknown"
                    } else {
                        sanitized.as_str()
                    };
                    SessionId::from_suffix(suffix).expect("sanitized suffix is valid")
                });
                Err(ServerError::SessionNotFound(fallback_id))
            }
            1 => Ok(ResolveSessionPrefixResponse {
                session_id: matches.into_iter().next().expect("single match"),
            }),
            _ => Err(ServerError::AmbiguousPrefix {
                prefix: trimmed.to_owned(),
                candidates: matches.into_iter().collect(),
            }),
        }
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

        let default_storage = if self.config.sessions.lazy_materialize {
            SessionStorage::Draft
        } else {
            SessionStorage::Persisted
        };
        let target_storage = req.persistence.unwrap_or(default_storage);
        let persistence = match target_storage {
            SessionStorage::Memory => SessionPersistence::Memory,
            SessionStorage::Draft => SessionPersistence::Draft {
                store_root: self.store.root().to_path_buf(),
            },
            SessionStorage::Persisted => SessionPersistence::Persisted {
                store_root: self.store.root().to_path_buf(),
            },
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
        )?;

        lifecycle::evict_lru_if_needed(self).await;

        let mut options = SessionOptions::new(profile.client.clone(), profile.model.clone());
        options.session_id = Some(fresh_session_id());
        options.origin = req.origin.unwrap_or_default();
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
        Ok(self.overlay_live_session(handle.session_snapshot()))
    }

    /// Reads a session's authoritative snapshot without loading unloaded sessions (`GET /v1/sessions/{id}`).
    ///
    /// # Errors
    /// Returns [`ServerError::SessionNotFound`] if the session exists neither in memory nor on disk.
    pub async fn get_session(&self, session_id: &SessionId) -> Result<Session, ServerError> {
        if let Ok(handle) = self.loaded_handle(session_id).await {
            return Ok(self.overlay_live_session(handle.session_snapshot()));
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
            let updated = handle
                .update_session(req, model_switch)
                .await
                .map_err(ServerError::from)?;
            return Ok(self.overlay_live_session(updated));
        }

        // Pure metadata updates (`title` / `metadata` / `archived`) work offline on unloaded
        // persisted sessions without loading MCP servers or model clients.
        if req.model_id.is_some() || req.options.is_some() {
            return Err(self.require_loaded_handle(session_id).await.unwrap_err());
        }
        self.store
            .update_metadata(
                session_id,
                OfflineMetadataPatch {
                    title: req.title,
                    metadata: req.metadata,
                    archived: req.archived,
                },
            )
            .map_err(ServerError::from)
    }

    /// Permanently deletes a session (`DELETE /v1/sessions/{sessionId}`).
    ///
    /// If the session is currently loaded in this server, it is first closed (honoring `force`
    /// when a run is active) so its file lock is released before removing the session directory.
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
            match self.store.delete(session_id) {
                Ok(()) | Err(StoreError::NotFound(_)) => {
                    // In-memory or unmaterialized Draft sessions have no directory on disk.
                    return Ok(DeleteSessionResponse {
                        id: session_id.clone(),
                        deleted: true,
                    });
                }
                Err(err) => return Err(ServerError::from(err)),
            }
        }
        self.store.delete(session_id).map_err(ServerError::from)?;
        Ok(DeleteSessionResponse {
            id: session_id.clone(),
            deleted: true,
        })
    }

    /// Queries the live `/permissions` diagnostic view for a loaded session
    /// (`GET /v1/sessions/{sessionId}/permissions`).
    ///
    /// Returns effective permissions, OS sandbox diagnostics, rules, and live grants for a session
    /// (`GET /v1/sessions/{sessionId}/permissions`).
    ///
    /// For unloaded persisted sessions, resolves effective policy and sandbox diagnostics lock-free
    /// from the session's `cwd` and host `WorkspaceConfig` (`live: false`, `sessionGrants: []`).
    ///
    /// # Errors
    /// Returns [`ServerError::SessionNotFound`] if the session does not exist.
    pub async fn get_session_permissions(
        &self,
        session_id: &SessionId,
    ) -> Result<SessionPermissionsView, ServerError> {
        if let Ok(handle) = self.loaded_handle(session_id).await {
            self.events.touch_activity(session_id);
            return handle.permissions_view().await.map_err(ServerError::from);
        }
        let persisted = self.store.read_session(session_id)?;
        let cwd = PathBuf::from(&persisted.cwd);
        let resolved_ws = self.resolve_workspace_for_cwd(&cwd)?;
        let (trust, trust_known, policy_snapshot, repo_policy_summary) =
            if let Some(state) = resolved_ws {
                (
                    state.trust,
                    state.trust_known,
                    state.resolved.snapshot,
                    state.resolved.repo_summary.map(|s| s.to_dto()),
                )
            } else {
                let trust = rpi_policy::WorkspaceTrust::Untrusted;
                (
                    trust,
                    false,
                    rpi_policy::PolicySnapshot::empty(cwd, trust),
                    None,
                )
            };
        let host_rules_in_snapshot = self.config.workspace_config.is_some();
        let permissions =
            self.resolve_session_permissions(None, &policy_snapshot, host_rules_in_snapshot)?;
        let policy_mode = permissions.mode.to_policy_mode();
        let sandbox_mode = match policy_mode {
            rpi_policy::PermissionMode::ReadOnly => rpi_policy::SandboxMode::ReadOnly,
            rpi_policy::PermissionMode::Auto => policy_snapshot.default_sandbox.clone(),
            rpi_policy::PermissionMode::FullAccess => rpi_policy::SandboxMode::Unrestricted,
        };
        let (sandbox_active, sandbox_unavailable_reason) =
            if sandbox_mode == rpi_policy::SandboxMode::Unrestricted {
                (false, None)
            } else {
                let availability = rpi_policy::default_sandbox_runtime().probe_capabilities();
                let active = availability.is_enforced_with_network_isolation();
                let reason = match availability {
                    rpi_policy::SandboxAvailability::Full { .. } => None,
                    rpi_policy::SandboxAvailability::FilesystemOnly { reason, .. }
                    | rpi_policy::SandboxAvailability::Unavailable { reason } => Some(reason),
                };
                (active, reason)
            };
        let diag = rpi_policy::inspect_policy_snapshot(
            &policy_snapshot,
            policy_mode,
            sandbox_mode.clone(),
            &[],
        );
        let effective_rules = diag
            .effective_rules
            .into_iter()
            .map(|r| EffectiveRule {
                tier: match r.tier {
                    rpi_policy::ConfigTier::RuntimeCli => PolicyTier::RuntimeCli,
                    rpi_policy::ConfigTier::SessionMemory => PolicyTier::SessionMemory,
                    rpi_policy::ConfigTier::WorkspaceLocal => PolicyTier::ProjectLocal,
                    rpi_policy::ConfigTier::ProjectShared => PolicyTier::ProjectShared,
                    rpi_policy::ConfigTier::UserGlobal => PolicyTier::UserGlobal,
                },
                id: r.rule_id,
                effect: match r.effect {
                    rpi_policy::PolicyDecision::Allow => PermissionEffect::Allow,
                    rpi_policy::PolicyDecision::Ask => PermissionEffect::Ask,
                    rpi_policy::PolicyDecision::Deny => PermissionEffect::Deny,
                },
                priority: r.priority,
                summary: r.summary,
                shadowed_by: r.shadowed_by.map(|s| format!("{}:{}", s.tier, s.rule_id)),
            })
            .collect();
        let shadowed_warnings = diag
            .shadowed_warnings
            .into_iter()
            .map(|w| w.reason)
            .collect();
        let workspace_trust = match trust {
            rpi_policy::WorkspaceTrust::Trusted => WorkspaceTrust::Trusted,
            rpi_policy::WorkspaceTrust::Untrusted => WorkspaceTrust::Untrusted,
        };
        let protocol_sandbox_mode = match sandbox_mode {
            rpi_policy::SandboxMode::ReadOnly => SandboxMode::ReadOnly,
            rpi_policy::SandboxMode::WorkspaceWrite(_) => SandboxMode::WorkspaceWrite,
            rpi_policy::SandboxMode::Unrestricted => SandboxMode::Unrestricted,
        };
        Ok(SessionPermissionsView {
            session_id: session_id.clone(),
            live: false,
            mode: permissions.mode.to_dto(),
            sandbox_mode: protocol_sandbox_mode,
            sandbox_active,
            sandbox_unavailable_reason,
            allow_full_access: self.config.policy_ceiling.allow_full_access,
            workspace_trust,
            workspace_trust_known: trust_known,
            ignored_untrusted_count: diag.ignored_untrusted.len(),
            repo_policy_summary,
            effective_rules,
            shadowed_warnings,
            session_grants: Vec::new(),
        })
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
                .resolve(Some(&PermissionsConfig {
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
                        WorkspaceTrustAction::Trust | WorkspaceTrustAction::TrustParent => {
                            rpi_policy::WorkspaceTrust::Trusted
                        }
                        WorkspaceTrustAction::Untrust | WorkspaceTrustAction::SessionUntrusted => {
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
            let permission_mode = if let Some(ref perms) = req.permissions {
                Some(self.config.policy_ceiling.resolve(Some(perms))?.mode)
            } else {
                None
            };
            if let Some(0) = req.max_steps {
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
                None => None,
            };
            let overrides = OpenSessionOverrides {
                model_switch,
                options: req.options,
                permission_mode,
                max_steps: req.max_steps,
                approval_timeout,
            };
            self.events.touch_activity(session_id);
            let session = if overrides.is_empty() {
                handle.session_snapshot()
            } else {
                handle.apply_open_overrides(overrides).await?
            };
            return Ok(OpenSessionResponse {
                session: self.overlay_live_session(session),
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
        } else if let Some(profile) = self.models.resolve_model_ref(&persisted.model) {
            profile
        } else {
            self.resolve_session_model(None, ws_defaults)?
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
        )?;

        lifecycle::evict_lru_if_needed(self).await;

        let mut options = SessionOptions::new(profile.client.clone(), profile.model.clone());
        options.approval = ApprovalOptions {
            channel: ApprovalChannel::Handle,
            timeout: approval_timeout,
        };
        options.workspace = workspace;
        options.request_options = request_options;

        let session_dir = self.store.session_dir(session_id);
        let handle = self.runtime.open_session(options, session_dir).await?;
        self.events
            .attach_session(&handle, Arc::clone(&self.approvals));
        let view = handle.snapshot();
        Ok(OpenSessionResponse {
            session: self.overlay_live_session(view.session),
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
        let events_path = self.store.session_dir(session_id).join("events.jsonl");
        if !events_path.is_file() {
            if let Ok(handle) = self.loaded_handle(session_id).await {
                let storage = handle.session_snapshot().storage;
                let msg = match storage {
                    SessionStorage::Memory => {
                        "cannot fork an in-memory session without persistence"
                    }
                    _ => "cannot fork an unmaterialized draft session; send a message first",
                };
                return Err(ServerError::invalid_param(Some("sessionId"), msg));
            }
            return Err(ServerError::SessionNotFound(session_id.clone()));
        }
        self.store
            .fork(
                session_id,
                ForkOptions {
                    from_item_id: req.from_item_id,
                    title: req.title,
                    metadata: req.metadata,
                },
            )
            .map_err(ServerError::from)
    }

    // -------------------------------------------------------------------------
    // Artifacts, Export, GC & Repair
    // -------------------------------------------------------------------------

    /// Reads raw bytes and MIME type of one session artifact (`GET /v1/sessions/{id}/artifacts/{art}`).
    ///
    /// # Errors
    /// Returns [`ServerError::SessionNotFound`] or [`ServerError::ArtifactNotFound`].
    pub async fn read_artifact_bytes(
        &self,
        session_id: &SessionId,
        artifact_id: &ArtifactId,
    ) -> Result<ArtifactBlob, ServerError> {
        if let Ok(handle) = self.loaded_handle(session_id).await {
            return handle
                .read_artifact_bytes(artifact_id)
                .await
                .map_err(ServerError::from);
        }
        let store = self.store.clone();
        let sid = session_id.clone();
        let aid = artifact_id.clone();
        tokio::task::spawn_blocking(move || store.read_artifact_bytes(&sid, &aid))
            .await
            .map_err(|err| ServerError::Internal(format!("artifact read task failed: {err}")))?
            .map_err(ServerError::from)
    }

    /// Reads paginated 1-based UTF-8 lines of a text or JSON artifact
    /// (`GET /v1/sessions/{id}/artifacts/{art}/lines`).
    ///
    /// # Errors
    /// Returns [`ServerError::SessionNotFound`], [`ServerError::ArtifactNotFound`],
    /// [`ServerError::NonTextArtifact`], or [`ServerError::InvalidParameter`].
    pub async fn read_artifact_lines(
        &self,
        session_id: &SessionId,
        artifact_id: &ArtifactId,
        offset: usize,
        limit: usize,
    ) -> Result<ArtifactLinesPage, ServerError> {
        if let Ok(handle) = self.loaded_handle(session_id).await {
            return handle
                .read_artifact_lines(artifact_id, offset, limit)
                .await
                .map_err(ServerError::from);
        }
        let store = self.store.clone();
        let sid = session_id.clone();
        let aid = artifact_id.clone();
        tokio::task::spawn_blocking(move || store.read_artifact_lines(&sid, &aid, offset, limit))
            .await
            .map_err(|err| ServerError::Internal(format!("artifact read task failed: {err}")))?
            .map_err(ServerError::from)
    }

    /// Exports a persisted session as Markdown or structured JSON (`GET /v1/sessions/{id}/export`).
    ///
    /// # Errors
    /// Returns [`ServerError::SessionNotFound`], [`ServerError::InvalidParameter`] (for memory or
    /// unmaterialized draft sessions), or [`ServerError::SessionCorrupt`].
    pub async fn export_session(
        &self,
        session_id: &SessionId,
        format: ExportFormat,
        redact: bool,
    ) -> Result<ExportedSession, ServerError> {
        let events_path = self.store.session_dir(session_id).join("events.jsonl");
        if !events_path.is_file() {
            if self.loaded_handle(session_id).await.is_ok() {
                return Err(ServerError::invalid_param(
                    Some("sessionId"),
                    "cannot export an unmaterialized draft or in-memory session",
                ));
            }
            return Err(ServerError::SessionNotFound(session_id.clone()));
        }
        let store = self.store.clone();
        let sid = session_id.clone();
        tokio::task::spawn_blocking(move || {
            store.export(&sid, rpi_session::ExportOptions { format, redact })
        })
        .await
        .map_err(|err| ServerError::Internal(format!("export task failed: {err}")))?
        .map_err(ServerError::from)
    }

    /// Runs explicit garbage collection over persisted session storage (`POST /v1/sessions/gc`).
    ///
    /// Active locked sessions are always skipped safely.
    ///
    /// # Errors
    /// Returns [`ServerError::Internal`] on storage I/O failure.
    pub async fn gc_sessions(&self, opts: GcOptions) -> Result<GcReport, ServerError> {
        self.ensure_accepting()?;
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || store.gc(opts))
            .await
            .map_err(|err| ServerError::Internal(format!("gc task failed: {err}")))?
            .map_err(ServerError::from)
    }

    /// Repairs truncated tails, orphan temp files, and stale `meta.json` sidecars for one or all
    /// unloaded persisted sessions (`POST /v1/sessions/repair`).
    ///
    /// # Errors
    /// Returns [`ServerError::SessionNotFound`], [`ServerError::SessionLocked`], or
    /// [`ServerError::SessionCorrupt`].
    pub async fn repair_sessions(&self, target: RepairTarget) -> Result<RepairReport, ServerError> {
        self.ensure_accepting()?;
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || store.repair(target))
            .await
            .map_err(|err| ServerError::Internal(format!("repair task failed: {err}")))?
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
        let state = self.store.read_state(session_id)?;
        if let Some(snap) = state.latest_environment_snapshot()
            && let Ok(frozen) = self
                .store
                .artifacts(session_id)
                .read_json::<FrozenEnvironment>(&snap.snapshot_artifact_id)
        {
            return Ok(SessionResources {
                instructions: frozen.instructions.into_iter().map(|i| i.path).collect(),
                skills: frozen.skills,
                tools: frozen.tools,
            });
        }
        let mut workspace = WorkspaceOptions::new(state.cwd());
        workspace.skill_directories = self.config.skill_directories.clone();
        let catalog = ResourceCatalog::discover(&workspace).await?;
        Ok(SessionResources {
            instructions: Vec::new(),
            skills: catalog
                .skills
                .iter()
                .map(|s| SkillRef {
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
    // Items, Context, Pruning, Compaction & Tree
    // -------------------------------------------------------------------------

    /// Queries the authoritative compiled [`SessionContextView`] (`GET /v1/sessions/{id}/context`).
    ///
    /// For loaded sessions, reads directly from the live in-memory session owner without blocking
    /// active execution or manual compaction. For unloaded persisted sessions, inspects
    /// `events.jsonl` and `artifacts/` lock-free without starting a session owner or acquiring
    /// the JSONL write lock.
    ///
    /// # Errors
    /// Returns [`ServerError::SessionNotFound`], [`ServerError::SessionCorrupt`], or
    /// [`ServerError::ArtifactNotFound`].
    pub async fn get_session_context(
        &self,
        session_id: &SessionId,
    ) -> Result<SessionContextView, ServerError> {
        if let Ok(handle) = self.loaded_handle(session_id).await {
            return handle.context_view().await.map_err(ServerError::from);
        }
        let store = self.store.clone();
        let sid = session_id.clone();
        let models = self.models.clone();
        let workspace_config = self.config.workspace_config.clone();
        let default_context = self.config.default_context.clone();
        tokio::task::spawn_blocking(move || -> Result<SessionContextView, ServerError> {
            let state = store.read_state(&sid).map_err(ServerError::from)?;
            let artifacts = store.artifacts(&sid);
            let effective_context_opts = match &workspace_config {
                Some(ws_cfg) => {
                    let cwd = Path::new(state.cwd());
                    let (trust, _) = ws_cfg.resolve_trust(cwd);
                    ws_cfg
                        .resolve(cwd, trust, &CliPolicyArgs::default())
                        .map(|resolved| context_options_from_config(&resolved.context))
                        .unwrap_or_else(|_| default_context.clone())
                }
                None => default_context,
            };
            let fallback_model = models
                .resolve_model_ref(state.model())
                .map(|p| p.model.clone());
            rpi_harness::inspect_offline(
                &state,
                &artifacts,
                &effective_context_opts,
                fallback_model.as_ref(),
            )
            .map_err(ServerError::from)
        })
        .await
        .map_err(|err| ServerError::Internal(format!("context inspection task failed: {err}")))?
    }

    /// Explicitly prunes historical tool outputs outside the thermal protection window while idle
    /// (`POST /v1/sessions/{id}/prune`).
    ///
    /// # Errors
    /// Returns [`ServerError::SessionBusy`], [`ServerError::SessionNotFound`], or
    /// [`ServerError::InvalidParameter`] when the session is unloaded.
    pub async fn prune_session(
        &self,
        session_id: &SessionId,
        req: PruneSessionRequest,
    ) -> Result<PruneSessionResponse, ServerError> {
        self.ensure_accepting()?;
        let handle = self.require_loaded_handle(session_id).await?;
        self.events.touch_activity(session_id);
        handle.prune(req).await.map_err(ServerError::from)
    }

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
            .compact(req.instructions, req.summary, req.retained_from_item_id)
            .await?;
        Ok(CompactSessionResponse {
            compaction_item,
            record_seq,
        })
    }

    /// Reads the lightweight immutable conversation tree skeleton and active branch head
    /// (lock-free for unloaded sessions).
    ///
    /// # Errors
    /// Returns [`ServerError::SessionNotFound`] or [`ServerError::SessionCorrupt`].
    pub async fn session_tree(
        &self,
        session_id: &SessionId,
    ) -> Result<SessionTreeView, ServerError> {
        if let Ok(handle) = self.loaded_handle(session_id).await {
            return handle.tree().await.map_err(ServerError::from);
        }
        self.store.read_tree(session_id).map_err(ServerError::from)
    }

    /// Reads one immutable [`HistoryNode`] by node ID (lock-free for unloaded sessions).
    ///
    /// Strips opaque provider-internal `Thinking.signature` blobs before wire serialization.
    ///
    /// # Errors
    /// Returns [`ServerError::SessionNotFound`], [`ServerError::ItemNotFound`], or
    /// [`ServerError::SessionCorrupt`].
    pub async fn session_node(
        &self,
        session_id: &SessionId,
        node_id: &ItemId,
    ) -> Result<HistoryNode, ServerError> {
        let node = if let Ok(handle) = self.loaded_handle(session_id).await {
            handle.node(node_id).await.map_err(ServerError::from)?
        } else {
            self.store
                .read_node(session_id, node_id)
                .map_err(ServerError::from)?
        };
        Ok(node.sanitized_for_wire())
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

    /// Lists paginated [`StepSummary`] entries across a session or filtered to a single run
    /// (`GET /v1/sessions/{sessionId}/steps`).
    ///
    /// # Errors
    /// Returns [`ServerError::SessionNotFound`], [`ServerError::RunNotFound`],
    /// [`ServerError::InvalidCursor`], or [`ServerError::InvalidParameter`].
    pub async fn list_steps(
        &self,
        session_id: &SessionId,
        query: StepQuery,
    ) -> Result<ListPage<StepSummary>, ServerError> {
        if let Ok(handle) = self.loaded_handle(session_id).await {
            return handle.steps(query).await.map_err(ServerError::from);
        }
        self.store
            .read_steps(session_id, query)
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

    fn build_workspace_options(
        &self,
        cwd: PathBuf,
        resolved_ws: Option<ResolvedWorkspaceState>,
        requested_permissions: Option<&PermissionsConfig>,
        max_steps: usize,
        builtin_tools: Vec<BuiltinTool>,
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
            context_options,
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
            let context_opts = context_options_from_config(&state.resolved.context);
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
                context_opts,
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
                self.config.default_context.clone(),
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
        workspace.context = context_options;
        workspace.global_instruction_files = self.config.global_instruction_files.clone();
        workspace.global_skill_directories = self.config.global_skill_directories.clone();
        workspace.skill_directories = skill_directories;
        workspace.extensions = self.config.extensions.clone();
        Ok(workspace)
    }

    fn resolve_session_permissions(
        &self,
        requested: Option<&PermissionsConfig>,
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

/// Converts a validated [`ResolvedContextConfig`] from `rpi-config` into pure-injection
/// `rpi-harness` [`ContextOptions`].
#[must_use]
pub(crate) fn context_options_from_config(cfg: &ResolvedContextConfig) -> ContextOptions {
    ContextOptions {
        prompt_caching: cfg.prompt_caching,
        provider_context_editing: cfg.provider_context_editing,
        tool_output_max_bytes: cfg.tool_output_max_bytes,
        tool_output_max_lines: cfg.tool_output_max_lines,
        step_tool_output_max_bytes: cfg.step_tool_output_max_bytes,
        auto_prune: cfg.auto_prune,
        prune_trigger_ratio: cfg.prune_trigger_ratio,
        prune_protect_recent_tokens: cfg.prune_protect_recent_tokens,
        prune_min_reclaim_tokens: cfg.prune_min_reclaim_tokens,
        cache_ttl_seconds: cfg.cache_ttl_seconds,
        auto_compact: cfg.auto_compact,
        compact_trigger_ratio: cfg.compact_trigger_ratio,
        compact_keep_recent_tokens: cfg.compact_keep_recent_tokens,
        safety_reserve_tokens: cfg.safety_reserve_tokens,
    }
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
