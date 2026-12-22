//! Run submission, long-polling wait, step inspection, mid-run input injection, and cancellation endpoints.

use crate::{
    core::ServerCore,
    error::ServerError,
    http::extract::{ApiJson, ApiPath, ApiQuery},
};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use rpi_harness::RunQuery;
use rpi_protocol::{
    ApiErrorEnvelope, ClearInputsResponse, EnqueueInputRequest, EnqueueInputResponse, ListPage,
    Run, RunId, SessionId, SortOrder, StartRunRequest, StepSummary,
};
use serde::Deserialize;
use std::sync::Arc;
use utoipa::IntoParams;

const DEFAULT_WAIT_TIMEOUT_MS: u64 = 30_000;

/// Query parameters for `GET /v1/sessions/{sessionId}/runs`.
#[derive(Debug, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ListRunsQuery {
    /// Sort direction (`desc` by default, newest first).
    #[serde(default = "default_desc")]
    pub order: SortOrder,
    /// Opaque pagination cursor (`run_*`).
    pub cursor: Option<String>,
    /// Page size limit (1..=200).
    pub limit: Option<usize>,
}

fn default_desc() -> SortOrder {
    SortOrder::Desc
}

/// Query parameters for `GET /v1/sessions/{sessionId}/runs/{runId}/wait`.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WaitRunQuery {
    /// Maximum wait duration in milliseconds (defaults to `30000`).
    pub timeout_ms: Option<u64>,
}

fn default_steps_order() -> SortOrder {
    SortOrder::Asc
}

/// Query parameters for `GET /v1/sessions/{sessionId}/steps`.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ListStepsQuery {
    /// Optional run filter (`run_*`).
    pub run_id: Option<RunId>,
    /// Sort order (`asc` by default, oldest first).
    #[serde(default = "default_steps_order")]
    pub order: SortOrder,
    /// Opaque pagination cursor (`<runId>:<stepIndex>`).
    pub cursor: Option<String>,
    /// Page size limit (1..=200).
    pub limit: Option<usize>,
}

