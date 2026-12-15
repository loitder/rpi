//! HTTP middleware for `X-Request-Id` propagation, Bearer token authentication, and strict `Origin` checks.

use crate::{core::ServerCore, error::ServerError};
use axum::{
    body::Body,
    extract::{Request, State},
    http::{HeaderName, HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use http_body_util::BodyExt;
use rpi_protocol::ApiErrorEnvelope;
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

/// Canonical request correlation header (`X-Request-Id`).
pub(crate) const X_REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");

static REQUEST_ID_COUNTER: AtomicU64 = AtomicU64::new(1);

fn fresh_request_id() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let seq = REQUEST_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("req_{millis:x}_{seq}")
}

fn is_valid_request_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_graphic() && b != b'"' && b != b'\\')
}

/// Propagates or generates `X-Request-Id`, sets it on every response, and stamps `error.requestId`
/// onto JSON error responses (`4xx`/`5xx`).
pub(crate) async fn request_id_middleware(req: Request, next: Next) -> Response {
    let req_id = req
        .headers()
        .get(&X_REQUEST_ID)
        .and_then(|v| v.to_str().ok())
        .filter(|s| is_valid_request_id(s))
        .map_or_else(fresh_request_id, str::to_owned);

    let mut response = next.run(req).await;

    let status = response.status();
    let is_json = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.starts_with("application/json"));

    if (status.is_client_error() || status.is_server_error()) && is_json {
        let (mut parts, body) = response.into_parts();
        if let Ok(collected) = body.collect().await {
            let bytes = collected.to_bytes();
            let updated_body =
                if let Ok(mut envelope) = serde_json::from_slice::<ApiErrorEnvelope>(&bytes) {
                    envelope.error.request_id = Some(req_id.clone());
                    match serde_json::to_vec(&envelope) {
                        Ok(serialized) => {
                            parts.headers.remove(header::CONTENT_LENGTH);
                            Body::from(serialized)
                        }
                        Err(_) => Body::from(bytes),
                    }
                } else {
                    Body::from(bytes)
                };
            response = Response::from_parts(parts, updated_body);
        } else {
            response = Response::from_parts(parts, Body::empty());
        }
    }

    if let Ok(header_val) = HeaderValue::from_str(&req_id) {
        response.headers_mut().insert(X_REQUEST_ID, header_val);
    }
    response
}

/// Enforces strict browser `Origin` validation and CORS headers on requests carrying an `Origin` header.
pub(crate) async fn origin_middleware(
    State(core): State<Arc<ServerCore>>,
    req: Request,
    next: Next,
) -> Response {
    let origin = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    let Some(origin_value) = origin else {
        return next.run(req).await;
    };

    let host_header = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    let allowed = is_origin_allowed(
        &origin_value,
        &core.config().auth.allowed_origins,
        host_header.as_deref(),
        core.config().listen.is_local(),
    );

    if !allowed {
        return ServerError::Forbidden(format!(
            "origin `{origin_value}` is not allowed by server origin policy"
        ))
        .into_response();
    }

    if req.method() == Method::OPTIONS {
        let mut resp = StatusCode::NO_CONTENT.into_response();
        attach_cors_headers(&mut resp, &origin_value);
        return resp;
    }

    let mut resp = next.run(req).await;
    attach_cors_headers(&mut resp, &origin_value);
    resp
}

fn is_origin_allowed(
    origin: &str,
    allowlist: &[String],
    host_header: Option<&str>,
    is_local_listener: bool,
) -> bool {
    if !allowlist.is_empty() {
        return allowlist
            .iter()
            .any(|allowed| allowed == "*" || allowed.eq_ignore_ascii_case(origin));
    }
    if !is_local_listener {
        return false;
    }
    // When no explicit allowlist is configured on a local listener, allow only same-origin
    // loopback requests whose Origin matches the request's loopback Host header.
    let Some(host) = host_header else {
        return false;
    };
    if !is_loopback_host(host) {
        return false;
    }
    let expected_http = format!("http://{host}");
    let expected_https = format!("https://{host}");
    origin.eq_ignore_ascii_case(&expected_http) || origin.eq_ignore_ascii_case(&expected_https)
}

fn is_loopback_host(host: &str) -> bool {
    let bare = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        host.split(':').next().unwrap_or("")
    };
    bare.eq_ignore_ascii_case("localhost") || bare == "127.0.0.1" || bare == "::1"
}

fn attach_cors_headers(resp: &mut Response, origin: &str) {
    let headers = resp.headers_mut();
    if let Ok(val) = HeaderValue::from_str(origin) {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, val);
    }
    headers.insert(header::VARY, HeaderValue::from_static("Origin"));
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, PATCH, DELETE, OPTIONS"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static(
            "authorization, content-type, idempotency-key, last-event-id, x-request-id",
        ),
    );
    headers.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("x-request-id, retry-after"),
    );
}

/// Enforces `Authorization: Bearer <token>` on `/v1/*` and `/openapi.json` when a token is configured.
///
/// Liveness (`/healthz`) and readiness (`/readyz`) probes remain open for orchestrators.
pub(crate) async fn auth_middleware(
    State(core): State<Arc<ServerCore>>,
    req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path();
    if path == "/healthz" || path == "/readyz" {
        return next.run(req).await;
    }
    let Some(expected) = core.config().auth.token.as_ref().filter(|t| !t.is_empty()) else {
        return next.run(req).await;
    };

    let Some(auth_header) = req.headers().get(header::AUTHORIZATION) else {
        return ServerError::Unauthenticated.into_response();
    };
    let Ok(raw) = auth_header.to_str() else {
        return ServerError::InvalidToken.into_response();
    };
    let Some(candidate) = raw
        .strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))
    else {
        return ServerError::InvalidToken.into_response();
    };
    if !expected.matches(candidate) {
        return ServerError::InvalidToken.into_response();
    }
    next.run(req).await
}
