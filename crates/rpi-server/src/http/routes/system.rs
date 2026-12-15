//! System probe, metadata, sanitized configuration, OpenAPI spec, and model discovery endpoints.

use crate::{
    core::ServerCore,
    error::ServerError,
    http::{extract::ApiQuery, openapi::openapi_doc},
};
use axum::{Json, extract::State};
use rpi_protocol::{
    ApiErrorEnvelope, HealthResponse, ListPage, ModelInfo, PublicConfig, ReadyResponse, ServerInfo,
};
use serde::Deserialize;
use std::sync::Arc;
use utoipa::IntoParams;

/// Query parameters for `GET /v1/models`.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ListModelsQuery {
    /// Opaque pagination cursor from a previous response.
    pub cursor: Option<String>,
    /// Maximum number of model profiles to return (1..=200).
    pub limit: Option<usize>,
}

/// Process liveness probe (`GET /healthz`).
#[utoipa::path(
    get,
    path = "/healthz",
    tag = "system",
    responses(
        (status = 200, description = "Process is alive", body = HealthResponse)
    )
)]
pub(crate) async fn healthz(State(core): State<Arc<ServerCore>>) -> Json<HealthResponse> {
    Json(core.health())
}

/// Readiness probe (`GET /readyz`), returning `503` while shutting down.
#[utoipa::path(
    get,
    path = "/readyz",
    tag = "system",
    responses(
        (status = 200, description = "Server is ready to accept traffic", body = ReadyResponse),
        (status = 503, description = "Server is shutting down", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn readyz(
    State(core): State<Arc<ServerCore>>,
) -> Result<Json<ReadyResponse>, ServerError> {
    Ok(Json(core.ready()?))
}

/// Live OpenAPI 3.1 contract document (`GET /openapi.json`).
#[utoipa::path(
    get,
    path = "/openapi.json",
    tag = "system",
    responses(
        (status = 200, description = "OpenAPI 3.1 JSON specification", content_type = "application/json")
    )
)]
pub(crate) async fn openapi_json() -> Json<utoipa::openapi::OpenApi> {
    Json(openapi_doc())
}

/// Service version, protocol version, advertised features, and loaded session count (`GET /v1/info`).
#[utoipa::path(
    get,
    path = "/v1/info",
    tag = "system",
    responses(
        (status = 200, description = "Server runtime information", body = ServerInfo),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn server_info(State(core): State<Arc<ServerCore>>) -> Json<ServerInfo> {
    Json(core.info().await)
}

/// Sanitized server default configuration without secrets (`GET /v1/config`).
#[utoipa::path(
    get,
    path = "/v1/config",
    tag = "system",
    responses(
        (status = 200, description = "Sanitized server configuration", body = PublicConfig),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn public_config(State(core): State<Arc<ServerCore>>) -> Json<PublicConfig> {
    Json(core.public_config())
}

/// Paginated list of available sanitized model profiles (`GET /v1/models`).
#[utoipa::path(
    get,
    path = "/v1/models",
    tag = "system",
    params(ListModelsQuery),
    responses(
        (status = 200, description = "Available model profiles", body = ListPage<ModelInfo>),
        (status = 400, description = "Invalid query parameter", body = ApiErrorEnvelope),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 422, description = "Invalid pagination cursor", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn list_models(
    State(core): State<Arc<ServerCore>>,
    ApiQuery(query): ApiQuery<ListModelsQuery>,
) -> Result<Json<ListPage<ModelInfo>>, ServerError> {
    Ok(Json(
        core.list_models(query.cursor.as_deref(), query.limit)?,
    ))
}