/// Lists historical and active runs for a session (`GET /v1/sessions/{sessionId}/runs`).
#[utoipa::path(
    get,
    path = "/v1/sessions/{sessionId}/runs",
    tag = "runs",
    params(
        ("sessionId" = SessionId, Path, description = "Session identifier (`ses_*`)"),
        ListRunsQuery
    ),
    responses(
        (status = 200, description = "Paginated runs", body = ListPage<Run>),
        (status = 400, description = "Invalid query parameter", body = ApiErrorEnvelope),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Session not found", body = ApiErrorEnvelope),
        (status = 422, description = "Invalid pagination cursor", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn list_runs(
    State(core): State<Arc<ServerCore>>,
    ApiPath(session_id): ApiPath<SessionId>,
    ApiQuery(query): ApiQuery<ListRunsQuery>,
) -> Result<Json<ListPage<Run>>, ServerError> {
    let page = core
        .list_runs(
            &session_id,
            RunQuery {
                order: query.order,
                cursor: query.cursor,
                limit: query.limit,
            },
        )
        .await?;
    Ok(Json(page))
}

/// Starts a new run while the session is idle (`POST /v1/sessions/{sessionId}/runs`).
#[utoipa::path(
    post,
    path = "/v1/sessions/{sessionId}/runs",
    tag = "runs",
    params(
        ("sessionId" = SessionId, Path, description = "Session identifier (`ses_*`)"),
        ("Idempotency-Key" = Option<String>, Header, description = "Optional client idempotency key for safe retries")
    ),
    request_body = StartRunRequest,
    responses(
        (status = 201, description = "Run accepted and started", body = Run),
        (status = 400, description = "Blank input or invalid request", body = ApiErrorEnvelope),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Session not found", body = ApiErrorEnvelope),
        (status = 409, description = "Session busy or idempotency key conflict", body = ApiErrorEnvelope),
        (status = 503, description = "Server is shutting down", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn start_run(
    State(core): State<Arc<ServerCore>>,
    ApiPath(session_id): ApiPath<SessionId>,
    headers: HeaderMap,
    ApiJson(req): ApiJson<StartRunRequest>,
) -> Result<(StatusCode, Json<Run>), ServerError> {
    let idempotency_key = match headers.get("idempotency-key") {
        Some(value) => Some(value.to_str().map_err(|_| {
            ServerError::invalid_param(
                Some("Idempotency-Key"),
                "Idempotency-Key header must be valid ASCII",
            )
        })?),
        None => None,
    };
    let run = core.start_run(&session_id, req, idempotency_key).await?;
    Ok((StatusCode::CREATED, Json(run)))
}

/// Queries the authoritative snapshot of a single run (`GET /v1/sessions/{sessionId}/runs/{runId}`).
#[utoipa::path(
    get,
    path = "/v1/sessions/{sessionId}/runs/{runId}",
    tag = "runs",
    params(
        ("sessionId" = SessionId, Path, description = "Session identifier (`ses_*`)"),
        ("runId" = RunId, Path, description = "Run identifier (`run_*`)")
    ),
    responses(
        (status = 200, description = "Run snapshot", body = Run),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Session or run not found", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn get_run(
    State(core): State<Arc<ServerCore>>,
    ApiPath((session_id, run_id)): ApiPath<(SessionId, RunId)>,
) -> Result<Json<Run>, ServerError> {
    Ok(Json(core.get_run(&session_id, &run_id).await?))
}

/// Long-polls until `runId` reaches a terminal state; timeout (`408`) never cancels the run (`GET /runs/{runId}/wait`).
#[utoipa::path(
    get,
    path = "/v1/sessions/{sessionId}/runs/{runId}/wait",
    tag = "runs",
    params(
        ("sessionId" = SessionId, Path, description = "Session identifier (`ses_*`)"),
        ("runId" = RunId, Path, description = "Run identifier (`run_*`)"),
        WaitRunQuery
    ),
    responses(
        (status = 200, description = "Run reached a terminal state", body = Run),
        (status = 400, description = "Invalid timeoutMs parameter", body = ApiErrorEnvelope),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Session or run not found", body = ApiErrorEnvelope),
        (status = 408, description = "Wait timed out without cancelling the run", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn wait_run(
    State(core): State<Arc<ServerCore>>,
    ApiPath((session_id, run_id)): ApiPath<(SessionId, RunId)>,
    ApiQuery(query): ApiQuery<WaitRunQuery>,
) -> Result<Json<Run>, ServerError> {
    let timeout_ms = query.timeout_ms.unwrap_or(DEFAULT_WAIT_TIMEOUT_MS);
    Ok(Json(core.wait_run(&session_id, &run_id, timeout_ms).await?))
}

/// Lists paginated per-step summaries, timing, and context telemetry across a session or
/// filtered to a single run (`GET /v1/sessions/{sessionId}/steps`).
#[utoipa::path(
    get,
    path = "/v1/sessions/{sessionId}/steps",
    tag = "runs",
    params(
        ("sessionId" = SessionId, Path, description = "Session identifier (`ses_*`)"),
        ListStepsQuery
    ),
    responses(
        (status = 200, description = "Paginated step summaries", body = ListPage<StepSummary>),
        (status = 400, description = "Invalid query parameter", body = ApiErrorEnvelope),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Session or filtered run not found", body = ApiErrorEnvelope),
        (status = 422, description = "Invalid pagination cursor", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn list_steps(
    State(core): State<Arc<ServerCore>>,
    ApiPath(session_id): ApiPath<SessionId>,
    ApiQuery(query): ApiQuery<ListStepsQuery>,
) -> Result<Json<ListPage<StepSummary>>, ServerError> {
    Ok(Json(
        core.list_steps(
            &session_id,
            rpi_harness::StepQuery {
                run_id: query.run_id,
                order: query.order,
                cursor: query.cursor,
                limit: query.limit,
            },
        )
        .await?,
    ))
}

/// Injects `steer` or `follow_up` input into an active run at the next safe step boundary (`POST /runs/{runId}/inputs`).
#[utoipa::path(
    post,
    path = "/v1/sessions/{sessionId}/runs/{runId}/inputs",
    tag = "runs",
    params(
        ("sessionId" = SessionId, Path, description = "Session identifier (`ses_*`)"),
        ("runId" = RunId, Path, description = "Active run identifier (`run_*`)")
    ),
    request_body = EnqueueInputRequest,
    responses(
        (status = 202, description = "Input queued for active run", body = EnqueueInputResponse),
        (status = 400, description = "Blank input or invalid delivery mode", body = ApiErrorEnvelope),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Session or run not found", body = ApiErrorEnvelope),
        (status = 409, description = "Run is no longer the active run (`stale_run`)", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn enqueue_input(
    State(core): State<Arc<ServerCore>>,
    ApiPath((session_id, run_id)): ApiPath<(SessionId, RunId)>,
    ApiJson(req): ApiJson<EnqueueInputRequest>,
) -> Result<(StatusCode, Json<EnqueueInputResponse>), ServerError> {
    let resp = core.enqueue_input(&session_id, &run_id, req).await?;
    Ok((StatusCode::ACCEPTED, Json(resp)))
}

/// Clears unconsumed queued inputs for an active run (`DELETE /runs/{runId}/inputs`).
#[utoipa::path(
    delete,
    path = "/v1/sessions/{sessionId}/runs/{runId}/inputs",
    tag = "runs",
    params(
        ("sessionId" = SessionId, Path, description = "Session identifier (`ses_*`)"),
        ("runId" = RunId, Path, description = "Active run identifier (`run_*`)")
    ),
    responses(
        (status = 200, description = "Queued inputs cleared", body = ClearInputsResponse),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Session or run not found", body = ApiErrorEnvelope),
        (status = 409, description = "Run is no longer the active run (`stale_run`)", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn clear_inputs(
    State(core): State<Arc<ServerCore>>,
    ApiPath((session_id, run_id)): ApiPath<(SessionId, RunId)>,
) -> Result<Json<ClearInputsResponse>, ServerError> {
    Ok(Json(core.clear_inputs(&session_id, &run_id).await?))
}

/// Requests cooperative cancellation of an active run (`POST /runs/{runId}/cancel`).
#[utoipa::path(
    post,
    path = "/v1/sessions/{sessionId}/runs/{runId}/cancel",
    tag = "runs",
    params(
        ("sessionId" = SessionId, Path, description = "Session identifier (`ses_*`)"),
        ("runId" = RunId, Path, description = "Active run identifier (`run_*`)")
    ),
    responses(
        (status = 202, description = "Cancellation requested", body = Run),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Session or run not found", body = ApiErrorEnvelope),
        (status = 409, description = "Run is no longer the active run (`stale_run`)", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn cancel_run(
    State(core): State<Arc<ServerCore>>,
    ApiPath((session_id, run_id)): ApiPath<(SessionId, RunId)>,
) -> Result<(StatusCode, Json<Run>), ServerError> {
    let run = core.cancel_run(&session_id, &run_id).await?;
    Ok((StatusCode::ACCEPTED, Json(run)))
}
