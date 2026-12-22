//! Remote HTTP REST + SSE [`RpiClient`] implementation supporting TCP and Unix Domain Sockets.

mod sse;
mod transport;

use crate::{
    BoxFuture, ClientEventStream, RpiClient,
    endpoint::Endpoint,
    error::ClientError,
    http::{
        sse::{ReconnectPolicy, reconnecting_sse_stream},
        transport::{HttpTransport, collect_body, decode_error_response},
    },
    types::{
        ArtifactBytes, ArtifactLinesQuery, CloseMode, ExportSessionQuery, ListApprovalsQuery,
        ListItemsQuery, ListRunsQuery, ListSessionsQuery, ListStepsQuery, PageQuery,
    },
};
use bytes::Bytes;
use http::{HeaderName, HeaderValue, Method, header};
use rpi_protocol::{
    ApprovalId, ApprovalReply, ApprovalRequest, ApprovalStatusFilter, ArchivedFilter, ArtifactId,
    ArtifactLinesPage, CheckoutRequest, CheckoutResponse, ClearInputsResponse, CloseSessionRequest,
    CloseSessionResponse, CompactSessionRequest, CompactSessionResponse, CreateSessionRequest,
    DeleteSessionResponse, EnqueueInputRequest, EnqueueInputResponse, ExpandSkillRequest,
    ExpandSkillResponse, ExportFormat, ExportedSession, ForkSessionRequest, GcOptions, GcReport,
    HealthResponse, Item, ItemId, ListPage, ModelInfo, OpenSessionRequest, OpenSessionResponse,
    PruneSessionRequest, PruneSessionResponse, PublicConfig, ReadyResponse, RepairReport,
    RepairTarget, ResolveSessionPrefixResponse, RevokeGrantResponse, Run, RunId, ServerInfo,
    Session, SessionContextView, SessionId, SessionKind, SessionPermissionsView, SessionResources,
    SessionScopeFilter, SessionTreeView, SortOrder, StartRunRequest, StepSummary,
    UpdateSessionPermissionsRequest, UpdateSessionRequest, node::HistoryNode,
};
use serde::{Serialize, de::DeserializeOwned};
use std::{fmt, sync::Arc};

/// Official HTTP REST + SSE client for `rpi-server`.
///
/// Supports both TCP (`http://` / `https://`) and Unix Domain Socket (`unix://`) endpoints,
/// Bearer token authentication, `Idempotency-Key` headers, structured [`rpi_protocol::ApiErrorBody`]
/// decoding, and automatic `Last-Event-ID` SSE reconnection.
#[derive(Clone)]
pub struct HttpClient {
    transport: Arc<HttpTransport>,
    reconnect_policy: ReconnectPolicy,
}

impl fmt::Debug for HttpClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpClient")
            .field("transport", &self.transport)
            .finish()
    }
}

impl HttpClient {
    /// Creates an [`HttpClient`] for a validated [`Endpoint`] and optional Bearer token.
    ///
    /// # Errors
    /// Returns [`ClientError::Transport`] if the underlying HTTP client cannot be initialized.
    pub fn new(endpoint: Endpoint, token: Option<String>) -> Result<Self, ClientError> {
        let transport = HttpTransport::new(endpoint, token)?;
        Ok(Self {
            transport: Arc::new(transport),
            reconnect_policy: ReconnectPolicy::default(),
        })
    }

    /// Parses `endpoint` (`http://...`, `https://...`, or `unix://...`) and constructs an [`HttpClient`].
    ///
    /// # Errors
    /// Returns [`ClientError::InvalidEndpoint`] if `endpoint` is malformed, or
    /// [`ClientError::Transport`] if the underlying HTTP client cannot be initialized.
    pub fn connect(endpoint: impl AsRef<str>, token: Option<String>) -> Result<Self, ClientError> {
        let parsed = Endpoint::parse(endpoint.as_ref())?;
        Self::new(parsed, token)
    }

    /// Returns the configured [`Endpoint`].
    #[must_use]
    pub fn endpoint(&self) -> &Endpoint {
        self.transport.endpoint()
    }

