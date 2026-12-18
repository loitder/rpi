//! Session lifecycle, history items, compaction, and conversation tree endpoints.

use crate::{
    core::ServerCore,
    error::ServerError,
    http::extract::{ApiJson, ApiPath, ApiQuery, OptionalApiJson},
};
use axum::{Json, extract::State, http::StatusCode};
use rpi_harness::ItemQuery;
use rpi_protocol::{
    ApiErrorEnvelope, ArchivedFilter, CheckoutRequest, CheckoutResponse, CloseSessionRequest,
    CloseSessionResponse, CompactSessionRequest, CompactSessionResponse, CreateSessionRequest,
    DeleteSessionResponse, ExpandSkillRequest, ExpandSkillResponse, ForkSessionRequest, Item,
    ListPage, OpenSessionRequest, OpenSessionResponse, RevokeGrantResponse, RunId, Session,
    SessionId, SessionPermissionsView, SessionResources, SessionScopeFilter, SessionTreeView,
    SortOrder, UpdateSessionPermissionsRequest, UpdateSessionRequest,
};
use serde::Deserialize;
use std::sync::Arc;
use utoipa::IntoParams;

/// Query parameters for `GET /v1/sessions`.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ListSessionsQuery {
    /// Scope filter (`all`, `loaded`, or `persisted`).
    #[serde(default)]
    pub scope: SessionScopeFilter,
    /// Optional working directory filter.
    pub cwd: Option<String>,
    /// Archive filter (`false`, `true`, or `all`).
    #[serde(default)]
    pub archived: ArchivedFilter,
    /// Opaque pagination cursor.
    pub cursor: Option<String>,
    /// Page size limit (1..=200).
    pub limit: Option<usize>,
}

/// Query parameters for `DELETE /v1/sessions/{sessionId}`.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DeleteSessionQuery {
    /// Whether to force cancellation and closure if a run is currently active (defaults to `false`).
    #[serde(default)]
    pub force: bool,
}

/// Query parameters for `GET /v1/sessions/{sessionId}/items`.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ListItemsQuery {
    /// Optional run filter (`run_*`).
    pub run_id: Option<RunId>,
    /// Optional 1-based step index filter.
    pub step_index: Option<usize>,
    /// Sort direction (`asc` or `desc`).
    #[serde(default)]
    pub order: SortOrder,
    /// Opaque pagination cursor (`itm_*`).
    pub cursor: Option<String>,
    /// Page size limit (1..=200).
    pub limit: Option<usize>,
}

/// Query parameters for `GET /v1/sessions/{sessionId}/tree`.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TreeQuery {
    /// Whether to include full `Item` payloads on each node (defaults to `false`).
    #[serde(default)]
    pub include_items: bool,
}

