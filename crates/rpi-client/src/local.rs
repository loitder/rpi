//! In-process embedded [`RpiClient`] backed directly by `Arc<ServerCore>`.

use crate::{
    BoxFuture, ClientEventStream, RpiClient,
    error::ClientError,
    types::{
        ArtifactBytes, ArtifactLinesQuery, CloseMode, ExportSessionQuery, ListApprovalsQuery,
        ListItemsQuery, ListRunsQuery, ListSessionsQuery, ListStepsQuery, PageQuery,
    },
};
use futures::StreamExt;
use rpi_protocol::{
    ApprovalId, ApprovalReply, ApprovalRequest, ArtifactId, ArtifactLinesPage, CheckoutRequest,
    CheckoutResponse, ClearInputsResponse, CloseSessionRequest, CloseSessionResponse,
    CompactSessionRequest, CompactSessionResponse, CreateSessionRequest, DeleteSessionResponse,
    EnqueueInputRequest, EnqueueInputResponse, ExpandSkillRequest, ExpandSkillResponse,
    ExportedSession, ForkSessionRequest, GcOptions, GcReport, HealthResponse, Item, ItemId,
    ListPage, ModelInfo, OpenSessionRequest, OpenSessionResponse, PruneSessionRequest,
    PruneSessionResponse, PublicConfig, ReadyResponse, RepairReport, RepairTarget,
    ResolveSessionPrefixResponse, RevokeGrantResponse, Run, RunId, ServerInfo, Session,
    SessionContextView, SessionId, SessionPermissionsView, SessionResources, SessionTreeView,
    StartRunRequest, StepSummary, UpdateSessionPermissionsRequest, UpdateSessionRequest,
    node::HistoryNode,
};
use rpi_server::{ItemQuery, ListSessionsFilter, RunQuery, ServerCore, ServerError, StepQuery};
use std::sync::Arc;

/// Zero-network in-process client invoking [`ServerCore`] directly.
///
/// Available when the `embedded` Cargo feature is enabled. Errors are mapped to
/// [`ClientError::Api`] via [`ServerError::to_api_error_body`], guaranteeing 100% behavioral
/// equivalence with [`crate::HttpClient`].
#[derive(Debug, Clone)]
pub struct LocalClient {
    core: Arc<ServerCore>,
}

impl LocalClient {
    /// Wraps an [`Arc<ServerCore>`] as an embedded [`RpiClient`].
    #[must_use]
    pub const fn new(core: Arc<ServerCore>) -> Self {
        Self { core }
    }

    /// Borrows the underlying [`ServerCore`].
    #[must_use]
    pub fn core(&self) -> &Arc<ServerCore> {
        &self.core
    }
}

fn map_server_error(err: ServerError) -> ClientError {
    ClientError::Api(Box::new(err.to_api_error_body()))
}

impl RpiClient for LocalClient {
    fn is_local(&self) -> bool {
        true
    }

