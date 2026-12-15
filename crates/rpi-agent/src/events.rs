use crate::{
    AgentError, AgentMessage, AgentState, AgentToolResult, BoxFuture, RunResult, StepOutcome,
    SubscriberError,
};
use rpi_ai::{StreamError, StreamEvent, ToolCall};

/// A new complete history entry or an assistant awaiting SDK streaming events.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum MessageStart {
    /// An input or tool result that will be committed immediately afterward.
    Complete(Box<AgentMessage>),
    /// A model generation whose final content is not yet available.
    Assistant,
}
/// Ordered execution notifications; state has already been updated at delivery time.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum AgentEvent {
    /// A run has entered the running state.
    RunStart,
    /// A run has exited; an execution commit failure may leave history unpaired.
    RunEnd(Result<RunResult, AgentError>),
    /// A step is about to append its inputs and prepare a request.
    StepStart {
        /// One-based step index within the current run.
        step_index: usize,
    },
    /// A step has settled, after its finish-step hook.
    StepEnd {
        /// One-based step index within the current run.
        step_index: usize,
        /// Final outcome for this step attempt.
        outcome: StepOutcome,
    },
    /// A new input, generation or tool-result lifecycle begins.
    MessageStart(MessageStart),
    /// An accepted SDK stream event; core does not duplicate its accumulator.
    MessageUpdate(StreamEvent),
    /// A complete entry has been committed to history.
    MessageEnd(AgentMessage),
    /// Generation failed or was cancelled; a draft may be present on the error.
    MessageFailed(AgentError),
    /// A failed model draft was discarded and another generation will be attempted for this step.
    StepRetry {
        /// One-based step index within the current run.
        step_index: usize,
        /// One-based retry attempt number within the current step.
        attempt: usize,
        /// Original stream failure, including its uncommitted draft.
        error: StreamError,
    },
    /// A tool invocation has entered preparation/execution.
    ToolExecutionStart(ToolCall),
    /// Application progress, never inserted into model history.
    ToolExecutionUpdate {
        /// Invocation producing this progress.
        call: ToolCall,
        /// Tool-defined progress payload.
        update: serde_json::Value,
    },
    /// A final result is available; the call is no longer pending.
    ToolExecutionEnd {
        /// Settled invocation.
        call: ToolCall,
        /// Final result, including application-only details.
        result: AgentToolResult,
    },
}
/// An asynchronous observer, awaited sequentially with a read-only state reference.
///
/// Returning an error stops event delivery and fails the run. Committed tool
/// calls still receive history results unless the execution owner fails;
/// observers should use [`crate::AgentHandle`] to enqueue input instead of
/// mutating the state. Reliable ownership belongs to [`crate::ExecutionSink`].
pub trait EventSink: Send + Sync {
    /// Observes the event after its corresponding state transition.
    fn on_event<'a>(
        &'a self,
        event: &'a AgentEvent,
        state: &'a AgentState,
    ) -> BoxFuture<'a, Result<(), SubscriberError>>;
}
impl EventSink for () {
    fn on_event<'a>(
        &'a self,
        _event: &'a AgentEvent,
        _state: &'a AgentState,
    ) -> BoxFuture<'a, Result<(), SubscriberError>> {
        Box::pin(async { Ok(()) })
    }
}
impl<F> EventSink for F
where
    F: for<'a> Fn(&'a AgentEvent, &'a AgentState) -> BoxFuture<'a, Result<(), SubscriberError>>
        + Send
        + Sync,
{
    fn on_event<'a>(
        &'a self,
        event: &'a AgentEvent,
        state: &'a AgentState,
    ) -> BoxFuture<'a, Result<(), SubscriberError>> {
        self(event, state)
    }
}
