use crate::{
    AgentContext, AgentMessage, AgentToolResult, BoxFuture, CancellationToken, HookError,
    TurnOutcome,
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
/// Updates applied only after another turn has been scheduled.
#[derive(Debug, Clone, Default)]
pub struct NextTurnUpdate {
    /// Persistent context, model or option replacements.
    pub request: RequestUpdate,
    /// Additional inputs to append with message events in the next turn.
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
/// Explicit scheduling override after a turn settles.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum TurnDecision {
    /// Use tools and queues to decide whether to continue.
    #[default]
    Default,
    /// Guarantee one next request, shared with any request already scheduled.
    Continue,
    /// End without consuming queued messages.
    End,
}
/// Settled turn plus application history for scheduling and preparation hooks.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct AgentTurnContext {
    /// Current persistent context.
    pub context: AgentContext,
    /// The settled model/tool result or failure.
    pub outcome: TurnOutcome,
    /// All messages committed during this run so far.
    pub new_messages: Vec<AgentMessage>,
}

/// A failed, uncommitted model generation eligible for an application retry policy.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ModelRetryContext {
    /// Generation failure and its diagnostic draft, never committed as an assistant.
    pub error: StreamError,
    /// Number of retries already performed for this model turn; initially zero.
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
    /// Decides whether to retry an uncommitted model stream after failed-turn events.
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
    /// Updates persistent context and request settings before every request.
    fn prepare_request(
        &self,
        _context: RequestContext,
        _cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<RequestUpdate, HookError>> {
        Box::pin(async { Ok(RequestUpdate::default()) })
    }
    /// Runs after turn settlement, including model errors and cancellation.
    fn finish_turn(
        &self,
        _context: AgentTurnContext,
        _cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<TurnDecision, HookError>> {
        Box::pin(async { Ok(TurnDecision::Default) })
    }
    /// Prepares a scheduled noninitial turn before its TurnStart event.
    fn prepare_next_turn(
        &self,
        _context: AgentTurnContext,
        _cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<NextTurnUpdate, HookError>> {
        Box::pin(async { Ok(NextTurnUpdate::default()) })
    }
}
/// Default hooks with no application policy.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoHooks;
impl AgentHooks for NoHooks {}
