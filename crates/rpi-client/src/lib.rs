//! Official Rust SDK and dual-transport client for the `rpi` control plane.
//!
//! `rpi-client` provides a single, transport-independent [`RpiClient`] trait and an ergonomic,
//! cheaply cloneable [`Client`] handle backed by either:
//!
//! - [`HttpClient`] (enabled by default): HTTP REST + SSE over TCP (`http://` / `https://`) or
//!   Unix Domain Sockets (`unix://`), with Bearer authentication, `Idempotency-Key`, structured
//!   [`rpi_protocol::ApiErrorBody`] decoding, and `Last-Event-ID` SSE auto-reconnect;
//! - [`LocalClient`] (behind the `embedded` feature): zero-network in-process adapter invoking
//!   `Arc<rpi_server::ServerCore>` directly.

pub mod daemon;
pub mod endpoint;
pub mod error;
pub mod http;
#[cfg(feature = "embedded")]
pub mod local;
pub mod sdk_approval;
pub mod types;

pub use daemon::{
    DEFAULT_IDLE_UNLOAD_SECONDS, DaemonPidFile, DaemonSpec, DaemonStatus,
    EXPECTED_PROTOCOL_VERSION, StopDaemonOutcome, connect_or_spawn, daemon_status, stop_daemon,
};
pub use endpoint::Endpoint;
pub use error::{ClientError, DaemonError};
pub use http::HttpClient;
#[cfg(feature = "embedded")]
pub use local::LocalClient;
pub use sdk_approval::{
    ApprovalDriverSummary, FnSdkApprovalHandler, SdkApprovalHandler, drive_approvals_with_callback,
    drive_run_approvals_with_callback, handle_pending_approvals,
};
pub use types::{
    ArtifactBytes, ArtifactLinesQuery, CloseMode, ExportSessionQuery, ListApprovalsQuery,
    ListItemsQuery, ListRunsQuery, ListSessionsQuery, ListStepsQuery, PageQuery,
};

use futures::Stream;
use rpi_protocol::{
    ApprovalId, ApprovalReply, ApprovalRequest, ArtifactId, ArtifactLinesPage, CheckoutRequest,
    CheckoutResponse, ClearInputsResponse, CloseSessionResponse, CompactSessionRequest,
    CompactSessionResponse, CreateSessionRequest, DeleteSessionResponse, EnqueueInputRequest,
    EnqueueInputResponse, ExpandSkillRequest, ExpandSkillResponse, ExportedSession,
    ForkSessionRequest, GcOptions, GcReport, HealthResponse, Item, ItemId, ListPage, ModelInfo,
    OpenSessionRequest, OpenSessionResponse, PruneSessionRequest, PruneSessionResponse,
    PublicConfig, ReadyResponse, RepairReport, RepairTarget, ResolveSessionPrefixResponse,
    RevokeGrantResponse, Run, RunId, ServerEvent, ServerInfo, Session, SessionContextView,
    SessionId, SessionPermissionsView, SessionResources, SessionTreeView, StartRunRequest,
    StepSummary, UpdateSessionPermissionsRequest, UpdateSessionRequest, node::HistoryNode,
};
use std::{fmt, future::Future, pin::Pin, sync::Arc};

/// Boxed `Send` future returned by object-safe [`RpiClient`] methods.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Boxed `Send` real-time stream of [`ServerEvent`] frames returned by subscriptions.
pub type ClientEventStream = Pin<Box<dyn Stream<Item = Result<ServerEvent, ClientError>> + Send>>;

/// Object-safe control-plane client contract implemented by [`HttpClient`] and `LocalClient`.
///
/// Every method accepts and returns pure `rpi-protocol` types (plus [`ClientEventStream`] for
/// subscriptions), ensuring 100% behavioral equivalence across embedded, TCP, and Unix Socket
/// transports.
pub trait RpiClient: Send + Sync {
    /// Returns `true` when backed by an in-process embedded [`LocalClient`].
    fn is_local(&self) -> bool {
        false
    }

    // -------------------------------------------------------------------------
    // System, Config & Model Discovery
    // -------------------------------------------------------------------------

    /// Process liveness probe (`GET /healthz`).
    fn health(&self) -> BoxFuture<'_, Result<HealthResponse, ClientError>>;

    /// Process readiness probe (`GET /readyz`).
    fn ready(&self) -> BoxFuture<'_, Result<ReadyResponse, ClientError>>;

    /// Queries server version, protocol version, capabilities, and loaded session count (`GET /v1/info`).
    fn info(&self) -> BoxFuture<'_, Result<ServerInfo, ClientError>>;

    /// Queries sanitized default server configuration without secrets (`GET /v1/config`).
    fn public_config(&self) -> BoxFuture<'_, Result<PublicConfig, ClientError>>;

    /// Lists paginated sanitized model profiles (`GET /v1/models`).
    fn list_models(
        &self,
        query: PageQuery,
    ) -> BoxFuture<'_, Result<ListPage<ModelInfo>, ClientError>>;

    // -------------------------------------------------------------------------
    // Sessions
    // -------------------------------------------------------------------------

    /// Lists paginated loaded and/or persisted sessions (`GET /v1/sessions`).
    fn list_sessions(
        &self,
        query: ListSessionsQuery,
    ) -> BoxFuture<'_, Result<ListPage<Session>, ClientError>>;

