use crate::{
    AgentContext, AgentError, AgentErrorKind, AgentEvent, AgentLoopConfig, AgentMessage,
    AgentState, AgentTool, AgentToolResult, AgentTurnContext, BoxFuture, CancellationToken,
    EventSink, LoopOutcome, LoopResult, MessageStart, QueueSource, RequestContext, RequestUpdate,
    ToolCallContext, ToolCallDecision, ToolContext, ToolExecutionMode, ToolUpdateSink,
    TurnDecision, TurnOutcome,
    tool::{self, ToolUpdate},
};
use futures::{StreamExt, stream::FuturesUnordered};
use rpi_ai::{
    AssistantContent, AssistantMessage, Context, Message, RequestControl, StopReason,
    StreamErrorKind, ToolCall, ToolResultMessage,
};
use std::sync::{Arc, atomic::Ordering};
use tokio::sync::mpsc;

/// Runs new inputs against an application context without creating a persistent agent.
///
/// Observers receive the current state during each event. The return value only
/// includes newly committed messages; use an observer to retain hook replacements.
///
/// # Errors
/// Returns validation, generation, hook or subscriber failures with committed messages.
pub async fn agent_loop(
    messages: Vec<AgentMessage>,
    context: AgentContext,
    config: AgentLoopConfig,
    queues: &dyn QueueSource,
    cancellation: CancellationToken,
    events: &dyn EventSink,
) -> Result<LoopResult, AgentError> {
    let mut state = AgentState::new(context, &config);
    run(
        &mut state,
        config,
        Some(messages),
        queues,
        cancellation,
        events,
    )
    .await
}

/// Continues existing context, consuming queued input first if it ends in an assistant.
///
/// # Errors
/// Rejects empty history and assistant-ending history without queued input, and
/// returns validation, generation, hook or subscriber failures.
pub async fn agent_loop_continue(
    context: AgentContext,
    config: AgentLoopConfig,
    queues: &dyn QueueSource,
    cancellation: CancellationToken,
    events: &dyn EventSink,
) -> Result<LoopResult, AgentError> {
    let mut state = AgentState::new(context, &config);
    run(&mut state, config, None, queues, cancellation, events).await
}

struct RunningState<'a>(&'a mut AgentState);
impl Drop for RunningState<'_> {
    fn drop(&mut self) {
        self.0.is_running = false;
    }
}
pub(crate) async fn run(
    state: &mut AgentState,
    config: AgentLoopConfig,
    inputs: Option<Vec<AgentMessage>>,
    queues: &dyn QueueSource,
    cancellation: CancellationToken,
    events: &dyn EventSink,
) -> Result<LoopResult, AgentError> {
    if state.is_running {
        return Err(crate::error::invalid("agent is already running"));
    }
    if inputs.as_ref().is_some_and(Vec::is_empty) {
        return Err(crate::error::invalid(
            "prompt requires at least one message",
        ));
    }
    if inputs.is_none() && state.context.messages.is_empty() {
        return Err(crate::error::invalid("cannot continue empty history"));
    }
    tool::validate_tools(&state.context.tools)
        .map_err(|e| AgentError::new(AgentErrorKind::Tools(e)))?;
    state.is_running = true;
    state.error = None;
    let running = RunningState(state);
    let mut runtime = Runtime {
        state: running.0,
        config,
        queues,
        cancellation,
        events,
        new_messages: Vec::new(),
        delivery_failed: false,
        generation_active: false,
    };
    let result = runtime.drive(inputs).await;
    let mut result = result.map_err(|e| runtime.enrich(e));
    runtime.state.is_running = false;
    runtime.state.error = result.as_ref().err().cloned();
    if let Err(error) = runtime.emit(AgentEvent::AgentEnd(result.clone())).await {
        let error = runtime.enrich(error);
        runtime.state.error = Some(error.clone());
        result = Err(error);
    }
    result
}

