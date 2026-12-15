//! Real-time Server-Sent Events (SSE) endpoints for single-session and multi-session streams.

use crate::{
    core::{ServerCore, events::EventStream},
    error::ServerError,
    http::extract::ApiPath,
};
use axum::{
    extract::{RawQuery, State},
    http::HeaderMap,
    response::sse::{Event, KeepAlive, Sse},
};
use futures::{Stream, StreamExt};
use rpi_protocol::{ApiErrorEnvelope, ServerEvent, SessionId};
use std::{convert::Infallible, sync::Arc, time::Duration};

const SSE_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);

fn extract_last_event_id(headers: &HeaderMap) -> Result<Option<String>, ServerError> {
    match headers.get("last-event-id") {
        Some(val) => {
            let s = val.to_str().map_err(|_| {
                ServerError::invalid_param(
                    Some("Last-Event-ID"),
                    "Last-Event-ID header must be valid ASCII",
                )
            })?;
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_owned()))
            }
        }
        None => Ok(None),
    }
}

fn parse_session_id_filters(raw_query: Option<&str>) -> Result<Vec<SessionId>, ServerError> {
    let Some(raw) = raw_query else {
        return Ok(Vec::new());
    };
    let mut ids = Vec::new();
    for pair in raw.split('&').filter(|segment| !segment.is_empty()) {
        let (key, value) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        if key == "sessionId" {
            let decoded = percent_decode(value)?;
            let id: SessionId = decoded.parse().map_err(|err| {
                ServerError::invalid_param(
                    Some("sessionId"),
                    format!("invalid sessionId `{decoded}`: {err}"),
                )
            })?;
            ids.push(id);
        }
    }
    Ok(ids)
}

fn percent_decode(input: &str) -> Result<String, ServerError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                if i + 2 >= bytes.len() {
                    return Err(ServerError::invalid_param(
                        Some("sessionId"),
                        "truncated percent-encoding in query parameter",
                    ));
                }
                let hi = hex_val(bytes[i + 1])?;
                let lo = hex_val(bytes[i + 2])?;
                out.push((hi << 4) | lo);
                i += 3;
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| {
        ServerError::invalid_param(Some("sessionId"), "query parameter is not valid UTF-8")
    })
}

fn hex_val(byte: u8) -> Result<u8, ServerError> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(ServerError::invalid_param(
            Some("sessionId"),
            "invalid hex escape in query parameter",
        )),
    }
}

fn to_sse_response(
    events: EventStream,
) -> Sse<impl Stream<Item = Result<Event, Infallible>> + Send> {
    let stream = events.map(|ev| {
        let sse_event = match serde_json::to_string(&ev) {
            Ok(data) => Event::default()
                .event(ev.event_type())
                .id(ev.event_id)
                .data(data),
            Err(err) => Event::default()
                .event("error")
                .data(format!("{{\"error\":\"serialization failed: {err}\"}}")),
        };
        Ok::<Event, Infallible>(sse_event)
    });
    Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(SSE_KEEPALIVE_INTERVAL)
            .text("keepalive"),
    )
}

/// Real-time SSE stream for one loaded session (`GET /v1/sessions/{sessionId}/events`).
#[utoipa::path(
    get,
    path = "/v1/sessions/{sessionId}/events",
    tag = "events",
    params(
        ("sessionId" = SessionId, Path, description = "Loaded session identifier (`ses_*`)"),
        ("Last-Event-ID" = Option<String>, Header, description = "Optional replay cursor from a previous SSE frame `id:`")
    ),
    responses(
        (
            status = 200,
            description = "Server-Sent Events stream of `ServerEvent` JSON frames (first frame is always `stream.connected`)",
            content_type = "text/event-stream",
            body = ServerEvent
        ),
        (status = 400, description = "Invalid session ID or session not loaded", body = ApiErrorEnvelope),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 404, description = "Session not found", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn session_events(
    State(core): State<Arc<ServerCore>>,
    ApiPath(session_id): ApiPath<SessionId>,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>> + Send>, ServerError> {
    let last_event_id = extract_last_event_id(&headers)?;
    let stream = core
        .subscribe_session(&session_id, last_event_id.as_deref())
        .await?;
    Ok(to_sse_response(stream))
}

/// Global multi-session SSE stream with optional repeated `?sessionId=` filters (`GET /v1/events`).
#[utoipa::path(
    get,
    path = "/v1/events",
    tag = "events",
    params(
        ("sessionId" = Option<Vec<SessionId>>, Query, description = "Optional repeated session IDs (`?sessionId=ses_1&sessionId=ses_2`)"),
        ("Last-Event-ID" = Option<String>, Header, description = "Optional replay cursor from a previous SSE frame `id:`")
    ),
    responses(
        (
            status = 200,
            description = "Global Server-Sent Events stream of `ServerEvent` JSON frames",
            content_type = "text/event-stream",
            body = ServerEvent
        ),
        (status = 400, description = "Invalid sessionId query parameter", body = ApiErrorEnvelope),
        (status = 401, description = "Authentication failed", body = ApiErrorEnvelope),
        (status = 503, description = "Server is shutting down", body = ApiErrorEnvelope)
    )
)]
pub(crate) async fn global_events(
    State(core): State<Arc<ServerCore>>,
    RawQuery(raw_query): RawQuery,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>> + Send>, ServerError> {
    let session_ids = parse_session_id_filters(raw_query.as_deref())?;
    let last_event_id = extract_last_event_id(&headers)?;
    let stream = core
        .subscribe_global(&session_ids, last_event_id.as_deref())
        .await?;
    Ok(to_sse_response(stream))
}