    /// Resolves a full `ses_*` ID or unique prefix to a session snapshot (`GET /v1/sessions/resolve`).
    fn resolve_session_prefix<'a>(
        &'a self,
        prefix: &'a str,
    ) -> BoxFuture<'a, Result<ResolveSessionPrefixResponse, ClientError>>;

    /// Downloads raw artifact bytes and media type (`GET /v1/sessions/{sessionId}/artifacts/{artifactId}`).
    fn read_artifact_bytes<'a>(
        &'a self,
        session_id: &'a SessionId,
        artifact_id: &'a ArtifactId,
    ) -> BoxFuture<'a, Result<ArtifactBytes, ClientError>>;

    /// Reads paginated UTF-8 lines of a text artifact (`GET /v1/sessions/{sessionId}/artifacts/{artifactId}/lines`).
    fn read_artifact_lines<'a>(
        &'a self,
        session_id: &'a SessionId,
        artifact_id: &'a ArtifactId,
        query: ArtifactLinesQuery,
    ) -> BoxFuture<'a, Result<ArtifactLinesPage, ClientError>>;

    /// Exports a session as Markdown or structured JSON (`GET /v1/sessions/{sessionId}/export`).
    fn export_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        query: ExportSessionQuery,
    ) -> BoxFuture<'a, Result<ExportedSession, ClientError>>;

    /// Runs session garbage collection (`POST /v1/sessions/gc`).
    fn gc_sessions(&self, opts: GcOptions) -> BoxFuture<'_, Result<GcReport, ClientError>>;

    /// Repairs corrupted session JSONL tails or metadata caches (`POST /v1/sessions/repair`).
    fn repair_sessions(
        &self,
        target: RepairTarget,
    ) -> BoxFuture<'_, Result<RepairReport, ClientError>>;

    /// Creates and loads a new session (`POST /v1/sessions`).
    fn create_session(
        &self,
        req: CreateSessionRequest,
    ) -> BoxFuture<'_, Result<Session, ClientError>>;

    /// Reads a session snapshot without forcing unloaded sessions to load (`GET /v1/sessions/{sessionId}`).
    fn get_session<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Session, ClientError>>;

    /// Partially updates session metadata, archive state, or idle-only model/options (`PATCH /v1/sessions/{sessionId}`).
    fn update_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: UpdateSessionRequest,
    ) -> BoxFuture<'a, Result<Session, ClientError>>;

    /// Loads or recovers a persisted session into memory (`POST /v1/sessions/{sessionId}/open`).
    fn open_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: OpenSessionRequest,
    ) -> BoxFuture<'a, Result<OpenSessionResponse, ClientError>>;

    /// Closes and unloads a session, releasing its exclusive JSONL lock (`POST /v1/sessions/{sessionId}/close`).
    fn close_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        mode: CloseMode,
    ) -> BoxFuture<'a, Result<CloseSessionResponse, ClientError>>;

    /// Permanently deletes a session and its persisted JSONL log (`DELETE /v1/sessions/{sessionId}`).
    fn delete_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        mode: CloseMode,
    ) -> BoxFuture<'a, Result<DeleteSessionResponse, ClientError>>;

    /// Forks a persisted session into a new independent child session (`POST /v1/sessions/{sessionId}/fork`).
    fn fork_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: ForkSessionRequest,
    ) -> BoxFuture<'a, Result<Session, ClientError>>;

    /// Queries workspace instructions, skills, and tool declarations (`GET /v1/sessions/{sessionId}/resources`).
    fn session_resources<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionResources, ClientError>>;

    /// Expands a workspace skill by name (`POST /v1/sessions/{sessionId}/skills/{name}/expand`).
    fn expand_skill<'a>(
        &'a self,
        session_id: &'a SessionId,
        name: &'a str,
        req: ExpandSkillRequest,
    ) -> BoxFuture<'a, Result<ExpandSkillResponse, ClientError>>;

    /// Queries the live `/permissions` diagnostic view for a loaded session (`GET /v1/sessions/{sessionId}/permissions`).
    fn get_session_permissions<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionPermissionsView, ClientError>>;

    /// Updates a loaded session's permission mode (`PATCH /v1/sessions/{sessionId}/permissions`).
    fn update_session_permissions<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: UpdateSessionPermissionsRequest,
    ) -> BoxFuture<'a, Result<SessionPermissionsView, ClientError>>;

    /// Revokes one live session approval grant by ID (`DELETE /v1/sessions/{sessionId}/permissions/grants/{grantId}`).
    fn revoke_session_grant<'a>(
        &'a self,
        session_id: &'a SessionId,
        grant_id: &'a str,
    ) -> BoxFuture<'a, Result<RevokeGrantResponse, ClientError>>;

    /// Clears all live session approval grants (`DELETE /v1/sessions/{sessionId}/permissions/grants`).
    fn clear_session_grants<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<RevokeGrantResponse, ClientError>>;

    // -------------------------------------------------------------------------
    // Items, Context, Pruning, Compaction & Tree
    // -------------------------------------------------------------------------

    /// Lists paginated active-path items (`GET /v1/sessions/{sessionId}/items`).
    fn list_items<'a>(
        &'a self,
        session_id: &'a SessionId,
        query: ListItemsQuery,
    ) -> BoxFuture<'a, Result<ListPage<Item>, ClientError>>;

    /// Queries the authoritative compiled context view (`GET /v1/sessions/{sessionId}/context`).
    fn get_session_context<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionContextView, ClientError>>;

    /// Explicitly prunes historical tool outputs outside the protection window while idle (`POST /v1/sessions/{sessionId}/prune`).
    fn prune_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: PruneSessionRequest,
    ) -> BoxFuture<'a, Result<PruneSessionResponse, ClientError>>;

    /// Compacts active context while idle (`POST /v1/sessions/{sessionId}/compact`).
    fn compact_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: CompactSessionRequest,
    ) -> BoxFuture<'a, Result<CompactSessionResponse, ClientError>>;

    /// Reads the lightweight immutable conversation tree skeleton (`GET /v1/sessions/{sessionId}/tree`).
    fn session_tree<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionTreeView, ClientError>>;

    /// Reads one immutable [`HistoryNode`] by node ID (`GET /v1/sessions/{sessionId}/nodes/{nodeId}`).
    fn session_node<'a>(
        &'a self,
        session_id: &'a SessionId,
        node_id: &'a ItemId,
    ) -> BoxFuture<'a, Result<HistoryNode, ClientError>>;

    /// Checks out an alternate branch head in place while idle (`POST /v1/sessions/{sessionId}/checkout`).
    fn checkout_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: CheckoutRequest,
    ) -> BoxFuture<'a, Result<CheckoutResponse, ClientError>>;

    // -------------------------------------------------------------------------
    // Runs & Multi-Step Control
    // -------------------------------------------------------------------------

    /// Lists paginated runs for a session (`GET /v1/sessions/{sessionId}/runs`).
    fn list_runs<'a>(
        &'a self,
        session_id: &'a SessionId,
        query: ListRunsQuery,
    ) -> BoxFuture<'a, Result<ListPage<Run>, ClientError>>;

    /// Starts a new run while the session is idle (`POST /v1/sessions/{sessionId}/runs`).
    fn start_run<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: StartRunRequest,
        idempotency_key: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Run, ClientError>>;

    /// Queries the authoritative snapshot of a single run (`GET /v1/sessions/{sessionId}/runs/{runId}`).
    fn get_run<'a>(
        &'a self,
        session_id: &'a SessionId,
        run_id: &'a RunId,
    ) -> BoxFuture<'a, Result<Run, ClientError>>;

    /// Waits for a run to reach a terminal state up to `timeout_ms` (`GET /v1/sessions/{sessionId}/runs/{runId}/wait`).
    fn wait_run<'a>(
        &'a self,
        session_id: &'a SessionId,
        run_id: &'a RunId,
        timeout_ms: u64,
    ) -> BoxFuture<'a, Result<Run, ClientError>>;

    /// Lists paginated per-step summaries across a session or filtered to a single run
    /// (`GET /v1/sessions/{sessionId}/steps`).
    fn list_steps<'a>(
        &'a self,
        session_id: &'a SessionId,
        query: ListStepsQuery,
    ) -> BoxFuture<'a, Result<ListPage<StepSummary>, ClientError>>;

    /// Injects `steer` or `follow_up` input into an active run (`POST /v1/sessions/{sessionId}/runs/{runId}/inputs`).
    fn enqueue_input<'a>(
        &'a self,
        session_id: &'a SessionId,
        run_id: &'a RunId,
        req: EnqueueInputRequest,
    ) -> BoxFuture<'a, Result<EnqueueInputResponse, ClientError>>;

    /// Clears unconsumed queued inputs for an active run (`DELETE /v1/sessions/{sessionId}/runs/{runId}/inputs`).
    fn clear_inputs<'a>(
        &'a self,
        session_id: &'a SessionId,
        run_id: &'a RunId,
    ) -> BoxFuture<'a, Result<ClearInputsResponse, ClientError>>;

    /// Requests cooperative cancellation of an active run (`POST /v1/sessions/{sessionId}/runs/{runId}/cancel`).
    fn cancel_run<'a>(
        &'a self,
        session_id: &'a SessionId,
        run_id: &'a RunId,
    ) -> BoxFuture<'a, Result<Run, ClientError>>;

    // -------------------------------------------------------------------------
    // Approvals
    // -------------------------------------------------------------------------

    /// Lists pending or all approval requests (`GET /v1/approvals`).
    fn list_approvals(
        &self,
        query: ListApprovalsQuery,
    ) -> BoxFuture<'_, Result<ListPage<ApprovalRequest>, ClientError>>;

    /// Queries a single approval request by ID (`GET /v1/approvals/{approvalId}`).
    fn get_approval<'a>(
        &'a self,
        approval_id: &'a ApprovalId,
    ) -> BoxFuture<'a, Result<ApprovalRequest, ClientError>>;

    /// Submits a client decision for an approval request (`POST /v1/approvals/{approvalId}/reply`).
    fn reply_approval<'a>(
        &'a self,
        approval_id: &'a ApprovalId,
        reply: ApprovalReply,
    ) -> BoxFuture<'a, Result<ApprovalRequest, ClientError>>;

    // -------------------------------------------------------------------------
    // Real-Time Event Streams
    // -------------------------------------------------------------------------

    /// Subscribes to real-time [`ServerEvent`] frames for one loaded session (`GET /v1/sessions/{sessionId}/events`).
    fn subscribe_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        last_event_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ClientEventStream, ClientError>>;

    /// Subscribes to real-time [`ServerEvent`] frames across all or filtered sessions (`GET /v1/events`).
    fn subscribe_global<'a>(
        &'a self,
        session_ids: &'a [SessionId],
        last_event_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ClientEventStream, ClientError>>;
}

