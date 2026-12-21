//! Unified low-level HTTP transport supporting TCP (`http://`, `https://`) and Unix Domain Sockets.

use crate::{endpoint::Endpoint, error::ClientError};
use bytes::{Bytes, BytesMut};
use futures::{Stream, StreamExt};
use http::{
    HeaderMap, HeaderName, HeaderValue, Method, StatusCode,
    header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HOST},
};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use rpi_protocol::ApiErrorEnvelope;
use std::{fmt, pin::Pin};
use url::Url;

/// Characters percent-encoded in path segments (RFC 3986 pchar exclusions + `/`, `?`, `#`, `%`).
const PATH_SEGMENT_ENCODE_SET: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'/')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'`')
    .add(b'{')
    .add(b'}');

/// Boxed byte stream yielded by both TCP and Unix Socket HTTP responses.
pub(crate) type ByteStream = Pin<Box<dyn Stream<Item = Result<Bytes, ClientError>> + Send>>;

/// Raw HTTP response with status code, headers, and streaming body.
pub(crate) struct RawResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: ByteStream,
}

/// Low-level HTTP transport shared by [`crate::HttpClient`] and its SSE reconnect loop.
pub(crate) struct HttpTransport {
    endpoint: Endpoint,
    token: Option<String>,
    reqwest: Option<reqwest::Client>,
}

impl fmt::Debug for HttpTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpTransport")
            .field("endpoint", &self.endpoint)
            .field("has_token", &self.token.is_some())
            .finish()
    }
}

impl HttpTransport {
    /// Creates a new transport for `endpoint` with an optional Bearer token.
    pub(crate) fn new(endpoint: Endpoint, token: Option<String>) -> Result<Self, ClientError> {
        let reqwest = match &endpoint {
            Endpoint::Http(_) => Some(reqwest::Client::builder().build().map_err(|err| {
                ClientError::Transport(format!("failed to build HTTP client: {err}"))
            })?),
            Endpoint::Unix(_) => None,
        };
        Ok(Self {
            endpoint,
            token: token.filter(|t| !t.is_empty()),
            reqwest,
        })
    }

    pub(crate) fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// Percent-encodes a single dynamic URL path segment (such as a skill name).
    pub(crate) fn encode_path_segment(segment: &str) -> String {
        utf8_percent_encode(segment, PATH_SEGMENT_ENCODE_SET).to_string()
    }

    /// Sends an HTTP request and returns the raw status + streaming response body.
    pub(crate) async fn send(
        &self,
        method: Method,
        path: &str,
        query: &[(String, String)],
        extra_headers: &[(HeaderName, HeaderValue)],
        json_body: Option<Bytes>,
    ) -> Result<RawResponse, ClientError> {
        let mut headers = HeaderMap::new();
        if let Some(token) = &self.token {
            let value = HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| {
                ClientError::Protocol("bearer token contains invalid HTTP header characters".into())
            })?;
            headers.insert(AUTHORIZATION, value);
        }
        if json_body.is_some() {
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        }
        for (name, value) in extra_headers {
            headers.insert(name.clone(), value.clone());
        }
        if !headers.contains_key(ACCEPT) {
            headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        }

