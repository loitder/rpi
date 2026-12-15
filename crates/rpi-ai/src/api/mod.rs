//! Protocol adapters. This injection surface is intended for internal use and tests.
mod anthropic;
mod openai_chat;
#[cfg(feature = "test-util")]
pub mod scripted;
use crate::{
    context::Context,
    error::GenerationError,
    message::MessageOrigin,
    model::{ApiKind, Model},
    provider::ProviderOptions,
    request::{RequestOptions, ResourceLimits},
    stream::AdapterEvent,
};
use futures_core::Stream;
use std::pin::Pin;
/// Owned normalized events; no borrow of the client or application history.
pub type EventStream =
    Pin<Box<dyn Stream<Item = Result<AdapterEvent, GenerationError>> + Send + 'static>>;
/// Fully validated owned request snapshot supplied to an adapter.
#[derive(Debug, Clone)]
pub struct ApiRequest {
    /// Explicit model configuration.
    pub model: Model,
    /// Resolved endpoint and credentials (Debug redacts secrets).
    pub provider: ProviderOptions,
    /// Transformed model input.
    pub context: Context,
    /// Validated options.
    pub options: RequestOptions,
    /// Expected source identity.
    pub origin: MessageOrigin,
    /// Hard memory bounds.
    pub limits: ResourceLimits,
}
/// Protocol boundary, also allowing deterministic local test injection.
pub trait ApiAdapter: Send + Sync {
    /// Wire protocol implemented by this adapter.
    fn kind(&self) -> ApiKind;
    /// Returns a lazy stream. Start is supplied by AssistantStream.
    fn stream(&self, request: ApiRequest) -> EventStream;
}
pub(crate) use anthropic::{Anthropic, validate_reasoning as validate_anthropic_reasoning};
pub(crate) use openai_chat::OpenAiChat;

pub(crate) trait Parser: Send + 'static {
    fn event(
        &mut self,
        event: crate::transport::SseEvent,
    ) -> Result<Vec<AdapterEvent>, GenerationError>;
}
pub(crate) fn drive<P: Parser>(
    raw: Pin<Box<dyn Stream<Item = Result<crate::transport::SseEvent, GenerationError>> + Send>>,
    parser: P,
) -> EventStream {
    use futures::StreamExt;
    struct State<P> {
        raw:
            Pin<Box<dyn Stream<Item = Result<crate::transport::SseEvent, GenerationError>> + Send>>,
        parser: P,
        queue: std::collections::VecDeque<Result<AdapterEvent, GenerationError>>,
        done: bool,
        request_id: Option<String>,
    }
    Box::pin(futures::stream::unfold(
        State {
            raw,
            parser,
            queue: Default::default(),
            done: false,
            request_id: None,
        },
        |mut s| async move {
            if s.done {
                return None;
            }
            loop {
                if let Some(event) = s.queue.pop_front() {
                    if event.is_err() || matches!(event, Ok(AdapterEvent::Done { .. })) {
                        s.done = true;
                    }
                    return Some((event, s));
                }
                match s.raw.next().await {
                    Some(Ok(event)) => {
                        s.request_id = event.request_id.clone();
                        match s.parser.event(event) {
                            Ok(events) => s.queue.extend(events.into_iter().map(Ok)),
                            Err(mut error) => {
                                error.request_id = s.request_id.clone();
                                s.queue.push_back(Err(error));
                            }
                        }
                    }
                    Some(Err(error)) => s.queue.push_back(Err(error)),
                    None => {
                        s.done = true;
                        let mut error =
                            GenerationError::new(crate::error::StreamErrorKind::Truncated);
                        error.request_id = s.request_id.clone();
                        return Some((Err(error), s));
                    }
                }
            }
        },
    ))
}
pub(crate) fn protocol() -> GenerationError {
    GenerationError::new(crate::error::StreamErrorKind::Protocol)
}
pub(crate) fn json(data: &str) -> Result<serde_json::Value, GenerationError> {
    serde_json::from_str(data)
        .map_err(|e| GenerationError::caused(crate::error::StreamErrorKind::InvalidJson, e))
}

#[cfg(test)]
fn test_request(api: ApiKind) -> ApiRequest {
    let mut model = Model::new("fixture", "model", api);
    model.max_output_tokens = Some(128);
    model.capabilities.tool_calling = true;
    model.capabilities.image_input = true;
    ApiRequest {
        model,
        provider: ProviderOptions::new("fixture", "http://localhost/v1", crate::Auth::None),
        context: Context::default(),
        options: RequestOptions::default(),
        origin: MessageOrigin {
            provider: "fixture".into(),
            api,
            model: "model".into(),
            endpoint: "http://localhost/v1".into(),
        },
        limits: ResourceLimits::default(),
    }
}
#[cfg(test)]
async fn parse_fixture(
    parser: impl Parser,
    request: &ApiRequest,
    fixture: &str,
) -> Result<crate::AssistantMessage, crate::StreamError> {
    let raw = Box::pin(futures::stream::iter(crate::transport::fixture(fixture)));
    crate::AssistantStream::new(
        request.origin.clone(),
        drive(raw, parser),
        crate::RequestControl::default(),
        request.limits.clone(),
    )
    .finish()
    .await
}