/// Ergonomic, cheaply cloneable control-plane client handle wrapping `Arc<dyn RpiClient>`.
///
/// Using [`Client`] avoids generic type-parameter proliferation across UI and CLI code while
/// preserving full `Send + Sync` thread safety.
#[derive(Clone)]
pub struct Client {
    inner: Arc<dyn RpiClient>,
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Client>();
};

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("is_local", &self.inner.is_local())
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Wraps any [`RpiClient`] implementation in a [`Client`] handle.
    #[must_use]
    pub fn from_transport(transport: Arc<dyn RpiClient>) -> Self {
        Self { inner: transport }
    }

    /// Creates an in-process embedded client directly calling `core`.
    #[cfg(feature = "embedded")]
    #[must_use]
    pub fn local(core: Arc<rpi_server::ServerCore>) -> Self {
        Self::from_transport(Arc::new(LocalClient::new(core)))
    }

    /// Creates a remote HTTP/SSE client targeting a pre-parsed [`Endpoint`].
    ///
    /// # Errors
    /// Returns [`ClientError::Transport`] if the underlying HTTP client cannot be initialized.
    pub fn http(endpoint: Endpoint, token: Option<String>) -> Result<Self, ClientError> {
        let client = HttpClient::new(endpoint, token)?;
        Ok(Self::from_transport(Arc::new(client)))
    }

    /// Parses `endpoint` (`http://...`, `https://...`, or `unix://...`) and creates an HTTP/SSE client.
    ///
    /// # Errors
    /// Returns [`ClientError::InvalidEndpoint`] if `endpoint` is invalid, or
    /// [`ClientError::Transport`] if the HTTP client cannot be initialized.
    pub fn connect(endpoint: impl AsRef<str>, token: Option<String>) -> Result<Self, ClientError> {
        let parsed = Endpoint::parse(endpoint.as_ref())?;
        Self::http(parsed, token)
    }

    /// Returns `true` when backed by an in-process embedded [`LocalClient`].
    #[must_use]
    pub fn is_local(&self) -> bool {
        self.inner.is_local()
    }

    // -------------------------------------------------------------------------
    // System, Config & Model Discovery
    // -------------------------------------------------------------------------

    /// Process liveness probe (`GET /healthz`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on transport, protocol, or control-plane failure.
    pub async fn health(&self) -> Result<HealthResponse, ClientError> {
        self.inner.health().await
    }

    /// Process readiness probe (`GET /readyz`).
    ///
    /// # Errors
    /// Returns [`ClientError::Api`] with `server_shutting_down` while shutting down, or transport errors.
    pub async fn ready(&self) -> Result<ReadyResponse, ClientError> {
        self.inner.ready().await
    }

    /// Queries server version, protocol version, capabilities, and loaded session count (`GET /v1/info`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on authentication, transport, or protocol failure.
    pub async fn info(&self) -> Result<ServerInfo, ClientError> {
        self.inner.info().await
    }

    /// Queries sanitized default server configuration without secrets (`GET /v1/config`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on authentication, transport, or protocol failure.
    pub async fn public_config(&self) -> Result<PublicConfig, ClientError> {
        self.inner.public_config().await
    }

    /// Lists paginated sanitized model profiles (`GET /v1/models`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on invalid pagination parameters, authentication, or transport failure.
    pub async fn list_models(&self, query: PageQuery) -> Result<ListPage<ModelInfo>, ClientError> {
        self.inner.list_models(query).await
    }

    // -------------------------------------------------------------------------
    // Sessions
    // -------------------------------------------------------------------------

    /// Lists paginated loaded and/or persisted sessions (`GET /v1/sessions`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on invalid query parameters, authentication, or transport failure.
    pub async fn list_sessions(
        &self,
        query: ListSessionsQuery,
    ) -> Result<ListPage<Session>, ClientError> {
        self.inner.list_sessions(query).await
    }

    /// Resolves a full `ses_*` ID or unique prefix to a session snapshot (`GET /v1/sessions/resolve`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on `session_not_found`, `ambiguous_prefix`, or transport failure.
    pub async fn resolve_session_prefix(
        &self,
        prefix: &str,
    ) -> Result<ResolveSessionPrefixResponse, ClientError> {
        self.inner.resolve_session_prefix(prefix).await
    }

    /// Downloads raw artifact bytes and media type (`GET /v1/sessions/{sessionId}/artifacts/{artifactId}`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on `session_not_found`, `artifact_not_found`, or transport failure.
    pub async fn read_artifact_bytes(
        &self,
        session_id: &SessionId,
        artifact_id: &ArtifactId,
    ) -> Result<ArtifactBytes, ClientError> {
        self.inner
            .read_artifact_bytes(session_id, artifact_id)
            .await
    }

    /// Reads paginated UTF-8 lines of a text artifact (`GET /v1/sessions/{sessionId}/artifacts/{artifactId}/lines`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on `artifact_not_found`, `non_text_artifact`, or transport failure.
    pub async fn read_artifact_lines(
        &self,
        session_id: &SessionId,
        artifact_id: &ArtifactId,
        query: ArtifactLinesQuery,
    ) -> Result<ArtifactLinesPage, ClientError> {
        self.inner
            .read_artifact_lines(session_id, artifact_id, query)
            .await
    }

    /// Exports a session as Markdown or structured JSON (`GET /v1/sessions/{sessionId}/export`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on `session_not_found`, `invalid_request`, or transport failure.
    pub async fn export_session(
        &self,
        session_id: &SessionId,
        query: ExportSessionQuery,
    ) -> Result<ExportedSession, ClientError> {
        self.inner.export_session(session_id, query).await
    }

    /// Runs session garbage collection (`POST /v1/sessions/gc`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on I/O, authentication, or transport failure.
    pub async fn gc_sessions(&self, opts: GcOptions) -> Result<GcReport, ClientError> {
        self.inner.gc_sessions(opts).await
    }

    /// Repairs corrupted session JSONL tails or metadata caches (`POST /v1/sessions/repair`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on `session_not_found`, `session_locked`, or transport failure.
    pub async fn repair_sessions(&self, target: RepairTarget) -> Result<RepairReport, ClientError> {
        self.inner.repair_sessions(target).await
    }

    /// Creates and loads a new session (`POST /v1/sessions`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on validation, policy, model, or transport failure.
    pub async fn create_session(&self, req: CreateSessionRequest) -> Result<Session, ClientError> {
        self.inner.create_session(req).await
    }

    /// Reads a session snapshot without forcing unloaded sessions to load (`GET /v1/sessions/{sessionId}`).
    ///
    /// # Errors
    /// Returns [`ClientError`] if the session does not exist or transport fails.
    pub async fn get_session(&self, session_id: &SessionId) -> Result<Session, ClientError> {
        self.inner.get_session(session_id).await
    }

    /// Partially updates session metadata, archive state, or idle-only model/options (`PATCH /v1/sessions/{sessionId}`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on busy session, unknown model/session, or transport failure.
    pub async fn update_session(
        &self,
        session_id: &SessionId,
        req: UpdateSessionRequest,
    ) -> Result<Session, ClientError> {
        self.inner.update_session(session_id, req).await
    }

    /// Loads or recovers a persisted session into memory (`POST /v1/sessions/{sessionId}/open`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on missing/locked/corrupt session or transport failure.
    pub async fn open_session(
        &self,
        session_id: &SessionId,
        req: OpenSessionRequest,
    ) -> Result<OpenSessionResponse, ClientError> {
        self.inner.open_session(session_id, req).await
    }

    /// Closes and unloads a session, releasing its exclusive JSONL lock (`POST /v1/sessions/{sessionId}/close`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on `session_busy` (for [`CloseMode::Graceful`]), missing session, or transport failure.
    pub async fn close_session(
        &self,
        session_id: &SessionId,
        mode: CloseMode,
    ) -> Result<CloseSessionResponse, ClientError> {
        self.inner.close_session(session_id, mode).await
    }

    /// Permanently deletes a session and its persisted JSONL log (`DELETE /v1/sessions/{sessionId}`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on `session_busy` (for [`CloseMode::Graceful`]), `session_locked`,
    /// missing session, or transport failure.
    pub async fn delete_session(
        &self,
        session_id: &SessionId,
        mode: CloseMode,
    ) -> Result<DeleteSessionResponse, ClientError> {
        self.inner.delete_session(session_id, mode).await
    }

    /// Forks a persisted session into a new independent child session (`POST /v1/sessions/{sessionId}/fork`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on missing session/item, memory-only session, or transport failure.
    pub async fn fork_session(
        &self,
        session_id: &SessionId,
        req: ForkSessionRequest,
    ) -> Result<Session, ClientError> {
        self.inner.fork_session(session_id, req).await
    }

    /// Queries workspace instructions, skills, and tool declarations (`GET /v1/sessions/{sessionId}/resources`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on missing session or transport failure.
    pub async fn session_resources(
        &self,
        session_id: &SessionId,
    ) -> Result<SessionResources, ClientError> {
        self.inner.session_resources(session_id).await
    }

    /// Expands a workspace skill by name (`POST /v1/sessions/{sessionId}/skills/{name}/expand`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on missing session/skill (`skill_not_found`) or transport failure.
    pub async fn expand_skill(
        &self,
        session_id: &SessionId,
        name: &str,
        req: ExpandSkillRequest,
    ) -> Result<ExpandSkillResponse, ClientError> {
        self.inner.expand_skill(session_id, name, req).await
    }

    /// Queries the live `/permissions` diagnostic view (`GET /v1/sessions/{sessionId}/permissions`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on missing/unloaded session or transport failure.
    pub async fn get_session_permissions(
        &self,
        session_id: &SessionId,
    ) -> Result<SessionPermissionsView, ClientError> {
        self.inner.get_session_permissions(session_id).await
    }

    /// Hot-switches a loaded session's permission mode (`PATCH /v1/sessions/{sessionId}/permissions`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on policy ceiling / Managed lock rejection, missing session, or transport failure.
    pub async fn update_session_permissions(
        &self,
        session_id: &SessionId,
        req: UpdateSessionPermissionsRequest,
    ) -> Result<SessionPermissionsView, ClientError> {
        self.inner.update_session_permissions(session_id, req).await
    }

    /// Revokes one live session approval grant by ID (`DELETE /v1/sessions/{sessionId}/permissions/grants/{grantId}`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on invalid grant ID, missing/unloaded session, or transport failure.
    pub async fn revoke_session_grant(
        &self,
        session_id: &SessionId,
        grant_id: &str,
    ) -> Result<RevokeGrantResponse, ClientError> {
        self.inner.revoke_session_grant(session_id, grant_id).await
    }

    /// Clears all live session approval grants (`DELETE /v1/sessions/{sessionId}/permissions/grants`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on missing/unloaded session or transport failure.
    pub async fn clear_session_grants(
        &self,
        session_id: &SessionId,
    ) -> Result<RevokeGrantResponse, ClientError> {
        self.inner.clear_session_grants(session_id).await
    }

    // -------------------------------------------------------------------------
    // Items, Context, Pruning, Compaction & Tree
    // -------------------------------------------------------------------------

    /// Lists paginated active-path items (`GET /v1/sessions/{sessionId}/items`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on missing session, invalid cursor, or transport failure.
    pub async fn list_items(
        &self,
        session_id: &SessionId,
        query: ListItemsQuery,
    ) -> Result<ListPage<Item>, ClientError> {
        self.inner.list_items(session_id, query).await
    }

    /// Queries the authoritative compiled context view (`GET /v1/sessions/{sessionId}/context`).
    ///
    /// Works identically for loaded in-memory sessions and lock-free unloaded persisted sessions.
    ///
    /// # Errors
    /// Returns [`ClientError`] on missing/corrupt session, missing artifact, or transport failure.
    pub async fn get_session_context(
        &self,
        session_id: &SessionId,
    ) -> Result<SessionContextView, ClientError> {
        self.inner.get_session_context(session_id).await
    }

    /// Explicitly prunes historical tool outputs outside the thermal protection window while idle
    /// (`POST /v1/sessions/{sessionId}/prune`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on `session_busy`, missing/unloaded session, or transport failure.
    pub async fn prune_session(
        &self,
        session_id: &SessionId,
        req: PruneSessionRequest,
    ) -> Result<PruneSessionResponse, ClientError> {
        self.inner.prune_session(session_id, req).await
    }

    /// Compacts active context while idle (`POST /v1/sessions/{sessionId}/compact`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on busy session, invalid boundary, or transport failure.
    pub async fn compact_session(
        &self,
        session_id: &SessionId,
        req: CompactSessionRequest,
    ) -> Result<CompactSessionResponse, ClientError> {
        self.inner.compact_session(session_id, req).await
    }

    /// Reads the lightweight immutable conversation tree skeleton (`GET /v1/sessions/{sessionId}/tree`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on missing/corrupt session or transport failure.
    pub async fn session_tree(
        &self,
        session_id: &SessionId,
    ) -> Result<SessionTreeView, ClientError> {
        self.inner.session_tree(session_id).await
    }

    /// Reads one immutable [`HistoryNode`] by node ID (`GET /v1/sessions/{sessionId}/nodes/{nodeId}`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on missing session/node or transport failure.
    pub async fn session_node(
        &self,
        session_id: &SessionId,
        node_id: &ItemId,
    ) -> Result<HistoryNode, ClientError> {
        self.inner.session_node(session_id, node_id).await
    }

    /// Checks out an alternate branch head in place while idle (`POST /v1/sessions/{sessionId}/checkout`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on busy session, unknown item, or transport failure.
    pub async fn checkout_session(
        &self,
        session_id: &SessionId,
        req: CheckoutRequest,
    ) -> Result<CheckoutResponse, ClientError> {
        self.inner.checkout_session(session_id, req).await
    }

    // -------------------------------------------------------------------------
    // Runs & Multi-Step Control
    // -------------------------------------------------------------------------

    /// Lists paginated runs for a session (`GET /v1/sessions/{sessionId}/runs`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on missing session, invalid cursor, or transport failure.
    pub async fn list_runs(
        &self,
        session_id: &SessionId,
        query: ListRunsQuery,
    ) -> Result<ListPage<Run>, ClientError> {
        self.inner.list_runs(session_id, query).await
    }

    /// Starts a new run while the session is idle (`POST /v1/sessions/{sessionId}/runs`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on `session_busy`, `idempotency_conflict`, blank input, or transport failure.
    pub async fn start_run(
        &self,
        session_id: &SessionId,
        req: StartRunRequest,
        idempotency_key: Option<&str>,
    ) -> Result<Run, ClientError> {
        self.inner.start_run(session_id, req, idempotency_key).await
    }

    /// Queries the authoritative snapshot of a single run (`GET /v1/sessions/{sessionId}/runs/{runId}`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on missing session/run or transport failure.
    pub async fn get_run(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
    ) -> Result<Run, ClientError> {
        self.inner.get_run(session_id, run_id).await
    }

    /// Waits for a run to reach a terminal state up to `timeout_ms` (`GET /v1/sessions/{sessionId}/runs/{runId}/wait`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on `wait_timeout`, missing run/session, or transport failure.
    pub async fn wait_run(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        timeout_ms: u64,
    ) -> Result<Run, ClientError> {
        self.inner.wait_run(session_id, run_id, timeout_ms).await
    }

    /// Lists paginated per-step summaries across a session or filtered to a single run
    /// (`GET /v1/sessions/{sessionId}/steps`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on missing session/run, invalid cursor, or transport failure.
    pub async fn list_steps(
        &self,
        session_id: &SessionId,
        query: ListStepsQuery,
    ) -> Result<ListPage<StepSummary>, ClientError> {
        self.inner.list_steps(session_id, query).await
    }

    /// Injects `steer` or `follow_up` input into an active run (`POST /v1/sessions/{sessionId}/runs/{runId}/inputs`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on `stale_run`, blank input, or transport failure.
    pub async fn enqueue_input(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
        req: EnqueueInputRequest,
    ) -> Result<EnqueueInputResponse, ClientError> {
        self.inner.enqueue_input(session_id, run_id, req).await
    }

    /// Clears unconsumed queued inputs for an active run (`DELETE /v1/sessions/{sessionId}/runs/{runId}/inputs`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on `stale_run`, missing run/session, or transport failure.
    pub async fn clear_inputs(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
    ) -> Result<ClearInputsResponse, ClientError> {
        self.inner.clear_inputs(session_id, run_id).await
    }

    /// Requests cooperative cancellation of an active run (`POST /v1/sessions/{sessionId}/runs/{runId}/cancel`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on `stale_run`, missing run/session, or transport failure.
    pub async fn cancel_run(
        &self,
        session_id: &SessionId,
        run_id: &RunId,
    ) -> Result<Run, ClientError> {
        self.inner.cancel_run(session_id, run_id).await
    }

    // -------------------------------------------------------------------------
    // Approvals
    // -------------------------------------------------------------------------

    /// Lists pending or all approval requests (`GET /v1/approvals`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on invalid filter/cursor, missing session, or transport failure.
    pub async fn list_approvals(
        &self,
        query: ListApprovalsQuery,
    ) -> Result<ListPage<ApprovalRequest>, ClientError> {
        self.inner.list_approvals(query).await
    }

    /// Queries a single approval request by ID (`GET /v1/approvals/{approvalId}`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on missing approval or transport failure.
    pub async fn get_approval(
        &self,
        approval_id: &ApprovalId,
    ) -> Result<ApprovalRequest, ClientError> {
        self.inner.get_approval(approval_id).await
    }

    /// Submits a client decision for an approval request (`POST /v1/approvals/{approvalId}/reply`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on conflict, invalid decision, missing approval, or transport failure.
    pub async fn reply_approval(
        &self,
        approval_id: &ApprovalId,
        reply: ApprovalReply,
    ) -> Result<ApprovalRequest, ClientError> {
        self.inner.reply_approval(approval_id, reply).await
    }

    // -------------------------------------------------------------------------
    // Real-Time Event Streams
    // -------------------------------------------------------------------------

    /// Subscribes to real-time [`ServerEvent`] frames for one loaded session (`GET /v1/sessions/{sessionId}/events`).
    ///
    /// # Errors
    /// Returns [`ClientError`] if the session does not exist, is unloaded, authentication fails,
    /// or the transport cannot establish the stream.
    pub async fn subscribe_session(
        &self,
        session_id: &SessionId,
        last_event_id: Option<&str>,
    ) -> Result<ClientEventStream, ClientError> {
        self.inner
            .subscribe_session(session_id, last_event_id)
            .await
    }

    /// Subscribes to real-time [`ServerEvent`] frames across all or filtered sessions (`GET /v1/events`).
    ///
    /// # Errors
    /// Returns [`ClientError`] on server shutdown, authentication, or transport failure.
    pub async fn subscribe_global(
        &self,
        session_ids: &[SessionId],
        last_event_id: Option<&str>,
    ) -> Result<ClientEventStream, ClientError> {
        self.inner
            .subscribe_global(session_ids, last_event_id)
            .await
    }
}