        match &self.endpoint {
            Endpoint::Http(base_url) => {
                self.send_tcp(base_url, method, path, query, headers, json_body)
                    .await
            }
            Endpoint::Unix(socket_path) => {
                self.send_unix(socket_path, method, path, query, headers, json_body)
                    .await
            }
        }
    }

    /// Sends a request expecting an SSE (`text/event-stream`) 2xx response.
    pub(crate) async fn open_sse(
        &self,
        path: &str,
        query: &[(String, String)],
        last_event_id: Option<&str>,
    ) -> Result<ByteStream, ClientError> {
        let mut headers = vec![(ACCEPT, HeaderValue::from_static("text/event-stream"))];
        if let Some(id) = last_event_id.filter(|s| !s.is_empty()) {
            let value = HeaderValue::from_str(id).map_err(|_| {
                ClientError::Protocol(
                    "Last-Event-ID contains invalid HTTP header characters".into(),
                )
            })?;
            headers.push((HeaderName::from_static("last-event-id"), value));
        }

        let resp = self.send(Method::GET, path, query, &headers, None).await?;
        if !resp.status.is_success() {
            let body = collect_body(resp.body).await?;
            return Err(decode_error_response(resp.status, &body));
        }
        Ok(resp.body)
    }

    async fn send_tcp(
        &self,
        base_url: &Url,
        method: Method,
        path: &str,
        query: &[(String, String)],
        headers: HeaderMap,
        json_body: Option<Bytes>,
    ) -> Result<RawResponse, ClientError> {
        let client = self
            .reqwest
            .as_ref()
            .expect("reqwest client initialized for Http endpoint");
        let url = build_http_url(base_url, path, query)?;

        let mut req = client.request(method, url).headers(headers);
        if let Some(body) = json_body {
            req = req.body(body);
        }

        let resp = req
            .send()
            .await
            .map_err(|err| ClientError::Transport(sanitize_reqwest_error(err)))?;

        let status = resp.status();
        let headers = resp.headers().clone();
        let body: ByteStream =
            Box::pin(resp.bytes_stream().map(|chunk| {
                chunk.map_err(|err| ClientError::Transport(sanitize_reqwest_error(err)))
            }));
        Ok(RawResponse {
            status,
            headers,
            body,
        })
    }

    #[cfg(unix)]
    async fn send_unix(
        &self,
        socket_path: &std::path::Path,
        method: Method,
        path: &str,
        query: &[(String, String)],
        headers: HeaderMap,
        json_body: Option<Bytes>,
    ) -> Result<RawResponse, ClientError> {
        use hyper_util::rt::TokioIo;

        let stream = tokio::net::UnixStream::connect(socket_path)
            .await
            .map_err(|err| {
                ClientError::Transport(format!(
                    "failed to connect to unix socket `{}`: {err}",
                    socket_path.display()
                ))
            })?;

        let io = TokioIo::new(stream);
        let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
            .await
            .map_err(|err| ClientError::Transport(format!("HTTP/1.1 handshake failed: {err}")))?;

        tokio::spawn(async move {
            let _ = conn.await;
        });

        let target = build_relative_target(path, query);
        let mut builder = http::Request::builder()
            .method(method)
            .uri(&target)
            .header(HOST, "localhost");
        for (name, value) in &headers {
            builder = builder.header(name, value);
        }

        let req_body = Full::new(json_body.unwrap_or_default());
        let req = builder.body(req_body).map_err(|err| {
            ClientError::Protocol(format!("failed to construct HTTP request: {err}"))
        })?;

        let resp = sender
            .send_request(req)
            .await
            .map_err(|err| ClientError::Transport(format!("unix HTTP request failed: {err}")))?;

        let status = resp.status();
        let headers = resp.headers().clone();
        let incoming = resp.into_body();
        let body = incoming_to_byte_stream(incoming, sender);
        Ok(RawResponse {
            status,
            headers,
            body,
        })
    }

    #[cfg(not(unix))]
    async fn send_unix(
        &self,
        socket_path: &std::path::Path,
        _method: Method,
        _path: &str,
        _query: &[(String, String)],
        _headers: HeaderMap,
        _json_body: Option<Bytes>,
    ) -> Result<RawResponse, ClientError> {
        Err(ClientError::Transport(format!(
            "unix domain sockets (`{}`) are not supported on this platform",
            socket_path.display()
        )))
    }
}

#[cfg(unix)]
fn incoming_to_byte_stream(
    incoming: Incoming,
    sender: hyper::client::conn::http1::SendRequest<Full<Bytes>>,
) -> ByteStream {
    Box::pin(futures::stream::unfold(
        (incoming, sender),
        |(mut body, sender)| async move {
            loop {
                match body.frame().await {
                    Some(Ok(frame)) => {
                        if let Ok(data) = frame.into_data()
                            && !data.is_empty()
                        {
                            return Some((Ok(data), (body, sender)));
                        }
                    }
                    Some(Err(err)) => {
                        return Some((
                            Err(ClientError::Transport(format!(
                                "HTTP body stream error: {err}"
                            ))),
                            (body, sender),
                        ));
                    }
                    None => return None,
                }
            }
        },
    ))
}

