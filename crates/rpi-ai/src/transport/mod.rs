//! Bounded HTTP/SSE framing. Protocol completion belongs to adapters.
mod sse;
use crate::{
    api::ApiRequest,
    error::{DIAGNOSTIC_MAX_BYTES, GenerationError, StreamErrorKind as K, classify_provider_error},
};
use futures::stream;
use futures_core::Stream;
pub(crate) use sse::SseEvent;
use std::{collections::VecDeque, pin::Pin};
type SseStream = Pin<Box<dyn Stream<Item = Result<SseEvent, GenerationError>> + Send>>;
struct HttpSse {
    request: Option<reqwest::RequestBuilder>,
    response: Option<reqwest::Response>,
    decoder: sse::Decoder,
    queue: VecDeque<Result<SseEvent, GenerationError>>,
    done: bool,
    remaining: bytes::buf::IntoIter<bytes::Bytes>,
    total: usize,
    maximum: usize,
    request_id: Option<String>,
}
pub(crate) fn post(
    client: &reqwest::Client,
    request: &ApiRequest,
    path: &str,
    payload: serde_json::Value,
) -> SseStream {
    let headers = request.provider.header_map();
    let builder = client
        .post(format!("{}/{path}", request.provider.base_url))
        .header(reqwest::header::ACCEPT, "text/event-stream")
        .json(&payload);
    let mut state = HttpSse {
        request: None,
        response: None,
        decoder: sse::Decoder::new(request.limits.max_sse_event_bytes),
        queue: VecDeque::new(),
        done: false,
        remaining: bytes::Bytes::new().into_iter(),
        total: 0,
        maximum: request.limits.max_response_bytes,
        request_id: None,
    };
    match headers {
        Ok(headers) => {
            let mut builder = builder.headers(headers);
            if request.model.api == crate::model::ApiKind::AnthropicMessages {
                builder = builder.header("anthropic-version", "2023-06-01");
            }
            state.request = Some(builder);
        }
        Err(error) => state
            .queue
            .push_back(Err(GenerationError::caused(K::Http, error))),
    }
    Box::pin(stream::unfold(state, |mut state| async move {
        if state.done {
            return None;
        }
        let result = state.next().await.map(|result| {
            result
                .map(|mut event| {
                    event.request_id = state.request_id.clone();
                    event
                })
                .map_err(|mut e| {
                    if e.request_id.is_none() {
                        e.request_id = state.request_id.clone();
                    }
                    e
                })
        });
        if result.as_ref().is_some_and(Result::is_err) {
            state.done = true;
            state.response = None;
        }
        result.map(|result| (result, state))
    }))
}
impl HttpSse {
    async fn accept_response(
        &mut self,
        response: reqwest::Response,
    ) -> Result<(), GenerationError> {
        self.request_id = response
            .headers()
            .get("x-request-id")
            .or_else(|| response.headers().get("request-id"))
            .and_then(|v| v.to_str().ok())
            .map(|s| s.chars().take(256).collect());
        if !response.status().is_success() {
            let status = response.status().as_u16();
            let mut response = response;
            let cap = DIAGNOSTIC_MAX_BYTES.min(self.maximum);
            let mut diagnostic = vec![];
            while diagnostic.len() < cap {
                match response.chunk().await {
                    Ok(Some(chunk)) => {
                        let n = chunk.len().min(cap - diagnostic.len());
                        diagnostic.extend_from_slice(&chunk[..n]);
                    }
                    _ => break,
                }
            }
            let mut diagnostic = String::from_utf8_lossy(&diagnostic).into_owned();
            diagnostic.truncate(diagnostic.floor_char_boundary(cap));
            let mut error =
                GenerationError::new(classify_provider_error(Some(status), &diagnostic));
            error.status = Some(status);
            error.diagnostic = Some(diagnostic);
            return Err(error);
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !content_type
            .split(';')
            .next()
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("text/event-stream"))
        {
            return Err(GenerationError::new(K::Sse));
        }
        self.response = Some(response);
        Ok(())
    }
    async fn next(&mut self) -> Option<Result<SseEvent, GenerationError>> {
        if let Some(result) = self.queue.pop_front() {
            return Some(result);
        }
        if let Some(request) = self.request.take() {
            let response = match request.send().await {
                Ok(r) => r,
                Err(e) => return Some(Err(GenerationError::caused(K::Http, e.without_url()))),
            };
            if let Err(error) = self.accept_response(response).await {
                return Some(Err(error));
            }
        }
        loop {
            for byte in self.remaining.by_ref() {
                match self.decoder.push(byte) {
                    Ok(Some(event)) => return Some(Ok(event)),
                    Ok(None) => {}
                    Err(error) => return Some(Err(error)),
                }
            }
            let response = self.response.as_mut()?;
            match response.chunk().await {
                Err(error) => {
                    return Some(Err(GenerationError::caused(K::Http, error.without_url())));
                }
                Ok(None) => {
                    self.response = None;
                    return None;
                }
                Ok(Some(bytes)) => {
                    self.total = match self
                        .total
                        .checked_add(bytes.len())
                        .filter(|n| *n <= self.maximum)
                    {
                        Some(n) => n,
                        None => return Some(Err(GenerationError::new(K::ResourceLimit))),
                    };
                    self.remaining = bytes.into_iter();
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn fixture(body: &str) -> Vec<Result<SseEvent, GenerationError>> {
    let mut decoder = sse::Decoder::new(1024 * 1024);
    body.bytes()
        .filter_map(|byte| decoder.push(byte).transpose())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn state(event_limit: usize, response_limit: usize) -> HttpSse {
        HttpSse {
            request: None,
            response: None,
            decoder: sse::Decoder::new(event_limit),
            queue: VecDeque::new(),
            done: false,
            remaining: bytes::Bytes::new().into_iter(),
            total: 0,
            maximum: response_limit,
            request_id: None,
        }
    }
    fn response(status: u16, content_type: &str, body: reqwest::Body) -> reqwest::Response {
        http::Response::builder()
            .status(status)
            .header("content-type", content_type)
            .header("x-request-id", "fixture-request")
            .body(body)
            .unwrap()
            .into()
    }
    #[tokio::test]
    async fn synthetic_http_responses_validate_status_headers_and_bound_diagnostics() {
        let mut state = state(1024, 16 * 1024);
        let response = response(401, "application/json", vec![255_u8; 8192].into());
        let error = state.accept_response(response).await.unwrap_err();
        assert_eq!(error.status, Some(401));
        assert_eq!(state.request_id.as_deref(), Some("fixture-request"));
        assert!(error.diagnostic.unwrap().len() <= DIAGNOSTIC_MAX_BYTES);
        let error = state
            .accept_response(self::response(200, "application/json", "{}".into()))
            .await
            .unwrap_err();
        assert_eq!(error.kind, K::Sse);
        assert!(state.response.is_none());
    }
    #[tokio::test]
    async fn synthetic_chunked_body_preserves_events_and_detects_read_failures() {
        let chunks: Vec<Result<Vec<u8>, std::io::Error>> = "data: 你好\r\ndata: next\r\n\r\n"
            .as_bytes()
            .chunks(1)
            .map(|c| Ok(c.to_vec()))
            .collect();
        let body = reqwest::Body::wrap_stream(futures::stream::iter(chunks));
        let mut state = state(1024, 4096);
        state
            .accept_response(response(200, "text/event-stream; charset=utf-8", body))
            .await
            .unwrap();
        let event = state.next().await.unwrap().unwrap();
        assert_eq!(event.data, "你好\nnext");
        assert!(state.next().await.is_none());
        let body = reqwest::Body::wrap_stream(futures::stream::iter([Err::<Vec<u8>, _>(
            std::io::Error::other("injected read failure"),
        )]));
        state
            .accept_response(response(200, "text/event-stream", body))
            .await
            .unwrap();
        assert_eq!(state.next().await.unwrap().unwrap_err().kind, K::Http);
    }
    #[tokio::test]
    async fn synthetic_body_enforces_raw_response_and_sse_limits() {
        for (event_limit, response_limit) in [(8, 4096), (4096, 8)] {
            let mut state = state(event_limit, response_limit);
            state
                .accept_response(response(
                    200,
                    "text/event-stream",
                    "data: too much data\n\n".into(),
                ))
                .await
                .unwrap();
            assert_eq!(
                state.next().await.unwrap().unwrap_err().kind,
                K::ResourceLimit
            );
        }
    }
}
