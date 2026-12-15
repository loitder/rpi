//! Flat permission approval endpoints (`/v1/approvals`).

use crate::{
    core::ServerCore,
    error::ServerError,
    http::extract::{ApiJson, ApiPath, ApiQuery},
};
use axum::{Json, extract::State};
use rpi_protocol::{
    ApiErrorEnvelope, ApprovalId, ApprovalReply, ApprovalRequest, ApprovalStatusFilter, ListPage,
    SessionId,
};
use serde::Deserialize;
use std::sync::Arc;
use utoipa::IntoParams;

/// Query parameters for `GET /v1/approvals`.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ListApprovalsQuery {
    /// Optional session filter (`ses_*`).
    pub session_id: Option<SessionId>,
    /// Status filter (`pending` or `all`; defaults to `pending`).
    #[serde(default)]
    pub status: ApprovalStatusFilter,
    /// Opaque pagination cursor (`apr_*`).
    pub cursor: Option<String>,
    /// Page size limit (1..=200).
    pub limit: Option<usize>,
}

/// Paginated list of pending or resolved approval requests (`GET /v1/approvals`).
#[utoipa::path(
    get,
    path = "/v1/approvals",
    tag = "approvals",
    params(ListApprovalsQuery),
    responses(
        (status = 200, description = "Paginated approval requests", body = ListPage<ApprovalRequest>),
        (status = 400, description = "Invalid query parameter", body = ApiErrorEnvelope),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Filtered session not found", body = ApiErrorEnvelope),
        (status = 422, description = "Invalid pagination cursor", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn list_approvals(
    State(core): State<Arc<ServerCore>>,
    ApiQuery(query): ApiQuery<ListApprovalsQuery>,
) -> Result<Json<ListPage<ApprovalRequest>>, ServerError> {
    let page = core
        .list_approvals(
            query.session_id.as_ref(),
            query.status,
            query.cursor.as_deref(),
            query.limit,
        )
        .await?;
    Ok(Json(page))
}

/// Queries a single approval request by ID (`GET /v1/approvals/{approvalId}`).
#[utoipa::path(
    get,
    path = "/v1/approvals/{approvalId}",
    tag = "approvals",
    params(
        ("approvalId" = ApprovalId, Path, description = "Approval request identifier (`apr_*`)")
    ),
    responses(
        (status = 200, description = "Approval request details", body = ApprovalRequest),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Approval request not found", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn get_approval(
    State(core): State<Arc<ServerCore>>,
    ApiPath(approval_id): ApiPath<ApprovalId>,
) -> Result<Json<ApprovalRequest>, ServerError> {
    Ok(Json(core.get_approval(&approval_id).await?))
}

/// Submits a client approval decision (`POST /v1/approvals/{approvalId}/reply`).
#[utoipa::path(
    post,
    path = "/v1/approvals/{approvalId}/reply",
    tag = "approvals",
    params(
        ("approvalId" = ApprovalId, Path, description = "Approval request identifier (`apr_*`)")
    ),
    request_body = ApprovalReply,
    responses(
        (status = 200, description = "Approval resolved (or idempotent repeat of same decision)", body = ApprovalRequest),
        (status = 400, description = "Malformed request body", body = ApiErrorEnvelope),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Approval request not found", body = ApiErrorEnvelope),
        (status = 409, description = "Conflicting decision already recorded", body = ApiErrorEnvelope),
        (status = 422, description = "Decision not permitted for this approval request", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn reply_approval(
    State(core): State<Arc<ServerCore>>,
    ApiPath(approval_id): ApiPath<ApprovalId>,
    ApiJson(reply): ApiJson<ApprovalReply>,
) -> Result<Json<ApprovalRequest>, ServerError> {
    Ok(Json(core.reply_approval(&approval_id, reply).await?))
}