/// Collects a full streaming response body into a single [`Bytes`] buffer.
pub(crate) async fn collect_body(mut stream: ByteStream) -> Result<Bytes, ClientError> {
    let mut out = BytesMut::new();
    while let Some(chunk) = stream.next().await {
        out.extend_from_slice(&chunk?);
    }
    Ok(out.freeze())
}

/// Decodes a non-2xx HTTP response into [`ClientError::Api`] (when structured) or [`ClientError::Protocol`].
pub(crate) fn decode_error_response(status: StatusCode, body: &[u8]) -> ClientError {
    if let Ok(envelope) = serde_json::from_slice::<ApiErrorEnvelope>(body) {
        return ClientError::Api(Box::new(envelope.error));
    }
    let preview = String::from_utf8_lossy(body);
    let trimmed = preview.trim();
    if trimmed.is_empty() {
        ClientError::Protocol(format!("unexpected HTTP status {}", status.as_u16()))
    } else {
        let snippet: String = trimmed.chars().take(256).collect();
        ClientError::Protocol(format!(
            "unexpected HTTP status {} with non-JSON error body: {snippet}",
            status.as_u16()
        ))
    }
}

fn build_http_url(
    base_url: &Url,
    path: &str,
    query: &[(String, String)],
) -> Result<Url, ClientError> {
    let mut url = base_url.clone();
    let prefix = base_url.path().trim_end_matches('/');
    let suffix = path.trim_start_matches('/');
    let joined = if prefix.is_empty() {
        format!("/{suffix}")
    } else {
        format!("{prefix}/{suffix}")
    };
    url.set_path(&joined);
    if !query.is_empty() {
        let mut pairs = url.query_pairs_mut();
        for (key, value) in query {
            pairs.append_pair(key, value);
        }
    }
    Ok(url)
}

#[cfg(unix)]
fn build_relative_target(path: &str, query: &[(String, String)]) -> String {
    if query.is_empty() {
        return path.to_owned();
    }
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in query {
        serializer.append_pair(key, value);
    }
    format!("{path}?{}", serializer.finish())
}

fn sanitize_reqwest_error(err: reqwest::Error) -> String {
    // Strip URLs if present to avoid leaking sensitive path/query fragments while preserving
    // connection/timeout/TLS diagnostics.
    err.without_url().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rpi_protocol::ErrorCode;

    #[test]
    fn builds_http_url_with_prefix_and_query() {
        let base = Url::parse("https://api.example.com/prefix/").expect("valid url");
        let built = build_http_url(
            &base,
            "/v1/sessions",
            &[
                ("scope".into(), "all".into()),
                ("cwd".into(), "/tmp/my dir".into()),
            ],
        )
        .expect("build url");
        assert_eq!(
            built.as_str(),
            "https://api.example.com/prefix/v1/sessions?scope=all&cwd=%2Ftmp%2Fmy+dir"
        );
    }

    #[test]
    fn decodes_structured_api_error_envelope() {
        let env = ApiErrorEnvelope::new(ErrorCode::SkillNotFound, "skill not found: review");
        let bytes = serde_json::to_vec(&env).expect("serialize");
        let err = decode_error_response(StatusCode::NOT_FOUND, &bytes);
        assert_eq!(err.known_code(), Some(ErrorCode::SkillNotFound));
        assert!(err.is_not_found());
    }

    #[test]
    fn transport_debug_never_leaks_bearer_token() {
        let endpoint = Endpoint::parse("http://127.0.0.1:4096").expect("valid endpoint");
        let transport =
            HttpTransport::new(endpoint, Some("super-secret-token-xyz".into())).expect("transport");
        let debug = format!("{transport:?}");
        assert!(!debug.contains("super-secret-token-xyz"));
        assert!(debug.contains("has_token: true"));
    }
}