impl RpiClient for Client {
    fn is_local(&self) -> bool {
        self.inner.is_local()
    }

    fn health(&self) -> BoxFuture<'_, Result<HealthResponse, ClientError>> {
        self.inner.health()
    }

    fn ready(&self) -> BoxFuture<'_, Result<ReadyResponse, ClientError>> {
        self.inner.ready()
    }

    fn info(&self) -> BoxFuture<'_, Result<ServerInfo, ClientError>> {
        self.inner.info()
    }

    fn public_config(&self) -> BoxFuture<'_, Result<PublicConfig, ClientError>> {
        self.inner.public_config()
    }

    fn list_models(
        &self,
        query: PageQuery,
    ) -> BoxFuture<'_, Result<ListPage<ModelInfo>, ClientError>> {
        self.inner.list_models(query)
    }

    fn list_sessions(
        &self,
        query: ListSessionsQuery,
    ) -> BoxFuture<'_, Result<ListPage<Session>, ClientError>> {
        self.inner.list_sessions(query)
    }

    fn resolve_session_prefix<'a>(
        &'a self,
        prefix: &'a str,
    ) -> BoxFuture<'a, Result<ResolveSessionPrefixResponse, ClientError>> {
        self.inner.resolve_session_prefix(prefix)
    }

    fn read_artifact_bytes<'a>(
        &'a self,
        session_id: &'a SessionId,
        artifact_id: &'a ArtifactId,
    ) -> BoxFuture<'a, Result<ArtifactBytes, ClientError>> {
        self.inner.read_artifact_bytes(session_id, artifact_id)
    }

    fn read_artifact_lines<'a>(
        &'a self,
        session_id: &'a SessionId,
        artifact_id: &'a ArtifactId,
        query: ArtifactLinesQuery,
    ) -> BoxFuture<'a, Result<ArtifactLinesPage, ClientError>> {
        self.inner
            .read_artifact_lines(session_id, artifact_id, query)
    }

    fn export_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        query: ExportSessionQuery,
    ) -> BoxFuture<'a, Result<ExportedSession, ClientError>> {
        self.inner.export_session(session_id, query)
    }

    fn gc_sessions(&self, opts: GcOptions) -> BoxFuture<'_, Result<GcReport, ClientError>> {
        self.inner.gc_sessions(opts)
    }

    fn repair_sessions(
        &self,
        target: RepairTarget,
    ) -> BoxFuture<'_, Result<RepairReport, ClientError>> {
        self.inner.repair_sessions(target)
    }

    fn create_session(
        &self,
        req: CreateSessionRequest,
    ) -> BoxFuture<'_, Result<Session, ClientError>> {
        self.inner.create_session(req)
    }

    fn get_session<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Session, ClientError>> {
        self.inner.get_session(session_id)
    }

    fn update_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: UpdateSessionRequest,
    ) -> BoxFuture<'a, Result<Session, ClientError>> {
        self.inner.update_session(session_id, req)
    }

    fn open_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: OpenSessionRequest,
    ) -> BoxFuture<'a, Result<OpenSessionResponse, ClientError>> {
        self.inner.open_session(session_id, req)
    }

    fn close_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        mode: CloseMode,
    ) -> BoxFuture<'a, Result<CloseSessionResponse, ClientError>> {
        self.inner.close_session(session_id, mode)
    }

    fn delete_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        mode: CloseMode,
    ) -> BoxFuture<'a, Result<DeleteSessionResponse, ClientError>> {
        self.inner.delete_session(session_id, mode)
    }

    fn fork_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: ForkSessionRequest,
    ) -> BoxFuture<'a, Result<Session, ClientError>> {
        self.inner.fork_session(session_id, req)
    }

    fn session_resources<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionResources, ClientError>> {
        self.inner.session_resources(session_id)
    }

    fn expand_skill<'a>(
        &'a self,
        session_id: &'a SessionId,
        name: &'a str,
        req: ExpandSkillRequest,
    ) -> BoxFuture<'a, Result<ExpandSkillResponse, ClientError>> {
        self.inner.expand_skill(session_id, name, req)
    }

    fn get_session_permissions<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionPermissionsView, ClientError>> {
        self.inner.get_session_permissions(session_id)
    }

    fn update_session_permissions<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: UpdateSessionPermissionsRequest,
    ) -> BoxFuture<'a, Result<SessionPermissionsView, ClientError>> {
        self.inner.update_session_permissions(session_id, req)
    }

    fn revoke_session_grant<'a>(
        &'a self,
        session_id: &'a SessionId,
        grant_id: &'a str,
    ) -> BoxFuture<'a, Result<RevokeGrantResponse, ClientError>> {
        self.inner.revoke_session_grant(session_id, grant_id)
    }

    fn clear_session_grants<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<RevokeGrantResponse, ClientError>> {
        self.inner.clear_session_grants(session_id)
    }

    fn list_items<'a>(
        &'a self,
        session_id: &'a SessionId,
        query: ListItemsQuery,
    ) -> BoxFuture<'a, Result<ListPage<Item>, ClientError>> {
        self.inner.list_items(session_id, query)
    }

    fn get_session_context<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionContextView, ClientError>> {
        self.inner.get_session_context(session_id)
    }

    fn prune_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: PruneSessionRequest,
    ) -> BoxFuture<'a, Result<PruneSessionResponse, ClientError>> {
        self.inner.prune_session(session_id, req)
    }

    fn compact_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: CompactSessionRequest,
    ) -> BoxFuture<'a, Result<CompactSessionResponse, ClientError>> {
        self.inner.compact_session(session_id, req)
    }

    fn session_tree<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionTreeView, ClientError>> {
        self.inner.session_tree(session_id)
    }

    fn session_node<'a>(
        &'a self,
        session_id: &'a SessionId,
        node_id: &'a ItemId,
    ) -> BoxFuture<'a, Result<HistoryNode, ClientError>> {
        self.inner.session_node(session_id, node_id)
    }

    fn checkout_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: CheckoutRequest,
    ) -> BoxFuture<'a, Result<CheckoutResponse, ClientError>> {
        self.inner.checkout_session(session_id, req)
    }

    fn list_runs<'a>(
        &'a self,
        session_id: &'a SessionId,
        query: ListRunsQuery,
    ) -> BoxFuture<'a, Result<ListPage<Run>, ClientError>> {
        self.inner.list_runs(session_id, query)
    }

    fn start_run<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: StartRunRequest,
        idempotency_key: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Run, ClientError>> {
        self.inner.start_run(session_id, req, idempotency_key)
    }

    fn get_run<'a>(
        &'a self,
        session_id: &'a SessionId,
        run_id: &'a RunId,
    ) -> BoxFuture<'a, Result<Run, ClientError>> {
        self.inner.get_run(session_id, run_id)
    }

    fn wait_run<'a>(
        &'a self,
        session_id: &'a SessionId,
        run_id: &'a RunId,
        timeout_ms: u64,
    ) -> BoxFuture<'a, Result<Run, ClientError>> {
        self.inner.wait_run(session_id, run_id, timeout_ms)
    }

    fn list_steps<'a>(
        &'a self,
        session_id: &'a SessionId,
        query: ListStepsQuery,
    ) -> BoxFuture<'a, Result<ListPage<StepSummary>, ClientError>> {
        self.inner.list_steps(session_id, query)
    }

    fn enqueue_input<'a>(
        &'a self,
        session_id: &'a SessionId,
        run_id: &'a RunId,
        req: EnqueueInputRequest,
    ) -> BoxFuture<'a, Result<EnqueueInputResponse, ClientError>> {
        self.inner.enqueue_input(session_id, run_id, req)
    }

    fn clear_inputs<'a>(
        &'a self,
        session_id: &'a SessionId,
        run_id: &'a RunId,
    ) -> BoxFuture<'a, Result<ClearInputsResponse, ClientError>> {
        self.inner.clear_inputs(session_id, run_id)
    }

    fn cancel_run<'a>(
        &'a self,
        session_id: &'a SessionId,
        run_id: &'a RunId,
    ) -> BoxFuture<'a, Result<Run, ClientError>> {
        self.inner.cancel_run(session_id, run_id)
    }

    fn list_approvals(
        &self,
        query: ListApprovalsQuery,
    ) -> BoxFuture<'_, Result<ListPage<ApprovalRequest>, ClientError>> {
        self.inner.list_approvals(query)
    }

    fn get_approval<'a>(
        &'a self,
        approval_id: &'a ApprovalId,
    ) -> BoxFuture<'a, Result<ApprovalRequest, ClientError>> {
        self.inner.get_approval(approval_id)
    }

    fn reply_approval<'a>(
        &'a self,
        approval_id: &'a ApprovalId,
        reply: ApprovalReply,
    ) -> BoxFuture<'a, Result<ApprovalRequest, ClientError>> {
        self.inner.reply_approval(approval_id, reply)
    }

    fn subscribe_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        last_event_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ClientEventStream, ClientError>> {
        self.inner.subscribe_session(session_id, last_event_id)
    }

    fn subscribe_global<'a>(
        &'a self,
        session_ids: &'a [SessionId],
        last_event_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ClientEventStream, ClientError>> {
        self.inner.subscribe_global(session_ids, last_event_id)
    }
}
