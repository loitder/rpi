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
        CloseMode, ListApprovalsQuery, ListItemsQuery, ListRunsQuery, ListSessionsQuery, PageQuery,
        TreeItems,
    },
};
use bytes::Bytes;
use http::{HeaderName, HeaderValue, Method};
use rpi_protocol::{
    ApprovalId, ApprovalReply, ApprovalRequest, ApprovalStatusFilter, ArchivedFilter,
    CheckoutRequest, CheckoutResponse, ClearInputsResponse, CloseSessionRequest,
    CloseSessionResponse, CompactSessionRequest, CompactSessionResponse, CreateSessionRequest,
    DeleteSessionResponse, EnqueueInputRequest, EnqueueInputResponse, ExpandSkillRequest,
    ExpandSkillResponse, ForkSessionRequest, HealthResponse, Item, ListPage, ModelInfo,
    OpenSessionRequest, OpenSessionResponse, PublicConfig, ReadyResponse, RevokeGrantResponse, Run,
    RunId, ServerInfo, Session, SessionId, SessionPermissionsView, SessionResources,
    SessionScopeFilter, SessionTreeView, SortOrder, StartRunRequest, StepSummary,
    UpdateSessionPermissionsRequest, UpdateSessionRequest,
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
            if let Some(cwd) = query.cwd {
                params.push(("cwd".into(), cwd));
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
        items: TreeItems,
    ) -> BoxFuture<'a, Result<SessionTreeView, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/sessions/{session_id}/tree");
            let params = if items.is_included() {
                vec![("includeItems".into(), "true".into())]
            } else {
                Vec::new()
            };
            self.request_json(Method::GET, &path, &params, &[], None)
                .await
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
        run_id: &'a RunId,
        query: PageQuery,
    ) -> BoxFuture<'a, Result<ListPage<StepSummary>, ClientError>> {
        Box::pin(async move {
            let path = format!("/v1/sessions/{session_id}/runs/{run_id}/steps");
            let mut params = Vec::new();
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