    fn health(&self) -> BoxFuture<'_, Result<HealthResponse, ClientError>> {
        Box::pin(async move { Ok(self.core.health()) })
    }

    fn ready(&self) -> BoxFuture<'_, Result<ReadyResponse, ClientError>> {
        Box::pin(async move { self.core.ready().map_err(map_server_error) })
    }

    fn info(&self) -> BoxFuture<'_, Result<ServerInfo, ClientError>> {
        Box::pin(async move { Ok(self.core.info().await) })
    }

    fn public_config(&self) -> BoxFuture<'_, Result<PublicConfig, ClientError>> {
        Box::pin(async move { Ok(self.core.public_config()) })
    }

    fn list_models(
        &self,
        query: PageQuery,
    ) -> BoxFuture<'_, Result<ListPage<ModelInfo>, ClientError>> {
        Box::pin(async move {
            self.core
                .list_models(query.cursor.as_deref(), query.limit)
                .map_err(map_server_error)
        })
    }

    fn list_sessions(
        &self,
        query: ListSessionsQuery,
    ) -> BoxFuture<'_, Result<ListPage<Session>, ClientError>> {
        Box::pin(async move {
            self.core
                .list_sessions(ListSessionsFilter {
                    scope: query.scope,
                    project_id: query.project_id,
                    project_cwd: query.project_cwd,
                    cwd: query.cwd,
                    kind: query.kind,
                    parent_session_id: query.parent_session_id,
                    q: query.q,
                    archived: query.archived,
                    include_empty: query.include_empty,
                    cursor: query.cursor,
                    limit: query.limit,
                })
                .await
                .map_err(map_server_error)
        })
    }

    fn resolve_session_prefix<'a>(
        &'a self,
        prefix: &'a str,
    ) -> BoxFuture<'a, Result<ResolveSessionPrefixResponse, ClientError>> {
        Box::pin(async move {
            self.core
                .resolve_session_prefix(prefix)
                .await
                .map_err(map_server_error)
        })
    }

    fn read_artifact_bytes<'a>(
        &'a self,
        session_id: &'a SessionId,
        artifact_id: &'a ArtifactId,
    ) -> BoxFuture<'a, Result<ArtifactBytes, ClientError>> {
        Box::pin(async move {
            let blob = self
                .core
                .read_artifact_bytes(session_id, artifact_id)
                .await
                .map_err(map_server_error)?;
            Ok(ArtifactBytes {
                media_type: blob.media_type,
                bytes: blob.bytes,
            })
        })
    }

    fn read_artifact_lines<'a>(
        &'a self,
        session_id: &'a SessionId,
        artifact_id: &'a ArtifactId,
        query: ArtifactLinesQuery,
    ) -> BoxFuture<'a, Result<ArtifactLinesPage, ClientError>> {
        Box::pin(async move {
            self.core
                .read_artifact_lines(session_id, artifact_id, query.offset, query.limit)
                .await
                .map_err(map_server_error)
        })
    }

    fn export_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        query: ExportSessionQuery,
    ) -> BoxFuture<'a, Result<ExportedSession, ClientError>> {
        Box::pin(async move {
            self.core
                .export_session(session_id, query.format, query.redact)
                .await
                .map_err(map_server_error)
        })
    }

    fn gc_sessions(&self, opts: GcOptions) -> BoxFuture<'_, Result<GcReport, ClientError>> {
        Box::pin(async move { self.core.gc_sessions(opts).await.map_err(map_server_error) })
    }

    fn repair_sessions(
        &self,
        target: RepairTarget,
    ) -> BoxFuture<'_, Result<RepairReport, ClientError>> {
        Box::pin(async move {
            self.core
                .repair_sessions(target)
                .await
                .map_err(map_server_error)
        })
    }

    fn create_session(
        &self,
        req: CreateSessionRequest,
    ) -> BoxFuture<'_, Result<Session, ClientError>> {
        Box::pin(async move {
            self.core
                .create_session(req)
                .await
                .map_err(map_server_error)
        })
    }

    fn get_session<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Session, ClientError>> {
        Box::pin(async move {
            self.core
                .get_session(session_id)
                .await
                .map_err(map_server_error)
        })
    }

    fn update_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: UpdateSessionRequest,
    ) -> BoxFuture<'a, Result<Session, ClientError>> {
        Box::pin(async move {
            self.core
                .update_session(session_id, req)
                .await
                .map_err(map_server_error)
        })
    }

    fn open_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: OpenSessionRequest,
    ) -> BoxFuture<'a, Result<OpenSessionResponse, ClientError>> {
        Box::pin(async move {
            self.core
                .open_session(session_id, req)
                .await
                .map_err(map_server_error)
        })
    }

    fn close_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        mode: CloseMode,
    ) -> BoxFuture<'a, Result<CloseSessionResponse, ClientError>> {
        Box::pin(async move {
            self.core
                .close_session(
                    session_id,
                    CloseSessionRequest {
                        force: mode.is_force(),
                    },
                )
                .await
                .map_err(map_server_error)
        })
    }

    fn delete_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        mode: CloseMode,
    ) -> BoxFuture<'a, Result<DeleteSessionResponse, ClientError>> {
        Box::pin(async move {
            self.core
                .delete_session(session_id, mode.is_force())
                .await
                .map_err(map_server_error)
        })
    }

    fn fork_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: ForkSessionRequest,
    ) -> BoxFuture<'a, Result<Session, ClientError>> {
        Box::pin(async move {
            self.core
                .fork_session(session_id, req)
                .await
                .map_err(map_server_error)
        })
    }

    fn session_resources<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionResources, ClientError>> {
        Box::pin(async move {
            self.core
                .session_resources(session_id)
                .await
                .map_err(map_server_error)
        })
    }

    fn expand_skill<'a>(
        &'a self,
        session_id: &'a SessionId,
        name: &'a str,
        req: ExpandSkillRequest,
    ) -> BoxFuture<'a, Result<ExpandSkillResponse, ClientError>> {
        Box::pin(async move {
            self.core
                .expand_skill(session_id, name, req)
                .await
                .map_err(map_server_error)
        })
    }

    fn get_session_permissions<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionPermissionsView, ClientError>> {
        Box::pin(async move {
            self.core
                .get_session_permissions(session_id)
                .await
                .map_err(map_server_error)
        })
    }

    fn update_session_permissions<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: UpdateSessionPermissionsRequest,
    ) -> BoxFuture<'a, Result<SessionPermissionsView, ClientError>> {
        Box::pin(async move {
            self.core
                .update_session_permissions(session_id, req)
                .await
                .map_err(map_server_error)
        })
    }

    fn revoke_session_grant<'a>(
        &'a self,
        session_id: &'a SessionId,
        grant_id: &'a str,
    ) -> BoxFuture<'a, Result<RevokeGrantResponse, ClientError>> {
        Box::pin(async move {
            self.core
                .revoke_session_grant(session_id, grant_id)
                .await
                .map_err(map_server_error)
        })
    }

    fn clear_session_grants<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<RevokeGrantResponse, ClientError>> {
        Box::pin(async move {
            self.core
                .clear_session_grants(session_id)
                .await
                .map_err(map_server_error)
        })
    }

    fn list_items<'a>(
        &'a self,
        session_id: &'a SessionId,
        query: ListItemsQuery,
    ) -> BoxFuture<'a, Result<ListPage<Item>, ClientError>> {
        Box::pin(async move {
            self.core
                .list_items(
                    session_id,
                    ItemQuery {
                        run_id: query.run_id,
                        step_index: query.step_index,
                        order: query.order,
                        cursor: query.cursor,
                        limit: query.limit,
                    },
                )
                .await
                .map_err(map_server_error)
        })
    }

    fn get_session_context<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionContextView, ClientError>> {
        Box::pin(async move {
            self.core
                .get_session_context(session_id)
                .await
                .map_err(map_server_error)
        })
    }

    fn prune_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: PruneSessionRequest,
    ) -> BoxFuture<'a, Result<PruneSessionResponse, ClientError>> {
        Box::pin(async move {
            self.core
                .prune_session(session_id, req)
                .await
                .map_err(map_server_error)
        })
    }

    fn compact_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: CompactSessionRequest,
    ) -> BoxFuture<'a, Result<CompactSessionResponse, ClientError>> {
        Box::pin(async move {
            self.core
                .compact_session(session_id, req)
                .await
                .map_err(map_server_error)
        })
    }

    fn session_tree<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionTreeView, ClientError>> {
        Box::pin(async move {
            self.core
                .session_tree(session_id)
                .await
                .map_err(map_server_error)
        })
    }

    fn session_node<'a>(
        &'a self,
        session_id: &'a SessionId,
        node_id: &'a ItemId,
    ) -> BoxFuture<'a, Result<HistoryNode, ClientError>> {
        Box::pin(async move {
            self.core
                .session_node(session_id, node_id)
                .await
                .map_err(map_server_error)
        })
    }

    fn checkout_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: CheckoutRequest,
    ) -> BoxFuture<'a, Result<CheckoutResponse, ClientError>> {
        Box::pin(async move {
            self.core
                .checkout_session(session_id, req)
                .await
                .map_err(map_server_error)
        })
    }

    fn list_runs<'a>(
        &'a self,
        session_id: &'a SessionId,
        query: ListRunsQuery,
    ) -> BoxFuture<'a, Result<ListPage<Run>, ClientError>> {
        Box::pin(async move {
            self.core
                .list_runs(
                    session_id,
                    RunQuery {
                        order: query.order,
                        cursor: query.cursor,
                        limit: query.limit,
                    },
                )
                .await
                .map_err(map_server_error)
        })
    }

    fn start_run<'a>(
        &'a self,
        session_id: &'a SessionId,
        req: StartRunRequest,
        idempotency_key: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Run, ClientError>> {
        Box::pin(async move {
            self.core
                .start_run(session_id, req, idempotency_key)
                .await
                .map_err(map_server_error)
        })
    }

    fn get_run<'a>(
        &'a self,
        session_id: &'a SessionId,
        run_id: &'a RunId,
    ) -> BoxFuture<'a, Result<Run, ClientError>> {
        Box::pin(async move {
            self.core
                .get_run(session_id, run_id)
                .await
                .map_err(map_server_error)
        })
    }

    fn wait_run<'a>(
        &'a self,
        session_id: &'a SessionId,
        run_id: &'a RunId,
        timeout_ms: u64,
    ) -> BoxFuture<'a, Result<Run, ClientError>> {
        Box::pin(async move {
            self.core
                .wait_run(session_id, run_id, timeout_ms)
                .await
                .map_err(map_server_error)
        })
    }

    fn list_steps<'a>(
        &'a self,
        session_id: &'a SessionId,
        query: ListStepsQuery,
    ) -> BoxFuture<'a, Result<ListPage<StepSummary>, ClientError>> {
        Box::pin(async move {
            self.core
                .list_steps(
                    session_id,
                    StepQuery {
                        run_id: query.run_id,
                        order: query.order,
                        cursor: query.cursor,
                        limit: query.limit,
                    },
                )
                .await
                .map_err(map_server_error)
        })
    }

    fn enqueue_input<'a>(
        &'a self,
        session_id: &'a SessionId,
        run_id: &'a RunId,
        req: EnqueueInputRequest,
    ) -> BoxFuture<'a, Result<EnqueueInputResponse, ClientError>> {
        Box::pin(async move {
            self.core
                .enqueue_input(session_id, run_id, req)
                .await
                .map_err(map_server_error)
        })
    }

    fn clear_inputs<'a>(
        &'a self,
        session_id: &'a SessionId,
        run_id: &'a RunId,
    ) -> BoxFuture<'a, Result<ClearInputsResponse, ClientError>> {
        Box::pin(async move {
            self.core
                .clear_inputs(session_id, run_id)
                .await
                .map_err(map_server_error)
        })
    }

    fn cancel_run<'a>(
        &'a self,
        session_id: &'a SessionId,
        run_id: &'a RunId,
    ) -> BoxFuture<'a, Result<Run, ClientError>> {
        Box::pin(async move {
            self.core
                .cancel_run(session_id, run_id)
                .await
                .map_err(map_server_error)
        })
    }

    fn list_approvals(
        &self,
        query: ListApprovalsQuery,
    ) -> BoxFuture<'_, Result<ListPage<ApprovalRequest>, ClientError>> {
        Box::pin(async move {
            self.core
                .list_approvals(
                    query.session_id.as_ref(),
                    query.status,
                    query.cursor.as_deref(),
                    query.limit,
                )
                .await
                .map_err(map_server_error)
        })
    }

    fn get_approval<'a>(
        &'a self,
        approval_id: &'a ApprovalId,
    ) -> BoxFuture<'a, Result<ApprovalRequest, ClientError>> {
        Box::pin(async move {
            self.core
                .get_approval(approval_id)
                .await
                .map_err(map_server_error)
        })
    }

    fn reply_approval<'a>(
        &'a self,
        approval_id: &'a ApprovalId,
        reply: ApprovalReply,
    ) -> BoxFuture<'a, Result<ApprovalRequest, ClientError>> {
        Box::pin(async move {
            self.core
                .reply_approval(approval_id, reply)
                .await
                .map_err(map_server_error)
        })
    }

    fn subscribe_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        last_event_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ClientEventStream, ClientError>> {
        Box::pin(async move {
            let stream = self
                .core
                .subscribe_session(session_id, last_event_id)
                .await
                .map_err(map_server_error)?;
            Ok(Box::pin(stream.map(Ok)) as ClientEventStream)
        })
    }

    fn subscribe_global<'a>(
        &'a self,
        session_ids: &'a [SessionId],
        last_event_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ClientEventStream, ClientError>> {
        Box::pin(async move {
            let stream = self
                .core
                .subscribe_global(session_ids, last_event_id)
                .await
                .map_err(map_server_error)?;
            Ok(Box::pin(stream.map(Ok)) as ClientEventStream)
        })
    }
}