    async fn request_json<Res: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        query: &[(String, String)],
        extra_headers: &[(HeaderName, HeaderValue)],
        body: Option<Bytes>,
    ) -> Result<Res, ClientError> {
        let resp = self
            .transport
            .send(method, path, query, extra_headers, body)
            .await?;
        let raw = collect_body(resp.body).await?;
        if !resp.status.is_success() {
            return Err(decode_error_response(resp.status, &raw));
        }
        serde_json::from_slice(&raw).map_err(|err| {
            ClientError::Protocol(format!("failed to decode JSON response body: {err}"))
        })
    }

    async fn request_bytes(
        &self,
        method: Method,
        path: &str,
        query: &[(String, String)],
    ) -> Result<ArtifactBytes, ClientError> {
        let resp = self.transport.send(method, path, query, &[], None).await?;
        let media_type = resp
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_owned();
        let raw = collect_body(resp.body).await?;
        if !resp.status.is_success() {
            return Err(decode_error_response(resp.status, &raw));
        }
        Ok(ArtifactBytes {
            media_type,
            bytes: raw.to_vec(),
        })
    }

    fn serialize_body<Req: Serialize>(req: &Req) -> Result<Bytes, ClientError> {
        serde_json::to_vec(req).map(Bytes::from).map_err(|err| {
            ClientError::Protocol(format!("failed to serialize request body: {err}"))
        })
    }
}

fn scope_to_str(scope: SessionScopeFilter) -> &'static str {
    match scope {
        SessionScopeFilter::All => "all",
        SessionScopeFilter::Loaded => "loaded",
        SessionScopeFilter::Persisted => "persisted",
    }
}

fn archived_to_str(archived: ArchivedFilter) -> &'static str {
    match archived {
        ArchivedFilter::False => "false",
        ArchivedFilter::True => "true",
        ArchivedFilter::All => "all",
    }
}

fn order_to_str(order: SortOrder) -> &'static str {
    match order {
        SortOrder::Asc => "asc",
        SortOrder::Desc => "desc",
    }
}

fn kind_to_str(kind: SessionKind) -> &'static str {
    match kind {
        SessionKind::Primary => "primary",
        SessionKind::Subagent => "subagent",
    }
}

fn export_format_to_str(format: ExportFormat) -> &'static str {
    match format {
        ExportFormat::Markdown => "markdown",
        ExportFormat::Json => "json",
    }
}

fn approval_status_to_str(status: ApprovalStatusFilter) -> &'static str {
    match status {
        ApprovalStatusFilter::Pending => "pending",
        ApprovalStatusFilter::All => "all",
    }
}

