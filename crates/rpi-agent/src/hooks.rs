use crate::{
    AgentContext, AgentMessage, AgentToolResult, BoxFuture, CancellationToken, HookError,
    StepOutcome,
};
use rpi_ai::{AssistantMessage, Message, Model, RequestOptions, StreamError, ToolCall};

/// Snapshot passed to request preparation.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct RequestContext {
    /// Current application context.
    pub context: AgentContext,
    /// Selected model.
    pub model: Model,
    /// Current request options.
    pub options: RequestOptions,
}
impl RequestContext {
    /// Combines application context with the model and generation options.
    pub fn new(context: AgentContext, model: Model, options: RequestOptions) -> Self {
        Self {
            context,
            model,
            options,
        }
    }
}
/// Explicit, persistent updates applied before a model request.
#[derive(Debug, Clone, Default)]
pub struct RequestUpdate {
    /// Replace the application context, including tools and history.
    pub context: Option<AgentContext>,
    /// Replace the selected model.
    pub model: Option<Model>,
    /// Replace all request options.
    pub options: Option<RequestOptions>,
}
/// Updates applied only after another step has been scheduled.
#[derive(Debug, Clone, Default)]
pub struct NextStepUpdate {
    /// Persistent context, model or option replacements.
    pub request: RequestUpdate,
    /// Additional inputs to append with message events in the next step.
    pub messages: Vec<AgentMessage>,
}
/// Tool policy context after successful schema validation.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ToolCallContext {
    /// Complete assistant that requested execution.
    pub assistant: AssistantMessage,
    /// Original invocation, whose arguments are schema-validated without coercion.
    pub call: ToolCall,
    /// Application context at the start of the batch.
    pub context: AgentContext,
}
/// Policy applied immediately before a validated tool can execute.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ToolCallDecision {
    /// Execute the tool.
    Allow,
    /// Produce an error tool result without executing.
    Block {
        /// Model-visible explanation.
        reason: String,
        /// Whether this result opts out of automatic continuation.
        terminate: bool,
    },
}

/// Converged tool batch context passed to [`AgentHooks::after_tool_batch`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ToolBatchContext {
    /// Complete assistant message that initiated this tool batch.
    pub assistant: AssistantMessage,
    /// Ordered tool invocations, aligned 1:1 with the `results` vector.
    pub calls: Vec<ToolCall>,
    /// Application context snapshot captured at the start of the tool batch.
    pub context: AgentContext,
}
impl ToolBatchContext {
    /// Combines the assistant message, ordered tool calls, and batch-start context snapshot.
    #[must_use]
    pub fn new(assistant: AssistantMessage, calls: Vec<ToolCall>, context: AgentContext) -> Self {
        Self {
            assistant,
            calls,
            context,
        }
    }
}
/// Explicit scheduling override after a step settles.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum StepDecision {
    /// Use tools and queues to decide whether to continue.
    #[default]
    Default,
    /// Guarantee one next request, shared with any request already scheduled.
    Continue,
    /// End without consuming queued messages.
    End,
}
/// Settled step plus application history for scheduling and preparation hooks.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct StepContext {
    /// One-based index of the settled step within the current run.
    pub step_index: usize,
    /// Current persistent context.
    pub context: AgentContext,
    /// The settled model/tool result or failure.
    pub outcome: StepOutcome,
    /// All messages committed during this run so far.
    pub new_messages: Vec<AgentMessage>,
}

/// A failed, uncommitted model generation eligible for an application retry policy.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ModelRetryContext {
    /// One-based index of the step whose model generation failed.
    pub step_index: usize,
    /// Generation failure and its diagnostic draft, never committed as an assistant.
    pub error: StreamError,
    /// Number of retries already performed within this step; initially zero.
    ///
    /// When a retry is approved, [`crate::AgentEvent::StepRetry`] emits
    /// `attempt = retries + 1`.
    pub retries: usize,
}

/// Policy for a failed model generation, independent of completed tool execution.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum ModelRetryDecision {
    /// No explicit policy; the core stops unless another composed hook requests retry.
    #[default]
    Default,
    /// Retry generation from committed history without repeating previous tools.
    Retry,
    /// End the run with the original generation failure.
    Stop,
}

/// Asynchronous policy extension points; implement only the hooks the application needs.
///
/// Futures run on the caller's task and receive the run's cancellation token.
/// Hook failures end the run after committed tool calls are settled. Hooks should
/// observe cancellation themselves when awaiting external work.
pub trait AgentHooks: Send + Sync + std::fmt::Debug {
    /// Decides whether to retry an uncommitted model stream after failed-step events.
    ///
    /// Request, subscriber, hook and tool errors never reach this hook. Policies
    /// should bound attempts and honor cancellation while waiting for backoff.
    fn retry_model(
        &self,
        _context: ModelRetryContext,
        _cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<ModelRetryDecision, HookError>> {
        Box::pin(async { Ok(ModelRetryDecision::Default) })
    }

    /// Builds a temporary application view without changing persistent history.
    fn transform_context(
        &self,
        messages: Vec<AgentMessage>,
        _cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<AgentMessage>, HookError>> {
        Box::pin(async move { Ok(messages) })
    }
    /// Converts the temporary view to SDK input; custom entries are omitted by default.
    fn convert_to_llm(
        &self,
        messages: Vec<AgentMessage>,
        _cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<Message>, HookError>> {
        Box::pin(async move {
            Ok(messages
                .into_iter()
                .filter_map(|m| match m {
                    AgentMessage::Model(m) => Some(m),
                    _ => None,
                })
                .collect())
        })
    }
    /// Allows or blocks a validated call before execution begins.
    fn before_tool_call(
        &self,
        _context: ToolCallContext,
        _cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<ToolCallDecision, HookError>> {
        Box::pin(async { Ok(ToolCallDecision::Allow) })
    }
    /// Replaces the result of an allowed execution, including execution errors.
    fn after_tool_call(
        &self,
        _context: ToolCallContext,
        result: AgentToolResult,
        _cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<AgentToolResult, HookError>> {
        Box::pin(async move { Ok(result) })
    }
    /// Transforms or folds the converged tool batch results in original call order before
    /// [`crate::ToolResultStage::Final`] facts, [`crate::AgentEvent::ToolExecutionEnd`] events,
    /// and history [`Message::ToolResult`] entries are committed.
    ///
    /// The returned vector must have the exact same length as `context.calls` (a mismatch fails
    /// the step as a [`HookError`]). Skipped when the batch has already failed or been cancelled.
    fn after_tool_batch(
        &self,
        _context: ToolBatchContext,
        results: Vec<AgentToolResult>,
        _cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<AgentToolResult>, HookError>> {
        Box::pin(async move { Ok(results) })
    }
    /// Updates persistent context and request settings before every request.
    fn prepare_request(
        &self,
        _context: RequestContext,
        _cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<RequestUpdate, HookError>> {
        Box::pin(async { Ok(RequestUpdate::default()) })
    }
    /// Runs after step settlement, including model errors and cancellation.
    fn finish_step(
        &self,
        _context: StepContext,
        _cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<StepDecision, HookError>> {
        Box::pin(async { Ok(StepDecision::Default) })
    }
    /// Prepares a scheduled noninitial step before its StepStart event.
    fn prepare_next_step(
        &self,
        _context: StepContext,
        _cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<NextStepUpdate, HookError>> {
        Box::pin(async { Ok(NextStepUpdate::default()) })
    }
}
/// Default hooks with no application policy.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoHooks;
impl AgentHooks for NoHooks {}
