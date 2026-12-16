//! Incremental WHATWG Server-Sent Events (SSE) decoder and `Last-Event-ID` reconnect stream.

use crate::{
    ClientEventStream,
    error::ClientError,
    http::transport::{ByteStream, HttpTransport},
};
use futures::StreamExt;
use rpi_protocol::{ServerEvent, ServerEventPayload};
use std::{collections::VecDeque, sync::Arc, time::Duration};

const INITIAL_RECONNECT_DELAY: Duration = Duration::from_millis(100);
const MAX_RECONNECT_DELAY: Duration = Duration::from_secs(5);
const MAX_CONSECUTIVE_RECONNECT_FAILURES: u32 = 16;

/// Exponential backoff configuration for SSE auto-reconnect.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ReconnectPolicy {
    pub initial_delay: Duration,
    pub max_delay: Duration,
    pub max_failures: u32,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self {
            initial_delay: INITIAL_RECONNECT_DELAY,
            max_delay: MAX_RECONNECT_DELAY,
            max_failures: MAX_CONSECUTIVE_RECONNECT_FAILURES,
        }
    }
}

impl ReconnectPolicy {
    fn delay_for_attempt(self, attempt: u32, server_retry_ms: Option<u64>) -> Duration {
        if let Some(ms) = server_retry_ms {
            return Duration::from_millis(ms).min(self.max_delay);
        }
        let shift = attempt.min(10);
        let factor = 1u32.checked_shl(shift).unwrap_or(u32::MAX);
        self.initial_delay
            .saturating_mul(factor)
            .min(self.max_delay)
    }
}

/// Incremental WHATWG SSE parser supporting `\r\n`, `\n`, `\r`, multi-line `data:`, comments,
/// `id:`, `event:`, and `retry:`.
#[derive(Debug, Default)]
pub(crate) struct SseParser {
    buf: Vec<u8>,
    skip_lf: bool,
    started: bool,
    event_type: Option<String>,
    data_lines: Vec<String>,
    last_event_id: Option<String>,
    server_retry_ms: Option<u64>,
}

impl SseParser {
    pub(crate) fn new(initial_last_event_id: Option<String>) -> Self {
        Self {
            last_event_id: initial_last_event_id,
            ..Self::default()
        }
    }

    pub(crate) fn last_event_id(&self) -> Option<&str> {
        self.last_event_id.as_deref()
    }

    pub(crate) fn server_retry_ms(&self) -> Option<u64> {
        self.server_retry_ms
    }

    /// Resets per-connection frame buffers before reconnecting, preserving `last_event_id`.
    pub(crate) fn reset_connection(&mut self) {
        self.buf.clear();
        self.skip_lf = false;
        self.started = false;
        self.event_type = None;
        self.data_lines.clear();
    }

    /// Feeds raw bytes from the HTTP response body and returns any completed events or protocol errors.
    pub(crate) fn push_bytes(&mut self, chunk: &[u8]) -> Vec<Result<ServerEvent, ClientError>> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();

        while let Some(raw_line) = self.next_line() {
            let mut line = String::from_utf8_lossy(&raw_line).into_owned();
            if !self.started {
                self.started = true;
                if let Some(stripped) = line.strip_prefix('\u{feff}') {
                    line = stripped.to_owned();
                }
            }
            if let Some(result) = self.process_line(&line) {
                out.push(result);
            }
        }
        out
    }

    fn next_line(&mut self) -> Option<Vec<u8>> {
        if self.skip_lf {
            if self.buf.first() == Some(&b'\n') {
                self.buf.drain(..1);
            }
            if !self.buf.is_empty() {
                self.skip_lf = false;
            }
        }
        let pos = self.buf.iter().position(|&b| b == b'\n' || b == b'\r')?;
        let delim = self.buf[pos];
        let line = self.buf[..pos].to_vec();
        if delim == b'\r' {
            if self.buf.get(pos + 1) == Some(&b'\n') {
                self.buf.drain(..=pos + 1);
            } else {
                self.buf.drain(..=pos);
                self.skip_lf = true;
            }
        } else {
            self.buf.drain(..=pos);
        }
        Some(line)
    }

    fn process_line(&mut self, line: &str) -> Option<Result<ServerEvent, ClientError>> {
        if line.is_empty() {
            return self.dispatch();
        }
        // Comments (such as `: keepalive`) are ignored per WHATWG SSE spec.
        if line.starts_with(':') {
            return None;
        }
        let (field, value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };
        match field {
            "event" => {
                self.event_type = Some(value.to_owned());
            }
            "data" => {
                self.data_lines.push(value.to_owned());
            }
            "id" => {
                if !value.contains('\0') {
                    self.last_event_id = Some(value.to_owned());
                }
            }
            "retry" => {
                if !value.is_empty()
                    && value.bytes().all(|b| b.is_ascii_digit())
                    && let Ok(ms) = value.parse::<u64>()
                {
                    self.server_retry_ms = Some(ms);
                }
            }
            _ => {}
        }
        None
    }

    fn dispatch(&mut self) -> Option<Result<ServerEvent, ClientError>> {
        self.event_type = None;
        if self.data_lines.is_empty() {
            return None;
        }
        let payload = self.data_lines.join("\n");
        self.data_lines.clear();

        match serde_json::from_str::<ServerEvent>(&payload) {
            Ok(event) => {
                if !event.event_id.is_empty() {
                    self.last_event_id = Some(event.event_id.clone());
                }
                Some(Ok(event))
            }
            Err(err) => Some(Err(ClientError::Protocol(format!(
                "failed to decode SSE ServerEvent JSON: {err}"
            )))),
        }
    }
}