impl RpiClient for HttpClient {
    fn health(&self) -> BoxFuture<'_, Result<HealthResponse, ClientError>> {
        Box::pin(async move {
            self.request_json(Method::GET, "/healthz", &[], &[], None)
                .await
        })
    }

    fn ready(&self) -> BoxFuture<'_, Result<ReadyResponse, ClientError>> {
        Box::pin(async move {
            self.request_json(Method::GET, "/readyz", &[], &[], None)
                .await
        })
    }

    fn info(&self) -> BoxFuture<'_, Result<ServerInfo, ClientError>> {
        Box::pin(async move {
            self.request_json(Method::GET, "/v1/info", &[], &[], None)
                .await
        })
    }

    fn public_config(&self) -> BoxFuture<'_, Result<PublicConfig, ClientError>> {
        Box::pin(async move {
            self.request_json(Method::GET, "/v1/config", &[], &[], None)
                .await
        })
    }

    fn list_models(
        &self,
        query: PageQuery,
    ) -> BoxFuture<'_, Result<ListPage<ModelInfo>, ClientError>> {
        Box::pin(async move {
            let mut params = Vec::new();
            if let Some(cursor) = query.cursor {
                params.push(("cursor".into(), cursor));
            }
            if let Some(limit) = query.limit {
                params.push(("limit".into(), limit.to_string()));
            }
            self.request_json(Method::GET, "/v1/models", &params, &[], None)
                .await
        })
    }

    fn list_sessions(
        &self,
        query: ListSessionsQuery,
    ) -> BoxFuture<'_, Result<ListPage<Session>, ClientError>> {
        Box::pin(async move {
            let mut params = vec![
                ("scope".into(), scope_to_str(query.scope).into()),
                ("archived".into(), archived_to_str(query.archived).into()),
            ];
            if let Some(project_id) = query.project_id {
                params.push(("projectId".into(), project_id));
            }
            if let Some(project_cwd) = query.project_cwd {
                params.push(("projectCwd".into(), project_cwd));
            }
            if let Some(cwd) = query.cwd {
                params.push(("cwd".into(), cwd));
            }
            if let Some(kind) = query.kind {
                params.push(("kind".into(), kind_to_str(kind).into()));
            }
            if let Some(parent_session_id) = query.parent_session_id {
                params.push(("parentSessionId".into(), parent_session_id.to_string()));
            }
            if let Some(q) = query.q {
                params.push(("q".into(), q));
            }
            if query.include_empty {
                params.push(("includeEmpty".into(), "true".into()));
            }
            if let Some(cursor) = query.cursor {
                params.push(("cursor".into(), cursor));
            }
            if let Some(limit) = query.limit {
                params.push(("limit".into(), limit.to_string()));
            }
            self.request_json(Method::GET, "/v1/sessions", &params, &[], None)
                .await
        })
    }

    fn resolve_session_prefix<'a>(
        &'a self,
        prefix: &'a str,
    ) -> BoxFuture<'a, Result<ResolveSessionPrefixResponse, ClientError>> {
        Box::pin(async move {
            let params = vec![("prefix".into(), prefix.to_owned())];
            self.request_json(Method::GET, "/v1/sessions/resolve", &params, &[], None)
                .await
        })
    }

    fn read_artifact_bytes<'a>(
        &'a self,
        session_id: &'a SessionId,
        artifact_id: &'a ArtifactId,
    ) -> BoxFuture<'a, Result<ArtifactBytes, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/sessions/{session_id}/artifacts/{artifact_id}");
            self.request_bytes(Method::GET, &path, &[]).await
        })
    }

    fn read_artifact_lines<'a>(
        &'a self,
        session_id: &'a SessionId,
        artifact_id: &'a ArtifactId,
        query: ArtifactLinesQuery,
    ) -> BoxFuture<'a, Result<ArtifactLinesPage, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/sessions/{session_id}/artifacts/{artifact_id}/lines");
            let params = vec![
                ("offset".into(), query.offset.to_string()),
                ("limit".into(), query.limit.to_string()),
            ];
            self.request_json(Method::GET, &path, &params, &[], None)
                .await
        })
    }

    fn export_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        query: ExportSessionQuery,
    ) -> BoxFuture<'a, Result<ExportedSession, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/sessions/{session_id}/export");
            let params = vec![
                ("format".into(), export_format_to_str(query.format).into()),
                ("redact".into(), query.redact.to_string()),
            ];
            self.request_json(Method::GET, &path, &params, &[], None)
                .await
        })
    }

    fn gc_sessions(&self, opts: GcOptions) -> BoxFuture<'_, Result<GcReport, ClientError>> {
        Box::pin(async move {
            let body = Self::serialize_body(&opts)?;
            self.request_json(Method::POST, "/v1/sessions/gc", &[], &[], Some(body))
                .await
        })
    }

    fn repair_sessions(
        &self,
        target: RepairTarget,
    ) -> BoxFuture<'_, Result<RepairReport, ClientError>> {
        Box::pin(async move {
            let body = Self::serialize_body(&target)?;
            self.request_json(Method::POST, "/v1/sessions/repair", &[], &[], Some(body))
                .await
        })
    }

    fn create_session(
        &self,
        req: CreateSessionRequest,
    ) -> BoxFuture<'_, Result<Session, ClientError>> {
        Box::pin(async move {
            let body = Self::serialize_body(&req)?;
            self.request_json(Method::POST, "/v1/sessions", &[], &[], Some(body))
                .await
        })
    }

    fn get_session<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Session, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/sessions/{session_id}");
            self.request_json(Method::GET, &path, &[], &[], None).await
        })
    }

    fn update_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: UpdateSessionRequest,
    ) -> BoxFuture<'a, Result<Session, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/sessions/{session_id}");
            let body = Self::serialize_body(&req)?;
            self.request_json(Method::PATCH, &path, &[], &[], Some(body))
                .await
        })
    }

    fn open_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: OpenSessionRequest,
    ) -> BoxFuture<'a, Result<OpenSessionResponse, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/sessions/{session_id}/open");
            let body = Self::serialize_body(&req)?;
            self.request_json(Method::POST, &path, &[], &[], Some(body))
                .await
        })
    }

    fn close_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        mode: CloseMode,
    ) -> BoxFuture<'a, Result<CloseSessionResponse, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/sessions/{session_id}/close");
            let body = Self::serialize_body(&CloseSessionRequest {
                force: mode.is_force(),
            })?;
            self.request_json(Method::POST, &path, &[], &[], Some(body))
                .await
        })
    }

    fn delete_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        mode: CloseMode,
    ) -> BoxFuture<'a, Result<DeleteSessionResponse, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/sessions/{session_id}");
            let params: Vec<(String, String)> = if mode.is_force() {
                vec![("force".into(), "true".into())]
            } else {
                Vec::new()
            };
            self.request_json(Method::DELETE, &path, &params, &[], None)
                .await
        })
    }

    fn fork_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: ForkSessionRequest,
    ) -> BoxFuture<'a, Result<Session, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/sessions/{session_id}/fork");
            let body = Self::serialize_body(&req)?;
            self.request_json(Method::POST, &path, &[], &[], Some(body))
                .await
        })
    }

    fn session_resources<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionResources, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/sessions/{session_id}/resources");
            self.request_json(Method::GET, &path, &[], &[], None).await
        })
    }

    fn expand_skill<'a>(
        &'a self,
        session_id: &'a SessionId,
        name: &'a str,
        req: ExpandSkillRequest,
    ) -> BoxFuture<'a, Result<ExpandSkillResponse, ClientError>> {
        Box::pin(async move {
            let encoded_name = HttpTransport::encode_path_segment(name);
            let path = format!("/v1/sessions/{session_id}/skills/{encoded_name}/expand");
            let body = Self::serialize_body(&req)?;
            self.request_json(Method::POST, &path, &[], &[], Some(body))
                .await
        })
    }

    fn get_session_permissions<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionPermissionsView, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/sessions/{session_id}/permissions");
            self.request_json(Method::GET, &path, &[], &[], None).await
        })
    }

    fn update_session_permissions<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: UpdateSessionPermissionsRequest,
    ) -> BoxFuture<'a, Result<SessionPermissionsView, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/sessions/{session_id}/permissions");
            let body = Self::serialize_body(&req)?;
            self.request_json(Method::PATCH, &path, &[], &[], Some(body))
                .await
        })
    }

    fn revoke_session_grant<'a>(
        &'a self,
        session_id: &'a SessionId,
        grant_id: &'a str,
    ) -> BoxFuture<'a, Result<RevokeGrantResponse, ClientError>> {
        Box::pin(async move {
            let encoded_grant = HttpTransport::encode_path_segment(grant_id);
            let path = format!("/v1/sessions/{session_id}/permissions/grants/{encoded_grant}");
            self.request_json(Method::DELETE, &path, &[], &[], None)
                .await
        })
    }

    fn clear_session_grants<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<RevokeGrantResponse, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/sessions/{session_id}/permissions/grants");
            self.request_json(Method::DELETE, &path, &[], &[], None)
                .await
        })
    }

    fn list_items<'a>(
        &'a self,
        session_id: &'a SessionId,
        query: ListItemsQuery,
    ) -> BoxFuture<'a, Result<ListPage<Item>, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/sessions/{session_id}/items");
            let mut params = vec![("order".into(), order_to_str(query.order).into())];
            if let Some(run_id) = query.run_id {
                params.push(("runId".into(), run_id.to_string()));
            }
            if let Some(step_index) = query.step_index {
                params.push(("stepIndex".into(), step_index.to_string()));
            }
            if let Some(cursor) = query.cursor {
                params.push(("cursor".into(), cursor));
            }
            if let Some(limit) = query.limit {
                params.push(("limit".into(), limit.to_string()));
            }
            self.request_json(Method::GET, &path, &params, &[], None)
                .await
        })
    }

    fn get_session_context<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionContextView, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/sessions/{session_id}/context");
            self.request_json(Method::GET, &path, &[], &[], None).await
        })
    }

    fn prune_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: PruneSessionRequest,
    ) -> BoxFuture<'a, Result<PruneSessionResponse, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/sessions/{session_id}/prune");
            let body = Self::serialize_body(&req)?;
            self.request_json(Method::POST, &path, &[], &[], Some(body))
                .await
        })
    }

    fn compact_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: CompactSessionRequest,
    ) -> BoxFuture<'a, Result<CompactSessionResponse, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/sessions/{session_id}/compact");
            let body = Self::serialize_body(&req)?;
            self.request_json(Method::POST, &path, &[], &[], Some(body))
                .await
        })
    }

    fn session_tree<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionTreeView, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/sessions/{session_id}/tree");
            self.request_json(Method::GET, &path, &[], &[], None).await
        })
    }

    fn session_node<'a>(
        &'a self,
        session_id: &'a SessionId,
        node_id: &'a ItemId,
    ) -> BoxFuture<'a, Result<HistoryNode, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/sessions/{session_id}/nodes/{node_id}");
            self.request_json(Method::GET, &path, &[], &[], None).await
        })
    }

    fn checkout_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: CheckoutRequest,
    ) -> BoxFuture<'a, Result<CheckoutResponse, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/sessions/{session_id}/checkout");
            let body = Self::serialize_body(&req)?;
            self.request_json(Method::POST, &path, &[], &[], Some(body))
                .await
        })
    }

    fn list_runs<'a>(
        &'a self,
        session_id: &'a SessionId,
        query: ListRunsQuery,
    ) -> BoxFuture<'a, Result<ListPage<Run>, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/sessions/{session_id}/runs");
            let mut params = vec![("order".into(), order_to_str(query.order).into())];
            if let Some(cursor) = query.cursor {
                params.push(("cursor".into(), cursor));
            }
            if let Some(limit) = query.limit {
                params.push(("limit".into(), limit.to_string()));
            }
            self.request_json(Method::GET, &path, &params, &[], None)
                .await
        })
    }

    fn start_run<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: StartRunRequest,
        idempotency_key: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Run, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/sessions/{session_id}/runs");
            let body = Self::serialize_body(&req)?;
            let mut headers = Vec::new();
            if let Some(key) = idempotency_key {
                let value = HeaderValue::from_str(key).map_err(|_| {
                    ClientError::Protocol(
                        "Idempotency-Key contains invalid HTTP header characters".into(),
                    )
                })?;
                headers.push((HeaderName::from_static("idempotency-key"), value));
            }
            self.request_json(Method::POST, &path, &[], &headers, Some(body))
                .await
        })
    }

    fn get_run<'a>(
        &'a self,
        session_id: &'a SessionId,
        run_id: &'a RunId,
    ) -> BoxFuture<'a, Result<Run, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/sessions/{session_id}/runs/{run_id}");
            self.request_json(Method::GET, &path, &[], &[], None).await
        })
    }

    fn wait_run<'a>(
        &'a self,
        session_id: &'a SessionId,
        run_id: &'a RunId,
        timeout_ms: u64,
    ) -> BoxFuture<'a, Result<Run, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/sessions/{session_id}/runs/{run_id}/wait");
            let params = vec![("timeoutMs".into(), timeout_ms.to_string())];
            self.request_json(Method::GET, &path, &params, &[], None)
                .await
        })
    }

    fn list_steps<'a>(
        &'a self,
        session_id: &'a SessionId,
        query: ListStepsQuery,
    ) -> BoxFuture<'a, Result<ListPage<StepSummary>, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/sessions/{session_id}/steps");
            let mut params = vec![("order".into(), order_to_str(query.order).into())];
            if let Some(run_id) = query.run_id {
                params.push(("runId".into(), run_id.to_string()));
            }
            if let Some(cursor) = query.cursor {
                params.push(("cursor".into(), cursor));
            }
            if let Some(limit) = query.limit {
                params.push(("limit".into(), limit.to_string()));
            }
            self.request_json(Method::GET, &path, &params, &[], None)
                .await
        })
    }

    fn enqueue_input<'a>(
        &'a self,
        session_id: &'a SessionId,
        run_id: &'a RunId,
        req: EnqueueInputRequest,
    ) -> BoxFuture<'a, Result<EnqueueInputResponse, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/sessions/{session_id}/runs/{run_id}/inputs");
            let body = Self::serialize_body(&req)?;
            self.request_json(Method::POST, &path, &[], &[], Some(body))
                .await
        })
    }

    fn clear_inputs<'a>(
        &'a self,
        session_id: &'a SessionId,
        run_id: &'a RunId,
    ) -> BoxFuture<'a, Result<ClearInputsResponse, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/sessions/{session_id}/runs/{run_id}/inputs");
            self.request_json(Method::DELETE, &path, &[], &[], None)
                .await
        })
    }

    fn cancel_run<'a>(
        &'a self,
        session_id: &'a SessionId,
        run_id: &'a RunId,
    ) -> BoxFuture<'a, Result<Run, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/sessions/{session_id}/runs/{run_id}/cancel");
            self.request_json(Method::POST, &path, &[], &[], None).await
        })
    }

    fn list_approvals(
        &self,
        query: ListApprovalsQuery,
    ) -> BoxFuture<'_, Result<ListPage<ApprovalRequest>, ClientError>> {
        Box::pin(async move {
            let mut params = vec![("status".into(), approval_status_to_str(query.status).into())];
            if let Some(session_id) = query.session_id {
                params.push(("sessionId".into(), session_id.to_string()));
            }
            if let Some(cursor) = query.cursor {
                params.push(("cursor".into(), cursor));
            }
            if let Some(limit) = query.limit {
                params.push(("limit".into(), limit.to_string()));
            }
            self.request_json(Method::GET, "/v1/approvals", &params, &[], None)
                .await
        })
    }

    fn get_approval<'a>(
        &'a self,
        approval_id: &'a ApprovalId,
    ) -> BoxFuture<'a, Result<ApprovalRequest, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/approvals/{approval_id}");
            self.request_json(Method::GET, &path, &[], &[], None).await
        })
    }

    fn reply_approval<'a>(
        &'a self,
        approval_id: &'a ApprovalId,
        reply: ApprovalReply,
    ) -> BoxFuture<'a, Result<ApprovalRequest, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/approvals/{approval_id}/reply");
            let body = Self::serialize_body(&reply)?;
            self.request_json(Method::POST, &path, &[], &[], Some(body))
                .await
        })
    }

    fn subscribe_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        last_event_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ClientEventStream, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/sessions/{session_id}/events");
            let initial = self.transport.open_sse(&path, &[], last_event_id).await?;
            Ok(reconnecting_sse_stream(
                Arc::clone(&self.transport),
                path,
                Vec::new(),
                initial,
                last_event_id.map(str::to_owned),
                true,
                self.reconnect_policy,
            ))
        })
    }

    fn subscribe_global<'a>(
        &'a self,
        session_ids: &'a [SessionId],
        last_event_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ClientEventStream, ClientError>> {
        Box::pin(async move {
            let path = "/v1/events".to_owned();
            let query: Vec<(String, String)> = session_ids
                .iter()
                .map(|id| ("sessionId".into(), id.to_string()))
                .collect();
            let initial = self
                .transport
                .open_sse(&path, &query, last_event_id)
                .await?;
            Ok(reconnecting_sse_stream(
                Arc::clone(&self.transport),
                path,
                query,
                initial,
                last_event_id.map(str::to_owned),
                false,
                self.reconnect_policy,
            ))
        })
    }
}
