//! Session lifecycle, history items, compaction, and conversation tree endpoints.

use crate::{
    core::{ListSessionsFilter, ServerCore},
    error::ServerError,
    http::extract::{ApiJson, ApiPath, ApiQuery, OptionalApiJson},
};
use axum::{
    Json,
    body::Body,
    extract::State,
    http::{HeaderValue, StatusCode, header},
    response::Response,
};
use rpi_harness::ItemQuery;
use rpi_protocol::{
    ApiErrorEnvelope, ArchivedFilter, ArtifactId, ArtifactLinesPage, CheckoutRequest,
    CheckoutResponse, CloseSessionRequest, CloseSessionResponse, CompactSessionRequest,
    CompactSessionResponse, CreateSessionRequest, DeleteSessionResponse, ExpandSkillRequest,
    ExpandSkillResponse, ExportFormat, ExportedSession, ForkSessionRequest, GcOptions, GcReport,
    Item, ListPage, OpenSessionRequest, OpenSessionResponse, PruneSessionRequest,
    PruneSessionResponse, RepairReport, RepairTarget, ResolveSessionPrefixResponse,
    RevokeGrantResponse, RunId, Session, SessionContextView, SessionId, SessionKind,
    SessionPermissionsView, SessionResources, SessionScopeFilter, SessionTreeView, SortOrder,
    UpdateSessionPermissionsRequest, UpdateSessionRequest,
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
    /// Optional explicit project fingerprint (`git:<12>` or `dir:<12>`).
    pub project_id: Option<String>,
    /// Optional directory path whose project fingerprint is resolved server-side for project-root aggregation.
    pub project_cwd: Option<String>,
    /// Optional exact working directory filter.
    pub cwd: Option<String>,
    /// Optional session kind filter (`primary` or `subagent`; defaults to `primary` unless `parentSessionId` is set).
    pub kind: Option<SessionKind>,
    /// Optional parent session filter (`ses_*`).
    pub parent_session_id: Option<SessionId>,
    /// Optional substring search query matching ID, title, preview, cwd, or branch.
    pub q: Option<String>,
    /// Archive filter (`false`, `true`, or `all`).
    #[serde(default)]
    pub archived: ArchivedFilter,
    /// Whether to include empty/unmaterialized sessions (defaults to `false`).
    #[serde(default)]
    pub include_empty: bool,
    /// Opaque pagination cursor.
    pub cursor: Option<String>,
    /// Page size limit (1..=200).
    pub limit: Option<usize>,
}

/// Query parameters for `GET /v1/sessions/resolve`.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ResolvePrefixQuery {
    /// Non-empty session ID prefix (with or without `ses_` prefix).
    pub prefix: String,
}

/// Query parameters for `GET /v1/sessions/{sessionId}/artifacts/{artifactId}/lines`.
#[derive(Debug, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ArtifactLinesQuery {
    /// 1-based starting line number (defaults to `1`).
    #[serde(default = "default_artifact_offset")]
    pub offset: usize,
    /// Maximum number of lines to return (defaults to `200`).
    #[serde(default = "default_artifact_limit")]
    pub limit: usize,
}

const fn default_artifact_offset() -> usize {
    1
}

const fn default_artifact_limit() -> usize {
    200
}

/// Query parameters for `GET /v1/sessions/{sessionId}/export`.
#[derive(Debug, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExportSessionQuery {
    /// Export format (`markdown` or `json`; defaults to `markdown`).
    #[serde(default)]
    pub format: ExportFormat,
    /// Whether to redact secrets before exporting (defaults to `true`).
    #[serde(default = "default_redact_true")]
    pub redact: bool,
}

const fn default_redact_true() -> bool {
    true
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
        .await?;
    Ok(Json(page))
}