struct SseStreamState {
    transport: Arc<HttpTransport>,
    path: String,
    query: Vec<(String, String)>,
    body: Option<ByteStream>,
    parser: SseParser,
    pending: VecDeque<Result<ServerEvent, ClientError>>,
    is_session_stream: bool,
    session_closed: bool,
    policy: ReconnectPolicy,
    consecutive_failures: u32,
    terminated: bool,
}

/// Wraps an already-established SSE byte stream with incremental decoding and `Last-Event-ID`
/// exponential-backoff auto-reconnect.
pub(crate) fn reconnecting_sse_stream(
    transport: Arc<HttpTransport>,
    path: String,
    query: Vec<(String, String)>,
    initial_body: ByteStream,
    initial_last_event_id: Option<String>,
    is_session_stream: bool,
    policy: ReconnectPolicy,
) -> ClientEventStream {
    let state = SseStreamState {
        transport,
        path,
        query,
        body: Some(initial_body),
        parser: SseParser::new(initial_last_event_id),
        pending: VecDeque::new(),
        is_session_stream,
        session_closed: false,
        policy,
        consecutive_failures: 0,
        terminated: false,
    };

    Box::pin(futures::stream::unfold(state, |mut state| async move {
        loop {
            if state.terminated {
                return None;
            }
            if let Some(item) = state.pending.pop_front() {
                if let Ok(ref event) = item
                    && state.is_session_stream
                    && matches!(event.payload, ServerEventPayload::SessionClosed { .. })
                {
                    state.session_closed = true;
                }
                return Some((item, state));
            }

            if let Some(body) = state.body.as_mut() {
                match body.next().await {
                    Some(Ok(chunk)) => {
                        state.consecutive_failures = 0;
                        for parsed in state.parser.push_bytes(&chunk) {
                            state.pending.push_back(parsed);
                        }
                        continue;
                    }
                    Some(Err(_)) | None => {
                        state.body = None;
                        if state.session_closed {
                            return None;
                        }
                    }
                }
            }

            // Underlying connection dropped unexpectedly; reconnect with `Last-Event-ID`.
            let delay = state
                .policy
                .delay_for_attempt(state.consecutive_failures, state.parser.server_retry_ms());
            tokio::time::sleep(delay).await;

            state.parser.reset_connection();
            let last_id = state.parser.last_event_id().map(str::to_owned);
            match state
                .transport
                .open_sse(&state.path, &state.query, last_id.as_deref())
                .await
            {
                Ok(new_body) => {
                    state.consecutive_failures = 0;
                    state.body = Some(new_body);
                }
                Err(err) => {
                    state.consecutive_failures = state.consecutive_failures.saturating_add(1);
                    if !err.is_retryable()
                        || state.consecutive_failures >= state.policy.max_failures
                    {
                        state.terminated = true;
                        return Some((Err(err), state));
                    }
                }
            }
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rpi_protocol::{ResyncReason, Sequence, SessionId, Timestamp};

    fn sample_resync_event(id: &str, seq: u64) -> ServerEvent {
        ServerEvent {
            event_id: id.into(),
            timestamp: Timestamp::now_utc(),
            session_id: SessionId::from_suffix("sse_test").expect("valid id"),
            event_seq: Sequence::new(seq),
            record_seq: Sequence::new(seq),
            payload: ServerEventPayload::StreamResyncRequired {
                reason: ResyncReason::Lagged,
                current_event_seq: Sequence::new(seq),
                current_record_seq: Sequence::new(seq),
            },
        }
    }

    #[test]
    fn parses_chunked_sse_with_comments_multiline_data_and_crlf() {
        let ev1 = sample_resync_event("evt_1", 1);
        let ev2 = sample_resync_event("evt_2", 2);
        let json1 = serde_json::to_string(&ev1).expect("serialize");
        let json2_pretty = serde_json::to_string_pretty(&ev2).expect("serialize pretty");
        let data2_block: String = json2_pretty
            .lines()
            .map(|line| format!("data: {line}\n"))
            .collect();

        let raw = format!(
            ": keepalive\r\nevent: stream.resync_required\r\nid: evt_1\r\ndata: {json1}\r\n\r\n\
             event: stream.resync_required\nid: evt_2\n{data2_block}\n"
        );

        let mut parser = SseParser::new(None);
        let mut parsed = Vec::new();
        // Feed 7 bytes at a time to exercise arbitrary chunk boundaries including split \r\n.
        for chunk in raw.as_bytes().chunks(7) {
            parsed.extend(parser.push_bytes(chunk));
        }

        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].as_ref().expect("ev1").event_id, "evt_1");
        assert_eq!(parsed[1].as_ref().expect("ev2").event_id, "evt_2");
        assert_eq!(parser.last_event_id(), Some("evt_2"));
    }

    #[test]
    fn reports_protocol_error_on_invalid_json_data() {
        let mut parser = SseParser::new(None);
        let out = parser.push_bytes(b"id: evt_bad\ndata: {not json}\n\n");
        assert_eq!(out.len(), 1);
        assert!(matches!(out[0], Err(ClientError::Protocol(_))));
        assert_eq!(parser.last_event_id(), Some("evt_bad"));
    }
}
