//! Lazy, cancellation-safe event consumption and a single response accumulator.
mod accumulator;
mod event;
use crate::{
    api::EventStream,
    error::{GenerationError, StreamError, StreamErrorKind},
    message::{AssistantMessage, MessageOrigin},
    request::{RequestControl, ResourceLimits},
};
use accumulator::Accumulator;
pub use event::{AdapterEvent, BlockKind, ContentDelta, StreamEvent};
use futures::{StreamExt, stream::FusedStream};
use futures_core::Stream;
use std::{
    future::Future,
    pin::Pin,
    task::{Context, Poll},
};

/// One owned lazy request. Polling drives transport directly; dropping releases it.
pub struct AssistantStream {
    inner: Option<EventStream>,
    accumulator: Accumulator,
    control: RequestControl,
    cancellation: Pin<Box<dyn Future<Output = ()> + Send>>,
    deadline: Option<Pin<Box<tokio::time::Sleep>>>,
    started: bool,
    started_at: Option<std::time::Instant>,
    result: Option<Result<AssistantMessage, StreamError>>,
}
impl std::fmt::Debug for AssistantStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AssistantStream")
            .field("started", &self.started)
            .field("terminated", &self.result.is_some())
            .finish_non_exhaustive()
    }
}
impl AssistantStream {
    /// Wraps normalized adapter events with lifecycle checks and runtime controls.
    /// The wrapper emits Start; adapters must begin with blocks or usage, not Start.
    pub fn new(
        origin: MessageOrigin,
        events: EventStream,
        control: RequestControl,
        limits: ResourceLimits,
    ) -> Self {
        Self {
            inner: Some(events),
            accumulator: Accumulator::new(origin, limits),
            cancellation: Box::pin(control.cancellation.clone().cancelled_owned()),
            control,
            deadline: None,
            started: false,
            started_at: None,
            result: None,
        }
    }
    /// Receives the next accepted event; cancellation of this waiting future is safe.
    pub async fn next(&mut self) -> Option<Result<StreamEvent, StreamError>> {
        StreamExt::next(self).await
    }
    /// Drives the remaining request once, returning its saved terminal outcome.
    ///
    /// # Errors
    /// Returns the original terminal failure, including after it was read by next().
    pub async fn finish(mut self) -> Result<AssistantMessage, StreamError> {
        while self.next().await.is_some() {}
        self.result
            .take()
            .expect("a drained stream always has a terminal result")
    }
    fn fail(&mut self, error: GenerationError) -> Poll<Option<Result<StreamEvent, StreamError>>> {
        tracing::debug!(provider = %self.accumulator.partial.origin.provider, model = %self.accumulator.partial.origin.model, phase = "failed", kind = ?error.kind, status = ?error.status, elapsed = ?self.started_at.map(|t| t.elapsed()), "model request");
        let error = StreamError::new(error, self.accumulator.partial.clone());
        self.inner = None;
        self.result = Some(Err(error.clone()));
        Poll::Ready(Some(Err(error)))
    }
}
impl Stream for AssistantStream {
    type Item = Result<StreamEvent, StreamError>;
    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.result.is_some() {
            return Poll::Ready(None);
        }
        if !this.started {
            this.started = true;
            this.started_at = Some(std::time::Instant::now());
            this.deadline = this
                .control
                .timeout
                .map(|d| Box::pin(tokio::time::sleep(d)));
            let event = AdapterEvent::Start {
                origin: this.accumulator.partial.origin.clone(),
            };
            return match this.accumulator.accept(event) {
                Ok(event) => Poll::Ready(Some(Ok(event))),
                Err(error) => this.fail(error),
            };
        }
        if this.control.cancellation.is_cancelled()
            || this.cancellation.as_mut().poll(cx).is_ready()
        {
            return this.fail(GenerationError::new(StreamErrorKind::Cancelled));
        }
        if this
            .deadline
            .as_mut()
            .is_some_and(|d| d.as_mut().poll(cx).is_ready())
        {
            return this.fail(GenerationError::new(StreamErrorKind::Timeout));
        }
        let Some(inner) = this.inner.as_mut() else {
            return this.fail(GenerationError::new(StreamErrorKind::Truncated));
        };
        match inner.as_mut().poll_next(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(None) => this.fail(GenerationError::new(StreamErrorKind::Truncated)),
            Poll::Ready(Some(Err(error))) => this.fail(error),
            Poll::Ready(Some(Ok(event))) => match this.accumulator.accept(event) {
                Err(error) => this.fail(error),
                Ok(event) => {
                    if let StreamEvent::Done { reason } = &event {
                        tracing::debug!(provider = %this.accumulator.partial.origin.provider, model = %this.accumulator.partial.origin.model, phase = "completed", elapsed = ?this.started_at.map(|t| t.elapsed()), input_tokens = ?this.accumulator.partial.usage.input_tokens, output_tokens = ?this.accumulator.partial.usage.output_tokens, "model request");
                        this.result = Some(Ok(this.accumulator.complete(reason.clone())));
                        this.inner = None;
                    }
                    Poll::Ready(Some(Ok(event)))
                }
            },
        }
    }
}
impl FusedStream for AssistantStream {
    fn is_terminated(&self) -> bool {
        self.result.is_some()
    }
}