/// Resolves a short session ID prefix uniquely (`GET /v1/sessions/resolve?prefix=...`).
#[utoipa::path(
    get,
    path = "/v1/sessions/resolve",
    tag = "sessions",
    params(ResolvePrefixQuery),
    responses(
        (status = 200, description = "Uniquely resolved session identifier", body = ResolveSessionPrefixResponse),
        (status = 400, description = "Blank prefix", body = ApiErrorEnvelope),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "No session matches prefix", body = ApiErrorEnvelope),
        (status = 409, description = "Multiple sessions match prefix", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn resolve_session_prefix(
    State(core): State<Arc<ServerCore>>,
    ApiQuery(query): ApiQuery<ResolvePrefixQuery>,
) -> Result<Json<ResolveSessionPrefixResponse>, ServerError> {
    Ok(Json(core.resolve_session_prefix(&query.prefix).await?))
}

/// Runs explicit garbage collection over persisted session storage (`POST /v1/sessions/gc`).
#[utoipa::path(
    post,
    path = "/v1/sessions/gc",
    tag = "sessions",
    request_body = GcOptions,
    responses(
        (status = 200, description = "Garbage collection report", body = GcReport),
        (status = 400, description = "Invalid GC parameters", body = ApiErrorEnvelope),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn gc_sessions(
    State(core): State<Arc<ServerCore>>,
    OptionalApiJson(req): OptionalApiJson<GcOptions>,
) -> Result<Json<GcReport>, ServerError> {
    Ok(Json(core.gc_sessions(req).await?))
}

/// Repairs truncated tails, orphan temp files, and stale `meta.json` sidecars (`POST /v1/sessions/repair`).
#[utoipa::path(
    post,
    path = "/v1/sessions/repair",
    tag = "sessions",
    request_body = RepairTarget,
    responses(
        (status = 200, description = "Session repair report", body = RepairReport),
        (status = 400, description = "Invalid repair target", body = ApiErrorEnvelope),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Target session not found", body = ApiErrorEnvelope),
        (status = 423, description = "Target session is locked by an active owner", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn repair_sessions(
    State(core): State<Arc<ServerCore>>,
    ApiJson(req): ApiJson<RepairTarget>,
) -> Result<Json<RepairReport>, ServerError> {
    Ok(Json(core.repair_sessions(req).await?))
}

/// Exports a persisted session as Markdown or JSON (`GET /v1/sessions/{sessionId}/export`).
#[utoipa::path(
    get,
    path = "/v1/sessions/{sessionId}/export",
    tag = "sessions",
    params(
        ("sessionId" = SessionId, Path, description = "Session identifier (`ses_*`)"),
        ExportSessionQuery
    ),
    responses(
        (status = 200, description = "Exported session document", body = ExportedSession),
        (status = 400, description = "Invalid export parameters or unmaterialized session", body = ApiErrorEnvelope),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Session not found", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn export_session(
    State(core): State<Arc<ServerCore>>,
    ApiPath(session_id): ApiPath<SessionId>,
    ApiQuery(query): ApiQuery<ExportSessionQuery>,
) -> Result<Json<ExportedSession>, ServerError> {
    Ok(Json(
        core.export_session(&session_id, query.format, query.redact)
            .await?,
    ))
}

/// Downloads raw bytes of a session artifact with its exact `Content-Type`
/// (`GET /v1/sessions/{sessionId}/artifacts/{artifactId}`).
#[utoipa::path(
    get,
    path = "/v1/sessions/{sessionId}/artifacts/{artifactId}",
    tag = "sessions",
    params(
        ("sessionId" = SessionId, Path, description = "Session identifier (`ses_*`)"),
        ("artifactId" = ArtifactId, Path, description = "Artifact identifier (`art_*`)")
    ),
    responses(
        (status = 200, description = "Raw artifact bytes with actual Content-Type"),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Session or artifact not found", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn get_artifact_raw(
    State(core): State<Arc<ServerCore>>,
    ApiPath((session_id, artifact_id)): ApiPath<(SessionId, ArtifactId)>,
) -> Result<Response, ServerError> {
    let blob = core.read_artifact_bytes(&session_id, &artifact_id).await?;
    let content_type = HeaderValue::from_str(&blob.media_type)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(
            header::CACHE_CONTROL,
            "private, immutable, max-age=31536000",
        )
        .body(Body::from(blob.bytes))
        .map_err(|err| ServerError::Internal(format!("failed to build artifact response: {err}")))
}

/// Reads 1-based UTF-8 lines of a text or JSON artifact
/// (`GET /v1/sessions/{sessionId}/artifacts/{artifactId}/lines`).
#[utoipa::path(
    get,
    path = "/v1/sessions/{sessionId}/artifacts/{artifactId}/lines",
    tag = "sessions",
    params(
        ("sessionId" = SessionId, Path, description = "Session identifier (`ses_*`)"),
        ("artifactId" = ArtifactId, Path, description = "Artifact identifier (`art_*`)"),
        ArtifactLinesQuery
    ),
    responses(
        (status = 200, description = "Paginated UTF-8 lines of the artifact", body = ArtifactLinesPage),
        (status = 400, description = "Invalid offset/limit", body = ApiErrorEnvelope),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Session or artifact not found", body = ApiErrorEnvelope),
        (status = 422, description = "Artifact is non-text (e.g. image)", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn get_artifact_lines(
    State(core): State<Arc<ServerCore>>,
    ApiPath((session_id, artifact_id)): ApiPath<(SessionId, ArtifactId)>,
    ApiQuery(query): ApiQuery<ArtifactLinesQuery>,
) -> Result<Json<ArtifactLinesPage>, ServerError> {
    Ok(Json(
        core.read_artifact_lines(&session_id, &artifact_id, query.offset, query.limit)
            .await?,
    ))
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

/// Queries the authoritative compiled context view for a loaded or unloaded session
/// (`GET /v1/sessions/{sessionId}/context`).
#[utoipa::path(
    get,
    path = "/v1/sessions/{sessionId}/context",
    tag = "items",
    params(
        ("sessionId" = SessionId, Path, description = "Session identifier (`ses_*`)")
    ),
    responses(
        (status = 200, description = "Compiled model context budget, breakdown, and node dispositions", body = SessionContextView),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Session or referenced artifact not found", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn get_session_context(
    State(core): State<Arc<ServerCore>>,
    ApiPath(session_id): ApiPath<SessionId>,
) -> Result<Json<SessionContextView>, ServerError> {
    Ok(Json(core.get_session_context(&session_id).await?))
}

/// Explicitly prunes historical tool outputs outside the recent protection window while idle
/// (`POST /v1/sessions/{sessionId}/prune`).
#[utoipa::path(
    post,
    path = "/v1/sessions/{sessionId}/prune",
    tag = "items",
    params(
        ("sessionId" = SessionId, Path, description = "Session identifier (`ses_*`)")
    ),
    request_body = PruneSessionRequest,
    responses(
        (status = 200, description = "Historical tool outputs pruned", body = PruneSessionResponse),
        (status = 400, description = "Invalid request or session not loaded", body = ApiErrorEnvelope),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Session not found", body = ApiErrorEnvelope),
        (status = 409, description = "Session is busy", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn prune_session(
    State(core): State<Arc<ServerCore>>,
    ApiPath(session_id): ApiPath<SessionId>,
    OptionalApiJson(req): OptionalApiJson<PruneSessionRequest>,
) -> Result<Json<PruneSessionResponse>, ServerError> {
    Ok(Json(core.prune_session(&session_id, req).await?))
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
        (status = 422, description = "Invalid compaction boundary or context overflow", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn compact_session(
    State(core): State<Arc<ServerCore>>,
    ApiPath(session_id): ApiPath<SessionId>,
    OptionalApiJson(req): OptionalApiJson<CompactSessionRequest>,
) -> Result<Json<CompactSessionResponse>, ServerError> {
    Ok(Json(core.compact_session(&session_id, req).await?))
}

/// Reads the lightweight immutable conversation tree skeleton and active branch head
/// (`GET /v1/sessions/{sessionId}/tree`).
#[utoipa::path(
    get,
    path = "/v1/sessions/{sessionId}/tree",
    tag = "items",
    params(
        ("sessionId" = SessionId, Path, description = "Session identifier (`ses_*`)")
    ),
    responses(
        (status = 200, description = "Lightweight immutable conversation tree skeleton", body = SessionTreeView),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Session not found", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn session_tree(
    State(core): State<Arc<ServerCore>>,
    ApiPath(session_id): ApiPath<SessionId>,
) -> Result<Json<SessionTreeView>, ServerError> {
    Ok(Json(core.session_tree(&session_id).await?))
}

/// Reads one immutable `HistoryNode` by node ID (`GET /v1/sessions/{sessionId}/nodes/{nodeId}`).
#[utoipa::path(
    get,
    path = "/v1/sessions/{sessionId}/nodes/{nodeId}",
    tag = "items",
    params(
        ("sessionId" = SessionId, Path, description = "Session identifier (`ses_*`)"),
        ("nodeId" = rpi_protocol::ItemId, Path, description = "Tree node identifier (`itm_*`)")
    ),
    responses(
        (status = 200, description = "Immutable conversation tree node", body = rpi_protocol::node::HistoryNode),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Session or node not found", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn session_node(
    State(core): State<Arc<ServerCore>>,
    ApiPath((session_id, node_id)): ApiPath<(SessionId, rpi_protocol::ItemId)>,
) -> Result<Json<rpi_protocol::node::HistoryNode>, ServerError> {
    Ok(Json(core.session_node(&session_id, &node_id).await?))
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