struct Runtime<'a> {
    state: &'a mut AgentState,
    config: AgentLoopConfig,
    queues: &'a dyn QueueSource,
    cancellation: CancellationToken,
    events: &'a dyn EventSink,
    new_messages: Vec<AgentMessage>,
    delivery_failed: bool,
    generation_active: bool,
}
impl Runtime<'_> {
    fn enrich(&self, mut error: AgentError) -> AgentError {
        error.new_messages = self.new_messages.clone();
        error
    }
    async fn emit(&mut self, event: AgentEvent) -> Result<(), AgentError> {
        if self.delivery_failed {
            return Ok(());
        }
        if let Err(error) = self.events.on_event(&event, self.state).await {
            self.delivery_failed = true;
            return Err(self.enrich(AgentError::new(AgentErrorKind::Subscriber(error))));
        }
        Ok(())
    }
    async fn commit(&mut self, message: AgentMessage) -> Result<(), AgentError> {
        self.state.context.messages.push(message.clone());
        self.new_messages.push(message.clone());
        self.emit(AgentEvent::MessageEnd(message)).await
    }
    async fn append(&mut self, message: AgentMessage) -> Result<(), AgentError> {
        self.emit(AgentEvent::MessageStart(MessageStart::Complete(Box::new(
            message.clone(),
        ))))
        .await?;
        self.commit(message).await
    }
    fn turn_context(&self, outcome: TurnOutcome) -> AgentTurnContext {
        AgentTurnContext {
            context: self.state.context.clone(),
            outcome,
            new_messages: self.new_messages.clone(),
        }
    }
    fn update(&mut self, update: RequestUpdate) -> Result<(), AgentError> {
        if let Some(context) = update.context {
            tool::validate_tools(&context.tools)
                .map_err(|e| AgentError::new(AgentErrorKind::Tools(e)))?;
            self.state.context = context;
        }
        if let Some(model) = update.model {
            self.state.model = model;
        }
        if let Some(options) = update.options {
            self.state.options = options;
        }
        Ok(())
    }
    async fn drive(&mut self, inputs: Option<Vec<AgentMessage>>) -> Result<LoopResult, AgentError> {
        self.emit(AgentEvent::AgentStart).await?;
        let continuing = inputs.is_none();
        let mut inputs = inputs.unwrap_or_default();
        let mut steering_selected;
        if continuing
            && matches!(
                self.state
                    .context
                    .messages
                    .iter()
                    .rev()
                    .find_map(|m| match m {
                        AgentMessage::Model(m) => Some(m),
                        _ => None,
                    }),
                Some(Message::Assistant(_))
            )
        {
            inputs = self.queues.take_steering().await;
            steering_selected = !inputs.is_empty();
            if inputs.is_empty() {
                inputs = self.queues.take_follow_up().await;
            }
            if inputs.is_empty() {
                return Err(crate::error::invalid(
                    "assistant-ending history requires queued input",
                ));
            }
        } else {
            let steering = self.queues.take_steering().await;
            steering_selected = !steering.is_empty();
            inputs.extend(steering);
        }
        let mut previous = None;
        loop {
            if self.cancellation.is_cancelled() {
                return Ok(self.result(LoopOutcome::Cancelled));
            }
            if let Some(turn) = previous.take() {
                let update = self
                    .config
                    .hooks
                    .prepare_next_turn(turn, self.cancellation.clone())
                    .await
                    .map_err(|e| AgentError::new(AgentErrorKind::Hook(e)))?;
                self.update(update.request)?;
                inputs.extend(update.messages);
                if !steering_selected {
                    let steering = self.queues.take_steering().await;
                    inputs.extend(steering);
                }
            }
            let performed = self.turn(std::mem::take(&mut inputs)).await;
            let mut outcome = match performed {
                Ok(outcome) => outcome,
                Err(error) => {
                    let error = self.enrich(error);
                    self.state.error = Some(error.clone());
                    if self.generation_active {
                        self.generation_active = false;
                        let _ = self.emit(AgentEvent::MessageFailed(error.clone())).await;
                    }
                    TurnOutcome::Failed(error)
                }
            };
            let decision = match self
                .config
                .hooks
                .finish_turn(
                    self.turn_context(outcome.clone()),
                    self.cancellation.clone(),
                )
                .await
            {
                Ok(decision) => decision,
                Err(error) => {
                    let error = self.enrich(AgentError::new(AgentErrorKind::Hook(error)));
                    self.state.error = Some(error.clone());
                    outcome = TurnOutcome::Failed(error);
                    TurnDecision::End
                }
            };
            self.emit(AgentEvent::TurnEnd(outcome.clone())).await?;
            if let TurnOutcome::Failed(error) = outcome {
                return Err(error);
            }
            if self.cancellation.is_cancelled() || matches!(outcome, TurnOutcome::Cancelled { .. })
            {
                return Ok(self.result(LoopOutcome::Cancelled));
            }
            if decision == TurnDecision::End {
                return Ok(self.result(LoopOutcome::EndedByHook));
            }
            inputs = self.queues.take_steering().await;
            steering_selected = !inputs.is_empty();
            let tool_continuation = matches!(&outcome, TurnOutcome::Completed { tool_results, .. } if !tool_results.is_empty() && !tool_results.iter().all(|r| r.terminate));
            if inputs.is_empty() && !tool_continuation {
                inputs = self.queues.take_follow_up().await;
            }
            if inputs.is_empty() && !tool_continuation && decision != TurnDecision::Continue {
                return Ok(self.result(LoopOutcome::Completed));
            }
            previous = Some(self.turn_context(outcome));
        }
    }
    fn result(&self, outcome: LoopOutcome) -> LoopResult {
        LoopResult {
            new_messages: self.new_messages.clone(),
            outcome,
        }
    }
    async fn turn(&mut self, inputs: Vec<AgentMessage>) -> Result<TurnOutcome, AgentError> {
        self.emit(AgentEvent::TurnStart).await?;
        for input in inputs {
            self.append(input).await?;
        }
        let request = RequestContext {
            context: self.state.context.clone(),
            model: self.state.model.clone(),
            options: self.state.options.clone(),
        };
        let update = self
            .config
            .hooks
            .prepare_request(request, self.cancellation.clone())
            .await
            .map_err(|e| AgentError::new(AgentErrorKind::Hook(e)))?;
        self.update(update)?;
        let messages = self
            .config
            .hooks
            .transform_context(
                self.state.context.messages.clone(),
                self.cancellation.clone(),
            )
            .await
            .map_err(|e| AgentError::new(AgentErrorKind::Hook(e)))?;
        let messages = self
            .config
            .hooks
            .convert_to_llm(messages, self.cancellation.clone())
            .await
            .map_err(|e| AgentError::new(AgentErrorKind::Hook(e)))?;
        if self.cancellation.is_cancelled() {
            return Ok(TurnOutcome::Cancelled { partial: None });
        }
        let context = Context {
            system_prompt: self.state.context.system_prompt.clone(),
            messages,
            tools: self
                .state
                .context
                .tools
                .iter()
                .map(|t| t.declaration().clone())
                .collect(),
        };
        self.emit(AgentEvent::MessageStart(MessageStart::Assistant))
            .await?;
        self.generation_active = true;
        let mut stream = self
            .config
            .client
            .stream(
                &self.state.model,
                context,
                self.state.options.clone(),
                RequestControl {
                    cancellation: self.cancellation.clone(),
                    ..RequestControl::default()
                },
            )
            .map_err(|e| AgentError::new(AgentErrorKind::Request(e)))?;
        while let Some(event) = stream.next().await {
            match event {
                Ok(event) => self.emit(AgentEvent::MessageUpdate(event)).await?,
                Err(error) if error.kind() == StreamErrorKind::Cancelled => {
                    let agent_error =
                        self.enrich(AgentError::new(AgentErrorKind::Stream(error.clone())));
                    self.generation_active = false;
                    self.emit(AgentEvent::MessageFailed(agent_error)).await?;
                    return Ok(TurnOutcome::Cancelled {
                        partial: Some(error.into_partial()),
                    });
                }
                Err(error) => return Err(AgentError::new(AgentErrorKind::Stream(error))),
            }
        }
        let assistant = stream
            .finish()
            .await
            .map_err(|e| AgentError::new(AgentErrorKind::Stream(e)))?;
        let calls: Vec<_> = assistant
            .content
            .iter()
            .filter_map(|b| match b {
                AssistantContent::ToolCall(call) => Some(call.clone()),
                _ => None,
            })
            .collect();
        self.state
            .pending_tool_calls
            .extend(calls.iter().map(|c| c.id.clone()));
        self.generation_active = false;
        let commit_error = self
            .commit(AgentMessage::Model(Message::Assistant(assistant.clone())))
            .await
            .err();
        let (tool_results, error) = self.tools(&assistant, calls, commit_error).await;
        if let Some(error) = error {
            return Err(error);
        }
        Ok(TurnOutcome::Completed {
            assistant,
            tool_results,
        })
    }

    async fn tools(
        &mut self,
        assistant: &AssistantMessage,
        calls: Vec<ToolCall>,
        mut error: Option<AgentError>,
    ) -> (Vec<AgentToolResult>, Option<AgentError>) {
        if calls.is_empty() {
            return (Vec::new(), error);
        }
        let sequential = calls.iter().any(|c| {
            self.state
                .context
                .tools
                .iter()
                .find(|t| t.declaration().name == c.name)
                .and_then(|t| t.execution_mode())
                .unwrap_or(self.config.tool_execution)
                == ToolExecutionMode::Sequential
        });
        let (sender, mut updates) = mpsc::unbounded_channel();
        let mut running: FuturesUnordered<BoxFuture<'_, FinishedTool>> = FuturesUnordered::new();
        let mut results = vec![None; calls.len()];
        for (index, call) in calls.iter().enumerate() {
            if let Err(e) = self
                .emit(AgentEvent::ToolExecutionStart(call.clone()))
                .await
            {
                error.get_or_insert(e);
            }
            let prepared = if error.is_some() {
                Prepared::Result(AgentToolResult::error(
                    "tool skipped because the run failed",
                ))
            } else {
                self.prepare_tool(assistant, call).await
            };
            match prepared {
                Prepared::Failure(e) => {
                    let result = AgentToolResult::error(e.to_string());
                    error.get_or_insert(e);
                    self.finish_tool(index, call, result, &mut results, &mut error)
                        .await;
                }
                Prepared::Result(result) => {
                    self.finish_tool(index, call, result, &mut results, &mut error)
                        .await;
                }
                Prepared::Execute(tool, context) => {
                    let future = execute_tool(
                        index,
                        tool,
                        *context,
                        self.config.hooks.clone(),
                        self.cancellation.clone(),
                        sender.clone(),
                    );
                    running.push(Box::pin(future));
                    if sequential {
                        self.drain_tools(&mut running, &mut updates, &mut results, &mut error)
                            .await;
                    }
                }
            }
        }
        self.drain_tools(&mut running, &mut updates, &mut results, &mut error)
            .await;
        let mut ordered = Vec::with_capacity(calls.len());
        for (call, result) in calls.iter().zip(results) {
            let result =
                result.expect("every committed tool call is settled before history insertion");
            let message = AgentMessage::Model(Message::ToolResult(ToolResultMessage {
                tool_call_id: call.id.clone(),
                content: result.content.clone(),
                is_error: result.is_error,
            }));
            // History pairing must complete even after an observer has failed.
            let committed_count = self.new_messages.len();
            if let Err(e) = self.append(message.clone()).await {
                error.get_or_insert(e);
                if self.new_messages.len() == committed_count {
                    let _ = self.commit(message).await;
                }
            }
            ordered.push(result);
        }
        (ordered, error)
    }
    async fn prepare_tool(&self, assistant: &AssistantMessage, call: &ToolCall) -> Prepared {
        if self.cancellation.is_cancelled() {
            return Prepared::Result(AgentToolResult::error("tool cancelled before execution"));
        }
        if assistant.stop_reason == StopReason::Length {
            return Prepared::Result(AgentToolResult::error(
                "response reached its output limit; issue the complete tool call again",
            ));
        }
        let Some(tool) = self
            .state
            .context
            .tools
            .iter()
            .find(|t| t.declaration().name == call.name)
        else {
            return Prepared::Result(AgentToolResult::error(format!(
                "unknown tool: {}",
                call.name
            )));
        };
        let schema = match tool::compile_schema(tool.declaration()) {
            Ok(schema) => schema,
            Err(error) => return Prepared::Failure(AgentError::new(AgentErrorKind::Tools(error))),
        };
        if let Err(error) = schema.validate(&serde_json::Value::Object(call.arguments.clone())) {
            return Prepared::Result(AgentToolResult::error(format!(
                "invalid tool arguments: {error}"
            )));
        }
        let context = ToolCallContext {
            assistant: assistant.clone(),
            call: call.clone(),
            context: self.state.context.clone(),
        };
        match self
            .config
            .hooks
            .before_tool_call(context.clone(), self.cancellation.clone())
            .await
        {
            Ok(ToolCallDecision::Allow) => Prepared::Execute(tool.clone(), Box::new(context)),
            Ok(ToolCallDecision::Block { reason, terminate }) => {
                Prepared::Result(AgentToolResult {
                    terminate,
                    ..AgentToolResult::error(reason)
                })
            }
            Err(error) => Prepared::Failure(AgentError::new(AgentErrorKind::Hook(error))),
        }
    }
    async fn finish_tool(
        &mut self,
        index: usize,
        call: &ToolCall,
        result: AgentToolResult,
        results: &mut [Option<AgentToolResult>],
        error: &mut Option<AgentError>,
    ) {
        self.state.pending_tool_calls.remove(&call.id);
        results[index] = Some(result.clone());
        if let Err(e) = self
            .emit(AgentEvent::ToolExecutionEnd {
                call: call.clone(),
                result,
            })
            .await
        {
            error.get_or_insert(e);
        }
    }
    async fn drain_tools(
        &mut self,
        running: &mut FuturesUnordered<BoxFuture<'_, FinishedTool>>,
        updates: &mut mpsc::UnboundedReceiver<ToolUpdate>,
        results: &mut [Option<AgentToolResult>],
        error: &mut Option<AgentError>,
    ) {
        while !running.is_empty() {
            tokio::select! {
                Some(update) = updates.recv() => {
                    let delivered = if !update.active.load(Ordering::Acquire) { Err(crate::ToolError::new("tool progress outlet is closed")) }
                    else if self.delivery_failed { Err(crate::ToolError::new("event subscriber failed")) }
                    else {
                        match self.emit(AgentEvent::ToolExecutionUpdate { call: update.call, update: update.value }).await {
                            Ok(()) => Ok(()),
                            Err(e) => { let diagnostic = e.to_string(); error.get_or_insert(e); Err(crate::ToolError::new(diagnostic)) }
                        }
                    };
                    let _ = update.ack.send(delivered);
                }
                Some(finished) = running.next() => {
                    if let Some(e) = finished.error { error.get_or_insert(e); }
                    self.finish_tool(finished.index, &finished.call, finished.result, results, error).await;
                }
            }
        }
    }
}
enum Prepared {
    Result(AgentToolResult),
    Execute(Arc<dyn AgentTool>, Box<ToolCallContext>),
    Failure(AgentError),
}
struct FinishedTool {
    index: usize,
    call: ToolCall,
    result: AgentToolResult,
    error: Option<AgentError>,
}
struct ProgressGuard(ToolUpdateSink);
impl Drop for ProgressGuard {
    fn drop(&mut self) {
        self.0.close();
    }
}
async fn execute_tool(
    index: usize,
    tool: Arc<dyn AgentTool>,
    context: ToolCallContext,
    hooks: Arc<dyn crate::AgentHooks>,
    cancellation: CancellationToken,
    sender: mpsc::UnboundedSender<ToolUpdate>,
) -> FinishedTool {
    let call = context.call.clone();
    if cancellation.is_cancelled() {
        return FinishedTool {
            index,
            call,
            result: AgentToolResult::error("tool cancelled before execution"),
            error: None,
        };
    }
    let progress = ProgressGuard(ToolUpdateSink::new(sender, call.clone()));
    let result = tool
        .execute(
            call.clone(),
            ToolContext {
                cancellation: cancellation.clone(),
                on_update: progress.0.clone(),
            },
        )
        .await
        .unwrap_or_else(|e| AgentToolResult::error(e.to_string()));
    drop(progress);
    let (result, error) = match hooks.after_tool_call(context, result, cancellation).await {
        Ok(result) => (result, None),
        Err(error) => (
            AgentToolResult::error(error.to_string()),
            Some(AgentError::new(AgentErrorKind::Hook(error))),
        ),
    };
    FinishedTool {
        index,
        call,
        result,
        error,
    }
}