/// Paginated list of loaded and/or persisted sessions (`GET /v1/sessions`).
#[utoipa::path(
    get,
    path = "/v1/sessions",
    tag = "sessions",
    params(ListSessionsQuery),
    responses(
        (status = 200, description = "Paginated session list", body = ListPage<Session>),
        (status = 400, description = "Invalid query parameter", body = ApiErrorEnvelope),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 422, description = "Invalid pagination cursor", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn list_sessions(
    State(core): State<Arc<ServerCore>>,
    ApiQuery(query): ApiQuery<ListSessionsQuery>,
) -> Result<Json<ListPage<Session>>, ServerError> {
    let page = core
        .list_sessions(
            query.scope,
            query.cwd,
            query.archived,
            query.cursor.as_deref(),
            query.limit,
        )
        .await?;
    Ok(Json(page))
}

/// Creates and loads a new session (`POST /v1/sessions`).
#[utoipa::path(
    post,
    path = "/v1/sessions",
    tag = "sessions",
    request_body = CreateSessionRequest,
    responses(
        (status = 201, description = "Session created and loaded", body = Session),
        (status = 400, description = "Invalid request parameters", body = ApiErrorEnvelope),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 403, description = "Workspace root or policy ceiling violated", body = ApiErrorEnvelope),
        (status = 404, description = "Requested model profile not found", body = ApiErrorEnvelope),
        (status = 503, description = "Server is shutting down", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn create_session(
    State(core): State<Arc<ServerCore>>,
    OptionalApiJson(req): OptionalApiJson<CreateSessionRequest>,
) -> Result<(StatusCode, Json<Session>), ServerError> {
    let session = core.create_session(req).await?;
    Ok((StatusCode::CREATED, Json(session)))
}

/// Reads a session snapshot without forcing unloaded sessions to load (`GET /v1/sessions/{sessionId}`).
#[utoipa::path(
    get,
    path = "/v1/sessions/{sessionId}",
    tag = "sessions",
    params(
        ("sessionId" = SessionId, Path, description = "Session identifier (`ses_*`)")
    ),
    responses(
        (status = 200, description = "Authoritative session snapshot", body = Session),
        (status = 400, description = "Invalid session identifier", body = ApiErrorEnvelope),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Session not found", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn get_session(
    State(core): State<Arc<ServerCore>>,
    ApiPath(session_id): ApiPath<SessionId>,
) -> Result<Json<Session>, ServerError> {
    Ok(Json(core.get_session(&session_id).await?))
}

/// Partially updates session title, metadata, archive state, or idle-only model / options (`PATCH /v1/sessions/{sessionId}`).
#[utoipa::path(
    patch,
    path = "/v1/sessions/{sessionId}",
    tag = "sessions",
    params(
        ("sessionId" = SessionId, Path, description = "Session identifier (`ses_*`)")
    ),
    request_body = UpdateSessionRequest,
    responses(
        (status = 200, description = "Updated session snapshot", body = Session),
        (status = 400, description = "Invalid request or session not loaded when switching model/options", body = ApiErrorEnvelope),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Session or model not found", body = ApiErrorEnvelope),
        (status = 409, description = "Session is busy while patching model or options", body = ApiErrorEnvelope),
        (status = 423, description = "Session JSONL log is locked by another owner", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn update_session(
    State(core): State<Arc<ServerCore>>,
    ApiPath(session_id): ApiPath<SessionId>,
    ApiJson(req): ApiJson<UpdateSessionRequest>,
) -> Result<Json<Session>, ServerError> {
    Ok(Json(core.update_session(&session_id, req).await?))
}

/// Permanently deletes a persisted or loaded session (`DELETE /v1/sessions/{sessionId}`).
#[utoipa::path(
    delete,
    path = "/v1/sessions/{sessionId}",
    tag = "sessions",
    params(
        ("sessionId" = SessionId, Path, description = "Session identifier (`ses_*`)"),
        DeleteSessionQuery
    ),
    responses(
        (status = 200, description = "Session permanently deleted", body = DeleteSessionResponse),
        (status = 400, description = "Invalid query parameter", body = ApiErrorEnvelope),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Session not found", body = ApiErrorEnvelope),
        (status = 409, description = "Session is busy and force=false", body = ApiErrorEnvelope),
        (status = 423, description = "Session JSONL log is locked by another owner", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn delete_session(
    State(core): State<Arc<ServerCore>>,
    ApiPath(session_id): ApiPath<SessionId>,
    ApiQuery(query): ApiQuery<DeleteSessionQuery>,
) -> Result<Json<DeleteSessionResponse>, ServerError> {
    Ok(Json(core.delete_session(&session_id, query.force).await?))
}

/// Loads or recovers a persisted session into memory (`POST /v1/sessions/{sessionId}/open`).
#[utoipa::path(
    post,
    path = "/v1/sessions/{sessionId}/open",
    tag = "sessions",
    params(
        ("sessionId" = SessionId, Path, description = "Session identifier (`ses_*`)")
    ),
    request_body = OpenSessionRequest,
    responses(
        (status = 200, description = "Loaded session snapshot with optional recovery summary", body = OpenSessionResponse),
        (status = 400, description = "Invalid request parameters", body = ApiErrorEnvelope),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 403, description = "Session workspace outside allowed roots", body = ApiErrorEnvelope),
        (status = 404, description = "Session or model not found", body = ApiErrorEnvelope),
        (status = 423, description = "Session JSONL log is locked by another owner", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn open_session(
    State(core): State<Arc<ServerCore>>,
    ApiPath(session_id): ApiPath<SessionId>,
    OptionalApiJson(req): OptionalApiJson<OpenSessionRequest>,
) -> Result<Json<OpenSessionResponse>, ServerError> {
    Ok(Json(core.open_session(&session_id, req).await?))
}

/// Closes and unloads a session, releasing its exclusive JSONL write lock (`POST /v1/sessions/{sessionId}/close`).
#[utoipa::path(
    post,
    path = "/v1/sessions/{sessionId}/close",
    tag = "sessions",
    params(
        ("sessionId" = SessionId, Path, description = "Session identifier (`ses_*`)")
    ),
    request_body = CloseSessionRequest,
    responses(
        (status = 200, description = "Session closed and unloaded", body = CloseSessionResponse),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Session not found", body = ApiErrorEnvelope),
        (status = 409, description = "Session is busy and `force` was false", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn close_session(
    State(core): State<Arc<ServerCore>>,
    ApiPath(session_id): ApiPath<SessionId>,
    OptionalApiJson(req): OptionalApiJson<CloseSessionRequest>,
) -> Result<Json<CloseSessionResponse>, ServerError> {
    Ok(Json(core.close_session(&session_id, req).await?))
}

/// Forks an independent child session from an optional item boundary (`POST /v1/sessions/{sessionId}/fork`).
#[utoipa::path(
    post,
    path = "/v1/sessions/{sessionId}/fork",
    tag = "sessions",
    params(
        ("sessionId" = SessionId, Path, description = "Source session identifier (`ses_*`)")
    ),
    request_body = ForkSessionRequest,
    responses(
        (status = 201, description = "Forked child session created", body = Session),
        (status = 400, description = "Invalid fork request", body = ApiErrorEnvelope),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Session or item not found", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn fork_session(
    State(core): State<Arc<ServerCore>>,
    ApiPath(session_id): ApiPath<SessionId>,
    OptionalApiJson(req): OptionalApiJson<ForkSessionRequest>,
) -> Result<(StatusCode, Json<Session>), ServerError> {
    let forked = core.fork_session(&session_id, req).await?;
    Ok((StatusCode::CREATED, Json(forked)))
}

/// Queries loaded `AGENTS.md` instructions, skills, and tool declarations (`GET /v1/sessions/{sessionId}/resources`).
#[utoipa::path(
    get,
    path = "/v1/sessions/{sessionId}/resources",
    tag = "sessions",
    params(
        ("sessionId" = SessionId, Path, description = "Session identifier (`ses_*`)")
    ),
    responses(
        (status = 200, description = "Session workspace resources and tools", body = SessionResources),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Session not found", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn session_resources(
    State(core): State<Arc<ServerCore>>,
    ApiPath(session_id): ApiPath<SessionId>,
) -> Result<Json<SessionResources>, ServerError> {
    Ok(Json(core.session_resources(&session_id).await?))
}

/// Expands a workspace skill by name (`POST /v1/sessions/{sessionId}/skills/{name}/expand`).
#[utoipa::path(
    post,
    path = "/v1/sessions/{sessionId}/skills/{name}/expand",
    tag = "sessions",
    params(
        ("sessionId" = SessionId, Path, description = "Session identifier (`ses_*`)"),
        ("name" = String, Path, description = "Skill name")
    ),
    request_body = ExpandSkillRequest,
    responses(
        (status = 200, description = "Expanded skill instructions", body = ExpandSkillResponse),
        (status = 400, description = "Invalid request", body = ApiErrorEnvelope),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Session or skill not found", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn expand_skill(
    State(core): State<Arc<ServerCore>>,
    ApiPath((session_id, name)): ApiPath<(SessionId, String)>,
    OptionalApiJson(req): OptionalApiJson<ExpandSkillRequest>,
) -> Result<Json<ExpandSkillResponse>, ServerError> {
    Ok(Json(core.expand_skill(&session_id, &name, req).await?))
}

/// Lists paginated active-path items without forcing unloaded sessions to load (`GET /v1/sessions/{sessionId}/items`).
#[utoipa::path(
    get,
    path = "/v1/sessions/{sessionId}/items",
    tag = "items",
    params(
        ("sessionId" = SessionId, Path, description = "Session identifier (`ses_*`)"),
        ListItemsQuery
    ),
    responses(
        (status = 200, description = "Paginated active-path items", body = ListPage<Item>),
        (status = 400, description = "Invalid query parameter", body = ApiErrorEnvelope),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Session not found", body = ApiErrorEnvelope),
        (status = 422, description = "Invalid pagination cursor", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn list_items(
    State(core): State<Arc<ServerCore>>,
    ApiPath(session_id): ApiPath<SessionId>,
    ApiQuery(query): ApiQuery<ListItemsQuery>,
) -> Result<Json<ListPage<Item>>, ServerError> {
    let page = core
        .list_items(
            &session_id,
            ItemQuery {
                run_id: query.run_id,
                step_index: query.step_index,
                order: query.order,
                cursor: query.cursor,
                limit: query.limit,
            },
        )
        .await?;
    Ok(Json(page))
}

/// Compacts active context while preserving full original history (`POST /v1/sessions/{sessionId}/compact`).
#[utoipa::path(
    post,
    path = "/v1/sessions/{sessionId}/compact",
    tag = "items",
    params(
        ("sessionId" = SessionId, Path, description = "Session identifier (`ses_*`)")
    ),
    request_body = CompactSessionRequest,
    responses(
        (status = 200, description = "Compaction record committed", body = CompactSessionResponse),
        (status = 400, description = "Invalid request or session not loaded", body = ApiErrorEnvelope),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Session or item not found", body = ApiErrorEnvelope),
        (status = 409, description = "Session is busy", body = ApiErrorEnvelope),
        (status = 422, description = "Invalid compaction boundary", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn compact_session(
    State(core): State<Arc<ServerCore>>,
    ApiPath(session_id): ApiPath<SessionId>,
    OptionalApiJson(req): OptionalApiJson<CompactSessionRequest>,
) -> Result<Json<CompactSessionResponse>, ServerError> {
    Ok(Json(core.compact_session(&session_id, req).await?))
}

/// Reads the immutable conversation tree and active branch head (`GET /v1/sessions/{sessionId}/tree`).
#[utoipa::path(
    get,
    path = "/v1/sessions/{sessionId}/tree",
    tag = "items",
    params(
        ("sessionId" = SessionId, Path, description = "Session identifier (`ses_*`)"),
        TreeQuery
    ),
    responses(
        (status = 200, description = "Immutable conversation tree view", body = SessionTreeView),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Session not found", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn session_tree(
    State(core): State<Arc<ServerCore>>,
    ApiPath(session_id): ApiPath<SessionId>,
    ApiQuery(query): ApiQuery<TreeQuery>,
) -> Result<Json<SessionTreeView>, ServerError> {
    Ok(Json(
        core.session_tree(&session_id, query.include_items).await?,
    ))
}

/// Checks out an alternate branch head in place while idle (`POST /v1/sessions/{sessionId}/checkout`).
#[utoipa::path(
    post,
    path = "/v1/sessions/{sessionId}/checkout",
    tag = "items",
    params(
        ("sessionId" = SessionId, Path, description = "Session identifier (`ses_*`)")
    ),
    request_body = CheckoutRequest,
    responses(
        (status = 200, description = "Active branch head updated", body = CheckoutResponse),
        (status = 400, description = "Invalid request or session not loaded", body = ApiErrorEnvelope),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Session or target item not found", body = ApiErrorEnvelope),
        (status = 409, description = "Session is busy", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn checkout_session(
    State(core): State<Arc<ServerCore>>,
    ApiPath(session_id): ApiPath<SessionId>,
    ApiJson(req): ApiJson<CheckoutRequest>,
) -> Result<Json<CheckoutResponse>, ServerError> {
    Ok(Json(core.checkout_session(&session_id, req).await?))
}

/// Inspects live session permissions, effective rules, grants, and recent decisions
/// (`GET /v1/sessions/{sessionId}/permissions`).
#[utoipa::path(
    get,
    path = "/v1/sessions/{sessionId}/permissions",
    tag = "sessions",
    params(
        ("sessionId" = SessionId, Path, description = "Session identifier (`ses_*`)")
    ),
    responses(
        (status = 200, description = "Live session permissions introspection view", body = SessionPermissionsView),
        (status = 400, description = "Invalid request or session not loaded", body = ApiErrorEnvelope),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Session not found", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn get_session_permissions(
    State(core): State<Arc<ServerCore>>,
    ApiPath(session_id): ApiPath<SessionId>,
) -> Result<Json<SessionPermissionsView>, ServerError> {
    Ok(Json(core.get_session_permissions(&session_id).await?))
}

/// Hot-switches a loaded session's permission mode while enforcing policy ceiling and Managed locks
/// (`PATCH /v1/sessions/{sessionId}/permissions`).
#[utoipa::path(
    patch,
    path = "/v1/sessions/{sessionId}/permissions",
    tag = "sessions",
    params(
        ("sessionId" = SessionId, Path, description = "Session identifier (`ses_*`)")
    ),
    request_body = UpdateSessionPermissionsRequest,
    responses(
        (status = 200, description = "Updated session permissions view", body = SessionPermissionsView),
        (status = 400, description = "Invalid request or session not loaded", body = ApiErrorEnvelope),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 403, description = "Requested mode exceeds policy ceiling or Managed lock", body = ApiErrorEnvelope),
        (status = 404, description = "Session not found", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn update_session_permissions(
    State(core): State<Arc<ServerCore>>,
    ApiPath(session_id): ApiPath<SessionId>,
    ApiJson(req): ApiJson<UpdateSessionPermissionsRequest>,
) -> Result<Json<SessionPermissionsView>, ServerError> {
    Ok(Json(
        core.update_session_permissions(&session_id, req).await?,
    ))
}

/// Clears all live session-scoped approval grants (`DELETE /v1/sessions/{sessionId}/permissions/grants`).
#[utoipa::path(
    delete,
    path = "/v1/sessions/{sessionId}/permissions/grants",
    tag = "sessions",
    params(
        ("sessionId" = SessionId, Path, description = "Session identifier (`ses_*`)")
    ),
    responses(
        (status = 200, description = "All live session grants cleared", body = RevokeGrantResponse),
        (status = 400, description = "Invalid request or session not loaded", body = ApiErrorEnvelope),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Session not found", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn clear_session_grants(
    State(core): State<Arc<ServerCore>>,
    ApiPath(session_id): ApiPath<SessionId>,
) -> Result<Json<RevokeGrantResponse>, ServerError> {
    Ok(Json(core.clear_session_grants(&session_id).await?))
}

/// Revokes a single live session-scoped approval grant (`DELETE /v1/sessions/{sessionId}/permissions/grants/{grantId}`).
#[utoipa::path(
    delete,
    path = "/v1/sessions/{sessionId}/permissions/grants/{grantId}",
    tag = "sessions",
    params(
        ("sessionId" = SessionId, Path, description = "Session identifier (`ses_*`)"),
        ("grantId" = String, Path, description = "Live session grant identifier (`grt_*` or rule ID)")
    ),
    responses(
        (status = 200, description = "Grant revocation result", body = RevokeGrantResponse),
        (status = 400, description = "Invalid request or session not loaded", body = ApiErrorEnvelope),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Session not found", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn revoke_session_grant(
    State(core): State<Arc<ServerCore>>,
    ApiPath((session_id, grant_id)): ApiPath<(SessionId, String)>,
) -> Result<Json<RevokeGrantResponse>, ServerError> {
    Ok(Json(
        core.revoke_session_grant(&session_id, &grant_id).await?,
    ))
}
