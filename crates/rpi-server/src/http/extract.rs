//! Custom Axum extractors and canonical `ApiErrorEnvelope` HTTP response conversion.

use crate::error::ServerError;
use axum::{
    Json,
    body::Bytes,
    extract::{
        FromRequest, FromRequestParts, Path, Query, Request,
        rejection::{JsonRejection, PathRejection, QueryRejection},
    },
    http::{HeaderValue, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
};
use serde::de::DeserializeOwned;

impl IntoResponse for ServerError {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.http_status_code())
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let retry_after = self.retry_after_secs();
        let envelope = self.to_api_error_envelope();
        let mut response = (status, Json(envelope)).into_response();
        if let Some(secs) = retry_after
            && let Ok(val) = HeaderValue::from_str(&secs.to_string())
        {
            response.headers_mut().insert(header::RETRY_AFTER, val);
        }
        response
    }
}

/// JSON body extractor mapping deserialization/syntax errors to canonical [`ServerError`].
#[derive(Debug, Clone)]
pub(crate) struct ApiJson<T>(pub T);

impl<S, T> FromRequest<S> for ApiJson<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = ServerError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(value)) => Ok(Self(value)),
            Err(rejection) => Err(map_json_rejection(rejection)),
        }
    }
}

/// Optional JSON body extractor accepting either an empty request body (`T::default()`) or JSON.
#[derive(Debug, Clone)]
pub(crate) struct OptionalApiJson<T>(pub T);

impl<S, T> FromRequest<S> for OptionalApiJson<T>
where
    S: Send + Sync,
    T: DeserializeOwned + Default,
{
    type Rejection = ServerError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let bytes = Bytes::from_request(req, state)
            .await
            .map_err(|err| ServerError::MalformedJson(err.body_text()))?;
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Ok(Self(T::default()));
        }
        let value = serde_json::from_slice::<T>(&bytes).map_err(|err| {
            if err.is_syntax() || err.is_eof() {
                ServerError::MalformedJson(err.to_string())
            } else {
                ServerError::invalid_param(None, err.to_string())
            }
        })?;
        Ok(Self(value))
    }
}

fn map_json_rejection(rejection: JsonRejection) -> ServerError {
    match rejection {
        JsonRejection::JsonDataError(err) => ServerError::invalid_param(None, err.body_text()),
        JsonRejection::JsonSyntaxError(err) => ServerError::MalformedJson(err.body_text()),
        JsonRejection::MissingJsonContentType(err) => ServerError::MalformedJson(err.body_text()),
        JsonRejection::BytesRejection(err) => ServerError::MalformedJson(err.body_text()),
        other => ServerError::MalformedJson(other.body_text()),
    }
}

/// Path parameter extractor converting invalid prefixed IDs to `400 invalid_parameter`.
#[derive(Debug, Clone)]
pub(crate) struct ApiPath<T>(pub T);

impl<S, T> FromRequestParts<S> for ApiPath<T>
where
    S: Send + Sync,
    T: DeserializeOwned + Send,
{
    type Rejection = ServerError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        match Path::<T>::from_request_parts(parts, state).await {
            Ok(Path(value)) => Ok(Self(value)),
            Err(rejection) => Err(map_path_rejection(rejection)),
        }
    }
}

fn map_path_rejection(rejection: PathRejection) -> ServerError {
    ServerError::invalid_param(None, rejection.body_text())
}

/// Query string extractor converting invalid parameters to `400 invalid_parameter`.
#[derive(Debug, Clone)]
pub(crate) struct ApiQuery<T>(pub T);

impl<S, T> FromRequestParts<S> for ApiQuery<T>
where
    S: Send + Sync,
    T: DeserializeOwned + Send,
{
    type Rejection = ServerError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        match Query::<T>::from_request_parts(parts, state).await {
            Ok(Query(value)) => Ok(Self(value)),
            Err(rejection) => Err(map_query_rejection(rejection)),
        }
    }
}

fn map_query_rejection(rejection: QueryRejection) -> ServerError {
    ServerError::invalid_param(None, rejection.body_text())
}
