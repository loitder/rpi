//! 一次 Run 可包含多步 Step；每步包含一次模型生成尝试（含步内瞬态重试）和可选的工具批次。
//!
//! 执行主线：入口校验 → RunStart → PreparingStep → Generating
//! → 可选的 ExecutingTools → FinishingStep → 下一步 PreparingStep 或结束 Run。
//! FinishingStep 先处理失败与取消，再按 steering、工具续步、follow-up、
//! hook 强制继续的顺序决定是否续步；模型流失败可经重试策略在同一步内回到 PreparingStep。
//!
//! AgentState 保存已提交历史；各阶段只携带推进所需的数据。
//! ExecutionSink 确认执行事实后才能推进，EventSink 则负责观察通知。
//! 取消或失败后仍须等待已启动工具收尾，再发送 RunEnd 并返回。

use crate::{
    Agent, AgentContext, AgentError, AgentErrorKind, AgentEvent, AgentHooks, AgentInput,
    AgentMessage, AgentState, AgentToolResult, BoxFuture, CancellationToken, EventSink,
    ExecutionFact, ExecutionSink, HookError, LoopOutcome, MessageStart, ModelRetryContext,
    ModelRetryDecision, RegisteredTool, RequestContext, RequestUpdate, RunResult, StepContext,
    StepDecision, StepOutcome, ToolBatchContext, ToolCallContext, ToolCallDecision, ToolContext,
    ToolExecutionMode, ToolResultStage, ToolScheduling, ToolUpdateSink,
    execution::Committer,
    tool::{self, ToolUpdate},
};
use futures::{StreamExt, stream::FuturesUnordered};
use rpi_ai::{
    AssistantContent, AssistantMessage, Context, Message, RequestControl, StopReason,
    StreamErrorKind, ToolCall, ToolResultMessage, Usage,
};
use std::{
    future::IntoFuture,
    sync::{Arc, atomic::Ordering},
};
use tokio::sync::mpsc;

/// Configures one run, borrowing its agent until the request is dropped or settled.
///
/// Creating a request does not change history, consume queues or emit events.
/// Await it to execute. After cancellation, keep awaiting so tools can settle.
#[must_use = "a request does nothing until awaited"]
pub struct AgentLoopRequest<'agent> {
    agent: &'agent mut Agent,
    inputs: Option<Vec<AgentMessage>>,
    cancellation: CancellationToken,
    events: &'agent dyn EventSink,
    hooks: Arc<dyn AgentHooks>,
    execution_sink: Arc<dyn ExecutionSink>,
}

impl std::fmt::Debug for AgentLoopRequest<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentLoopRequest")
            .field("agent", &self.agent)
            .field("inputs", &self.inputs)
            .field("cancellation", &self.cancellation)
            .field("hooks", &self.hooks)
            .field("execution_sink", &self.execution_sink)
            .finish_non_exhaustive()
    }
}

impl<'agent> AgentLoopRequest<'agent> {
    pub(crate) fn new(agent: &'agent mut Agent, input: AgentInput) -> Self {
        let hooks = agent.hooks.clone();
        Self {
            agent,
            inputs: Some(input.0),
            cancellation: CancellationToken::new(),
            events: &(),
            hooks,
            execution_sink: Arc::new(()),
        }
    }

    /// Sets the cancellation token for this run only.
    pub fn cancellation(mut self, cancellation: CancellationToken) -> Self {
        self.cancellation = cancellation;
        self
    }

    /// Borrows the observer for this run; notifications are awaited in order.
    pub fn events(mut self, events: &'agent dyn EventSink) -> Self {
        self.events = events;
        self
    }

    /// Replaces the default hook for this run without installing it on the agent.
    ///
    /// Context or setting updates explicitly returned by the hook still persist.
    pub fn hooks(mut self, hooks: Arc<dyn AgentHooks>) -> Self {
        self.hooks = hooks;
        self
    }

    /// Binds the single execution owner for this run; the default accepts all facts.
    pub fn execution_sink(mut self, sink: Arc<dyn ExecutionSink>) -> Self {
        self.execution_sink = sink;
        self
    }
}

impl<'agent> IntoFuture for AgentLoopRequest<'agent> {
    type Output = Result<RunResult, AgentError>;
    type IntoFuture = BoxFuture<'agent, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(AgentLoopDriver::agent_loop(self))
    }
}

// 即使调用方直接丢弃执行 future，也要释放运行标记；正常取消仍应继续 await 收尾。
struct RunningState<'a>(&'a mut AgentState);
impl Drop for RunningState<'_> {
    fn drop(&mut self) {
        self.0.is_running = false;
    }
}
/// 在运行启动前检查入口；拒绝请求时不消费队列、不修改状态，也不发送事件。
fn validate(state: &AgentState, inputs: Option<&[AgentMessage]>) -> Result<(), AgentError> {
    if state.is_running {
        return Err(crate::error::invalid("agent is already running"));
    }
    if inputs.is_some_and(|messages| messages.is_empty()) {
        return Err(crate::error::invalid(
            "prompt requires at least one message",
        ));
    }
    if inputs.is_none() && state.context.messages.is_empty() {
        return Err(crate::error::invalid("cannot continue empty history"));
    }
    tool::validate_tools(&state.context.tools)
        .map_err(|error| AgentError::new(AgentErrorKind::Tools(error)))
}

/// 选择首轮输入；以 assistant 结尾的历史必须先取得排队输入才能继续。
fn initial_inputs(
    state: &AgentState,
    inputs: Option<Vec<AgentMessage>>,
    queues: &crate::AgentHandle,
) -> Result<AgentLoopPreparation, AgentError> {
    let requires_input = inputs.is_none()
        && matches!(
            state
                .context
                .messages
                .iter()
                .rev()
                .find_map(|message| match message {
                    AgentMessage::Model(message) => Some(message),
                    _ => None,
                }),
            Some(Message::Assistant(_))
        );
    if !requires_input {
        return Ok(AgentLoopPreparation::Initial {
            inputs: inputs.unwrap_or_default(),
            poll_steering: true,
        });
    }
    // Assistant-ending continue must select input before the run can be valid.
    let mut inputs = queues.take_steering();
    if inputs.is_empty() {
        inputs = queues.take_follow_up();
        if inputs.is_empty() {
            return Err(crate::error::invalid(
                "assistant-ending history requires queued input",
            ));
        }
    }
    Ok(AgentLoopPreparation::Initial {
        inputs,
        poll_steering: false,
    })
}

/// 每个阶段返回下一阶段或终止结果，由唯一的驱动循环推进。
enum AgentLoopPhase {
    /// 选择输入、执行准备 hook，构造本步模型上下文。
    PreparingStep(AgentLoopPreparation),
    /// 消费模型流；完整回复提交后，按是否包含工具调用分流。
    Generating(Context),
    /// 执行或合成整批工具结果，等待已启动工具完成并补齐历史。
    ExecutingTools(Box<ToolBatch>),
    /// 收尾本步，决定重试、常规续步或结束整个 Run。
    FinishingStep(StepOutcome),
}

/// 区分步骤来源，避免重试重复消费输入，或续步重复读取已选中的 steering。
enum AgentLoopPreparation {
    /// 首步跳过 prepare_next_step；入口可能已经选好排队输入。
    Initial {
        inputs: Vec<AgentMessage>,
        // false 表示已在入口选好输入，本步不再补读 steering。
        poll_steering: bool,
    },
    /// 使用已提交历史重建请求；不追加输入、不读队列、不调用 prepare_next_step，且保持当前 step_index。
    Retry,
    /// 常规续步先调用 prepare_next_step，再追加选中输入和 hook 返回的消息。
    Next {
        inputs: Vec<AgentMessage>,
        previous: Box<StepContext>,
        // 尚未选中 steering 时，允许补读准备 hook 执行期间到达的指令。
        poll_steering: bool,
    },
}

enum AgentLoopTransition {
    Next(AgentLoopPhase),
    Terminal(Result<LoopOutcome, AgentError>),
}

struct ToolBatch {
    assistant: AssistantMessage,
    calls: Vec<ToolCall>,
    // An observer can fail after the assistant was accepted. Its calls still
    // need synthetic results, even though their implementations must not start.
    error: Option<AgentError>,
}

struct AgentLoopDriver<'a> {
    state: &'a mut AgentState,
    client: &'a rpi_ai::Client,
    tool_execution: ToolScheduling,
    hooks: Arc<dyn crate::AgentHooks>,
    queues: &'a crate::AgentHandle,
    cancellation: CancellationToken,
    events: &'a dyn EventSink,
    new_messages: Vec<AgentMessage>,
    delivery_failed: bool,
    step_count: usize,
    retry_count: usize,
    usage: Usage,
    commits: Committer,
}
impl AgentLoopDriver<'_> {
    /// 管理 Run 生命周期：先校验，再驱动阶段循环，最后统一更新状态和发送 RunEnd。
    async fn agent_loop(request: AgentLoopRequest<'_>) -> Result<RunResult, AgentError> {
        let AgentLoopRequest {
            agent,
            inputs,
            cancellation,
            events,
            hooks,
            execution_sink,
        } = request;
        let state = &mut agent.state;
        validate(state, inputs.as_deref())?;
        let preparation = initial_inputs(state, inputs, &agent.handle)?;
        state.is_running = true;
        state.error = None;
        let running = RunningState(state);
        let mut driver = AgentLoopDriver {
            state: running.0,
            client: &agent.client,
            tool_execution: agent.tool_scheduling,
            hooks,
            queues: &agent.handle,
            cancellation,
            events,
            new_messages: Vec::new(),
            delivery_failed: false,
            step_count: 0,
            retry_count: 0,
            usage: Usage::default(),
            commits: Committer::new(execution_sink),
        };
        let result = 'execution: {
            if let Err(error) = driver.emit(AgentEvent::RunStart).await {
                break 'execution Err(error);
            }
            let mut phase = AgentLoopPhase::PreparingStep(preparation);
            loop {
                let transition: AgentLoopTransition = match phase {
                    AgentLoopPhase::PreparingStep(plan) => driver.prepare_step(plan).await,
                    AgentLoopPhase::Generating(request) => driver.generate(request).await,
                    AgentLoopPhase::ExecutingTools(batch) => driver.execute_tools(*batch).await,
                    AgentLoopPhase::FinishingStep(outcome) => driver.finish_step(outcome).await,
                };
                match transition {
                    AgentLoopTransition::Next(next) => phase = next,
                    AgentLoopTransition::Terminal(result) => break 'execution result,
                }
            }
        };
        // Terminal 只结束阶段循环；所有出口仍在此补齐运行结果和 RunEnd。
        let mut result = result
            .map(|outcome| RunResult {
                new_messages: driver.new_messages.clone(),
                outcome,
                step_count: driver.step_count,
                usage: driver.usage.clone(),
            })
            .map_err(|error| driver.enrich(error));
        driver.state.is_running = false;
        driver.state.error = result.as_ref().err().cloned();
        if let Err(error) = driver.emit(AgentEvent::RunEnd(result.clone())).await
            && !matches!(&result, Err(error) if matches!(error.kind(), AgentErrorKind::Commit(_)))
        {
            let error = driver.enrich(error);
            driver.state.error = Some(error.clone());
            result = Err(error);
        }
        result
    }

    fn enrich(&self, mut error: AgentError) -> AgentError {
        error.new_messages = self.new_messages.clone();
        error
    }
    /// 观察者首次失败后停止投递，工具收尾和可靠提交仍由各阶段继续推进。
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
    /// 先由执行所有者确认，再写入历史，最后通知观察者；通知失败时消息已提交。
    async fn commit(&mut self, message: AgentMessage) -> Result<(), AgentError> {
        self.commits
            .commit(ExecutionFact::Message(&message))
            .await
            .map_err(|error| AgentError::new(AgentErrorKind::Commit(error)))?;
        if let AgentMessage::Model(Message::Assistant(assistant)) = &message {
            self.state
                .pending_tool_calls
                .extend(assistant.content.iter().filter_map(|block| match block {
                    AssistantContent::ToolCall(call) => Some(call.id.clone()),
                    _ => None,
                }));
        }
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
    fn step_context(&self, outcome: StepOutcome) -> StepContext {
        StepContext {
            step_index: self.step_count,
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
    fn failed_step(&mut self, error: AgentError) -> StepOutcome {
        let error = self.enrich(error);
        self.state.error = Some(error.clone());
        StepOutcome::Failed(error)
    }

    /// PreparingStep：按来源选择输入；StepStart 前退出直接结束 Run，之后退出需收尾本步。
    async fn prepare_step(&mut self, preparation: AgentLoopPreparation) -> AgentLoopTransition {
        let is_retry = matches!(preparation, AgentLoopPreparation::Retry);
        let inputs = match preparation {
            AgentLoopPreparation::Initial {
                mut inputs,
                poll_steering,
            } => {
                // Initial steering is consumed after RunStart, before cancellation.
                if poll_steering {
                    inputs.extend(self.queues.take_steering());
                }
                inputs
            }
            AgentLoopPreparation::Retry => Vec::new(),
            AgentLoopPreparation::Next {
                mut inputs,
                previous,
                poll_steering,
            } => {
                if self.cancellation.is_cancelled() {
                    return AgentLoopTransition::Terminal(Ok(LoopOutcome::Cancelled));
                }
                let update = match self
                    .hooks
                    .prepare_next_step(*previous, self.cancellation.clone())
                    .await
                {
                    Ok(update) => update,
                    Err(error) => {
                        return AgentLoopTransition::Terminal(Err(AgentError::new(
                            AgentErrorKind::Hook(error),
                        )));
                    }
                };
                if let Err(error) = self.update(update.request) {
                    return AgentLoopTransition::Terminal(Err(error));
                }
                inputs.extend(update.messages);
                if poll_steering {
                    inputs.extend(self.queues.take_steering());
                }
                inputs
            }
        };
        // Preparation before StepStart has no step lifecycle to finish.
        if self.cancellation.is_cancelled() {
            return AgentLoopTransition::Terminal(Ok(LoopOutcome::Cancelled));
        }
        if !is_retry {
            self.step_count = self.step_count.saturating_add(1);
        }
        let phase = match self.prepare_request(inputs).await {
            Ok(Some(request)) => AgentLoopPhase::Generating(request),
            Ok(None) => AgentLoopPhase::FinishingStep(StepOutcome::Cancelled { partial: None }),
            Err(error) => AgentLoopPhase::FinishingStep(self.failed_step(error)),
        };
        AgentLoopTransition::Next(phase)
    }

    /// 开始本步并提交输入，随后执行请求准备、上下文变换和模型消息转换。
    /// 返回 None 表示准备期间取消，此时本步已开始，仍需进入 FinishingStep。
    async fn prepare_request(
        &mut self,
        inputs: Vec<AgentMessage>,
    ) -> Result<Option<Context>, AgentError> {
        self.emit(AgentEvent::StepStart {
            step_index: self.step_count,
        })
        .await?;
        for input in inputs {
            self.append(input).await?;
        }
        let request = RequestContext {
            context: self.state.context.clone(),
            model: self.state.model.clone(),
            options: self.state.options.clone(),
        };
        let update = self
            .hooks
            .prepare_request(request, self.cancellation.clone())
            .await
            .map_err(|e| AgentError::new(AgentErrorKind::Hook(e)))?;
        self.update(update)?;
        // prepare_request 的显式更新持久写回 state；后续两步只构造本次请求的消息副本。
        let messages = self
            .hooks
            .transform_context(
                self.state.context.messages.clone(),
                self.cancellation.clone(),
            )
            .await
            .map_err(|e| AgentError::new(AgentErrorKind::Hook(e)))?;
        let messages = self
            .hooks
            .convert_to_llm(messages, self.cancellation.clone())
            .await
            .map_err(|e| AgentError::new(AgentErrorKind::Hook(e)))?;
        if self.cancellation.is_cancelled() {
            return Ok(None);
        }
        Ok(Some(Context {
            system: self.state.context.system.clone(),
            messages,
            tools: self
                .state
                .context
                .tools
                .iter()
                .map(|t| t.declaration().clone())
                .collect(),
            cache: self.state.context.cache.clone(),
        }))
    }

    /// Generating：完整 assistant 回复才能进入历史并触发工具；失败草稿仅用于诊断。
    async fn generate(&mut self, request: Context) -> AgentLoopTransition {
        if let Err(error) = self
            .emit(AgentEvent::MessageStart(MessageStart::Assistant))
            .await
        {
            return AgentLoopTransition::Next(AgentLoopPhase::FinishingStep(
                self.failed_step(error),
            ));
        }
        let assistant = match self.receive_assistant(request).await {
            Ok(assistant) => assistant,
            Err(error) => {
                let cancelled = matches!(error.kind(), AgentErrorKind::Stream(stream)
                    if stream.kind() == StreamErrorKind::Cancelled);
                let error = self.enrich(error);
                if !cancelled {
                    self.state.error = Some(error.clone());
                }
                let notification = self.emit(AgentEvent::MessageFailed(error.clone())).await;
                let outcome = if cancelled {
                    match notification {
                        Ok(()) => StepOutcome::Cancelled {
                            partial: error.partial().cloned(),
                        },
                        Err(error) => self.failed_step(error),
                    }
                } else {
                    StepOutcome::Failed(error)
                };
                return AgentLoopTransition::Next(AgentLoopPhase::FinishingStep(outcome));
            }
        };
        let calls: Vec<_> = assistant
            .content
            .iter()
            .filter_map(|block| match block {
                AssistantContent::ToolCall(call) => Some(call.clone()),
                _ => None,
            })
            .collect();
        // 区分提交屏障失败与提交后的通知失败：前者不执行工具，后者仍须补齐工具结果。
        let committed_count = self.new_messages.len();
        let error = self
            .commit(AgentMessage::Model(Message::Assistant(assistant.clone())))
            .await
            .err();
        if self.new_messages.len() == committed_count {
            return AgentLoopTransition::Next(AgentLoopPhase::FinishingStep(self.failed_step(
                error.expect("failed execution barrier prevented assistant insertion"),
            )));
        }
        if calls.is_empty() {
            let outcome = match error {
                Some(error) => self.failed_step(error),
                None => StepOutcome::Completed {
                    assistant,
                    tool_results: Vec::new(),
                },
            };
            AgentLoopTransition::Next(AgentLoopPhase::FinishingStep(outcome))
        } else {
            AgentLoopTransition::Next(AgentLoopPhase::ExecutingTools(Box::new(ToolBatch {
                assistant,
                calls,
                error,
            })))
        }
    }

    /// 转发流增量供观察，最终由 finish 验证并取得完整消息；此处不写历史。
    async fn receive_assistant(
        &mut self,
        context: Context,
    ) -> Result<AssistantMessage, AgentError> {
        let mut stream = self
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
            let event = event.map_err(|error| AgentError::new(AgentErrorKind::Stream(error)))?;
            self.emit(AgentEvent::MessageUpdate(event)).await?;
        }
        stream
            .finish()
            .await
            .map_err(|error| AgentError::new(AgentErrorKind::Stream(error)))
    }

    /// FinishingStep：检查提交失败 → finish hook → 累加用量 → StepEnd → 失败/取消判断 → 续步选择。
    async fn finish_step(&mut self, mut outcome: StepOutcome) -> AgentLoopTransition {
        // A failed barrier bypasses policy, step notifications and retries. The
        // ExecutingTools phase has already awaited every started implementation.
        if let Some(error) = self.commits.failure().await {
            return AgentLoopTransition::Terminal(Err(AgentError::new(AgentErrorKind::Commit(
                error,
            ))));
        }
        let decision = match self
            .hooks
            .finish_step(
                self.step_context(outcome.clone()),
                self.cancellation.clone(),
            )
            .await
        {
            Ok(decision) => decision,
            Err(error) => {
                outcome = self.failed_step(AgentError::new(AgentErrorKind::Hook(error)));
                StepDecision::End
            }
        };
        if let StepOutcome::Completed { assistant, .. } = &outcome {
            self.usage.accumulate(&assistant.usage);
        }
        if let Err(error) = self
            .emit(AgentEvent::StepEnd {
                step_index: self.step_count,
                outcome: outcome.clone(),
            })
            .await
        {
            return AgentLoopTransition::Terminal(Err(error));
        }
        if let StepOutcome::Failed(error) = outcome {
            return self.failed_decision(error, decision).await;
        }
        self.retry_count = 0;
        if self.cancellation.is_cancelled() || matches!(outcome, StepOutcome::Cancelled { .. }) {
            return AgentLoopTransition::Terminal(Ok(LoopOutcome::Cancelled));
        }
        if decision == StepDecision::End {
            return AgentLoopTransition::Terminal(Ok(LoopOutcome::EndedByHook));
        }
        // 优先级：steering > 工具自动续步 > follow-up > hook 强制继续。
        // 工具结果已在历史中，工具续步无需追加输入；仅当所有结果都 terminate 才停止自动续步。
        let mut inputs = self.queues.take_steering();
        let poll_steering = inputs.is_empty();
        let tool_continuation = matches!(&outcome, StepOutcome::Completed { tool_results, .. }
            if !tool_results.is_empty() && !tool_results.iter().all(|result| result.terminate));
        if inputs.is_empty() && !tool_continuation {
            inputs = self.queues.take_follow_up();
        }
        if inputs.is_empty() && !tool_continuation && decision != StepDecision::Continue {
            return AgentLoopTransition::Terminal(Ok(LoopOutcome::Completed));
        }
        AgentLoopTransition::Next(AgentLoopPhase::PreparingStep(AgentLoopPreparation::Next {
            inputs,
            previous: Box::new(self.step_context(outcome)),
            poll_steering,
        }))
    }

    /// 失败步只能按约定转为取消，或由 retry_model 允许重试模型流；Continue 不能抹掉错误。
    async fn failed_decision(
        &mut self,
        error: AgentError,
        decision: StepDecision,
    ) -> AgentLoopTransition {
        if self.cancellation.is_cancelled()
            && matches!(
                error.kind(),
                AgentErrorKind::Hook(_) | AgentErrorKind::Stream(_)
            )
        {
            return AgentLoopTransition::Terminal(Ok(LoopOutcome::Cancelled));
        }
        if decision != StepDecision::End
            && let AgentErrorKind::Stream(stream) = error.kind()
        {
            let retry = match self
                .hooks
                .retry_model(
                    ModelRetryContext {
                        step_index: self.step_count,
                        error: stream.clone(),
                        retries: self.retry_count,
                    },
                    self.cancellation.clone(),
                )
                .await
            {
                Ok(retry) => retry,
                Err(error) => {
                    return AgentLoopTransition::Terminal(Err(AgentError::new(
                        AgentErrorKind::Hook(error),
                    )));
                }
            };
            if self.cancellation.is_cancelled() {
                return AgentLoopTransition::Terminal(Ok(LoopOutcome::Cancelled));
            }
            if retry == ModelRetryDecision::Retry {
                self.retry_count = self.retry_count.saturating_add(1);
                if let Err(error) = self
                    .emit(AgentEvent::StepRetry {
                        step_index: self.step_count,
                        attempt: self.retry_count,
                        error: stream.clone(),
                    })
                    .await
                {
                    return AgentLoopTransition::Terminal(Err(error));
                }
                // 失败步已发 StepEnd；步内重试重新发 StepStart（保持同一 step_index），不重放已提交输入或工具。
                self.state.error = None;
                return AgentLoopTransition::Next(AgentLoopPhase::PreparingStep(
                    AgentLoopPreparation::Retry,
                ));
            }
        }
        AgentLoopTransition::Terminal(Err(error))
    }

    /// ExecutingTools：整批结算完毕后才交给 FinishingStep，错误也不能提前丢下已启动工具。
    async fn execute_tools(&mut self, batch: ToolBatch) -> AgentLoopTransition {
        let (tool_results, error) = self.tools(&batch.assistant, batch.calls, batch.error).await;
        let outcome = match error {
            Some(error) => self.failed_step(error),
            None => StepOutcome::Completed {
                assistant: batch.assistant,
                tool_results,
            },
        };
        AgentLoopTransition::Next(AgentLoopPhase::FinishingStep(outcome))
    }

    /// 调度整批调用，以原始下标收集结果；整批汇合后执行 `after_tool_batch`，
    /// 再严格按原始调用顺序依次提交 `Final`、广播 `ToolExecutionEnd` 并追加 `ToolResult` 历史。
    async fn tools(
        &mut self,
        assistant: &AssistantMessage,
        calls: Vec<ToolCall>,
        mut error: Option<AgentError>,
    ) -> (Vec<AgentToolResult>, Option<AgentError>) {
        if calls.is_empty() {
            return (Vec::new(), error);
        }
        let batch_context_snapshot = self.state.context.clone();
        // 任一工具要求顺序执行时，整个批次串行，避免与其他工具的副作用交错。
        let sequential = match self.tool_execution {
            ToolScheduling::Sequential => true,
            ToolScheduling::PerTool(default) => calls.iter().any(|c| {
                self.state
                    .context
                    .tools
                    .iter()
                    .find(|t| t.declaration().name == c.name)
                    .and_then(|t| t.execution_mode())
                    .unwrap_or(default)
                    == ToolExecutionMode::Sequential
            }),
        };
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
            // 批次失败后不启动后续实现，仍为剩余调用合成结果以完成配对。
            let prepared = if error.is_some() {
                PreparedTool::Result(AgentToolResult::error(
                    "tool skipped because the run failed",
                ))
            } else {
                self.prepare_tool(assistant, call, &batch_context_snapshot)
                    .await
            };
            match prepared {
                PreparedTool::Failure(e) => {
                    let result = AgentToolResult::error(e.to_string());
                    error.get_or_insert(e);
                    self.collect_tool_result(index, call, result, &mut results);
                }
                PreparedTool::Result(result) => {
                    self.collect_tool_result(index, call, result, &mut results);
                }
                PreparedTool::Execute(tool, context) => {
                    let future = execute_tool(
                        index,
                        tool,
                        *context,
                        self.hooks.clone(),
                        self.commits.clone(),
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
        // 即使取消或已有错误，也要等待所有已启动任务，并处理其进度与单工具结果。
        self.drain_tools(&mut running, &mut updates, &mut results, &mut error)
            .await;

        let mut ordered_results: Vec<AgentToolResult> = results
            .into_iter()
            .map(|result| {
                result.expect("every committed tool call is collected before batch settlement")
            })
            .collect();

        // 整批工具汇合完成后、任何 Final 提交与 ToolExecutionEnd 发出前，给上层单点聚合折叠窗口；
        // 取消或已发生致命错误时跳过批次钩子，直接按收集结果完成配对收尾。
        if error.is_none()
            && !self.cancellation.is_cancelled()
            && self.commits.failure().await.is_none()
        {
            let batch_ctx =
                ToolBatchContext::new(assistant.clone(), calls.clone(), batch_context_snapshot);
            match self
                .hooks
                .after_tool_batch(
                    batch_ctx,
                    ordered_results.clone(),
                    self.cancellation.clone(),
                )
                .await
            {
                Ok(updated) if updated.len() == calls.len() => {
                    ordered_results = updated;
                }
                Ok(updated) => {
                    let mismatch = HookError::new(format!(
                        "after_tool_batch returned {} results for {} tool calls",
                        updated.len(),
                        calls.len()
                    ));
                    error.get_or_insert_with(|| AgentError::new(AgentErrorKind::Hook(mismatch)));
                }
                Err(hook_err) => {
                    error.get_or_insert_with(|| AgentError::new(AgentErrorKind::Hook(hook_err)));
                }
            }
        }

        let mut ordered = Vec::with_capacity(calls.len());
        for (call, result) in calls.iter().zip(ordered_results) {
            match self
                .commits
                .commit(ExecutionFact::ToolResult {
                    call,
                    result: &result,
                    stage: ToolResultStage::Final,
                })
                .await
            {
                Ok(()) => {
                    if let Err(e) = self
                        .emit(AgentEvent::ToolExecutionEnd {
                            call: call.clone(),
                            result: result.clone(),
                        })
                        .await
                    {
                        error.get_or_insert(e);
                    }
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
                }
                Err(e) => {
                    error.get_or_insert_with(|| AgentError::new(AgentErrorKind::Commit(e)));
                }
            }
            ordered.push(result);
        }
        (ordered, error)
    }
    /// 依次检查取消、回复截断、工具注册、参数和执行前 hook。
    /// 普通拒绝转成工具结果供模型读取；配置或 hook 故障则使整轮失败。
    async fn prepare_tool(
        &self,
        assistant: &AssistantMessage,
        call: &ToolCall,
        batch_context_snapshot: &AgentContext,
    ) -> PreparedTool {
        if self.cancellation.is_cancelled() {
            return PreparedTool::Result(AgentToolResult::error("tool cancelled before execution"));
        }
        if assistant.stop_reason == StopReason::Length {
            return PreparedTool::Result(AgentToolResult::error(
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
            return PreparedTool::Result(AgentToolResult::error(format!(
                "unknown tool: {}",
                call.name
            )));
        };
        let schema = match tool::compile_schema(tool.declaration()) {
            Ok(schema) => schema,
            Err(error) => {
                return PreparedTool::Failure(AgentError::new(AgentErrorKind::Tools(error)));
            }
        };
        if let Err(error) = schema.validate(&serde_json::Value::Object(call.arguments.clone())) {
            return PreparedTool::Result(AgentToolResult::error(format!(
                "invalid tool arguments: {error}"
            )));
        }
        let context = ToolCallContext {
            assistant: assistant.clone(),
            call: call.clone(),
            context: batch_context_snapshot.clone(),
        };
        match self
            .hooks
            .before_tool_call(context.clone(), self.cancellation.clone())
            .await
        {
            Ok(ToolCallDecision::Allow) => PreparedTool::Execute(tool.clone(), Box::new(context)),
            Ok(ToolCallDecision::Block { reason, terminate }) => {
                PreparedTool::Result(AgentToolResult {
                    terminate,
                    ..AgentToolResult::error(reason)
                })
            }
            Err(error) => PreparedTool::Failure(AgentError::new(AgentErrorKind::Hook(error))),
        }
    }
    /// 收集单个已完成或合成的工具结果，暂不提交 `Final` 或发出 `ToolExecutionEnd`，
    /// 等待整批工具汇合经过 `after_tool_batch` 后按原始调用顺序统一结算。
    fn collect_tool_result(
        &mut self,
        index: usize,
        call: &ToolCall,
        result: AgentToolResult,
        results: &mut [Option<AgentToolResult>],
    ) {
        self.state.pending_tool_calls.remove(&call.id);
        results[index] = Some(result);
    }
    /// 同时轮询工具任务和进度通道；进度发送方等待 ack，不能只等待工具完成。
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
                    self.collect_tool_result(finished.index, &finished.call, finished.result, results);
                }
            }
        }
    }
}
enum PreparedTool {
    /// 调用被跳过或拒绝，直接使用合成结果，不进入工具实现。
    Result(AgentToolResult),
    Execute(RegisteredTool, Box<ToolCallContext>),
    /// 除了给当前调用补结果，还需停止本轮后续的新工具执行。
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
/// 单个真实调用：提交 ToolStarted → 执行实现 → 提交 Raw → after_tool_call。
/// 返回后由驱动器统一提交 Final；每道屏障失败都阻止其后的操作。
async fn execute_tool(
    index: usize,
    tool: RegisteredTool,
    context: ToolCallContext,
    hooks: Arc<dyn crate::AgentHooks>,
    commits: Committer,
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
    if let Err(error) = commits.commit(ExecutionFact::ToolStarted(&call)).await {
        return FinishedTool {
            index,
            call,
            result: AgentToolResult::error(error.to_string()),
            error: Some(AgentError::new(AgentErrorKind::Commit(error))),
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
    if let Err(error) = commits
        .commit(ExecutionFact::ToolResult {
            call: &call,
            result: &result,
            stage: ToolResultStage::Raw,
        })
        .await
    {
        return FinishedTool {
            index,
            call,
            result,
            error: Some(AgentError::new(AgentErrorKind::Commit(error))),
        };
    }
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

#[cfg(test)]
mod tests {
    use crate::{
        Agent, AgentEvent, AgentLoopRequest, AgentMessage, AgentState, BoxFuture, EventSink,
        SubscriberError,
    };
    use rpi_ai::{
        ApiKind, Auth, BlockKind, Client, ContentDelta, Message, Model, ProviderOptions,
        StopReason, UserContent, UserMessage,
        api::scripted::{ScriptStep, ScriptedAdapter},
        stream::AdapterEvent,
    };
    use std::sync::Mutex;

    fn user(text: &str) -> AgentMessage {
        Message::User(UserMessage {
            content: vec![UserContent::Text(text.into())],
        })
        .into()
    }

    fn continuation(agent: &mut Agent) -> AgentLoopRequest<'_> {
        let mut request = agent.prompt(Vec::<AgentMessage>::new());
        request.inputs = None;
        request
    }

    #[derive(Default)]
    struct Recorder(Mutex<Vec<AgentEvent>>);
    impl EventSink for Recorder {
        fn on_event<'a>(
            &'a self,
            event: &'a AgentEvent,
            _: &'a AgentState,
        ) -> BoxFuture<'a, Result<(), SubscriberError>> {
            Box::pin(async move {
                self.0.lock().unwrap().push(event.clone());
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn internal_context_start_validates_before_run_and_preserves_queue_priority() {
        let script: Vec<_> = [
            AdapterEvent::BlockStart {
                index: 0,
                kind: BlockKind::Text,
            },
            AdapterEvent::BlockDelta {
                index: 0,
                delta: ContentDelta::Text("reply".into()),
            },
            AdapterEvent::BlockEnd {
                index: 0,
                replay: None,
            },
            AdapterEvent::Done {
                reason: StopReason::Stop,
            },
        ]
        .into_iter()
        .map(ScriptStep::Event)
        .collect();
        let adapter = ScriptedAdapter::new(ApiKind::OpenAiChat, vec![script; 4]);
        let model = Model::new("offline", "test", ApiKind::OpenAiChat);
        let client = Client::builder()
            .provider(ProviderOptions::new(
                "offline",
                "http://localhost/v1",
                Auth::None,
            ))
            .model(model.clone())
            .adapter(adapter.clone())
            .build()
            .unwrap();
        let mut agent = Agent::new(crate::AgentOptions::new(client, model)).unwrap();
        let recorder = Recorder::default();
        assert!(continuation(&mut agent).events(&recorder).await.is_err());
        assert!(recorder.0.lock().unwrap().is_empty());
        agent.replace_messages(vec![user("old")]);
        let result = continuation(&mut agent).events(&recorder).await.unwrap();
        assert_eq!(result.new_messages.len(), 1);
        assert!(matches!(
            result.new_messages[0],
            AgentMessage::Model(Message::Assistant(_))
        ));
        assert!(!recorder.0.lock().unwrap().iter().any(
            |event| matches!(event, AgentEvent::MessageEnd(message) if message == &user("old"))
        ));
        let delivered = recorder.0.lock().unwrap().len();
        let history = agent.state().context().messages().to_vec();
        assert!(continuation(&mut agent).events(&recorder).await.is_err());
        assert_eq!(recorder.0.lock().unwrap().len(), delivered);
        assert_eq!(agent.state().context().messages(), history);
        assert!(agent.state().error().is_none());
        assert!(!agent.state().is_running());

        agent.handle().steer(user("steering"));
        agent.handle().follow_up(user("follow-up"));
        struct SteerAtStart(crate::AgentHandle);
        impl EventSink for SteerAtStart {
            fn on_event<'a>(
                &'a self,
                event: &'a AgentEvent,
                _: &'a AgentState,
            ) -> BoxFuture<'a, Result<(), SubscriberError>> {
                Box::pin(async move {
                    if matches!(event, AgentEvent::RunStart) {
                        self.0.steer(user("late steering"));
                    }
                    Ok(())
                })
            }
        }
        let observer = SteerAtStart(agent.handle());
        let result = continuation(&mut agent).events(&observer).await.unwrap();
        assert_eq!(result.new_messages.len(), 6);
        assert_eq!(result.new_messages[0], user("steering"));
        assert_eq!(result.new_messages[2], user("late steering"));
        assert_eq!(result.new_messages[4], user("follow-up"));
        assert_eq!(adapter.requests()[1].context.messages.len(), 3);
        assert_eq!(adapter.calls(), 4);
    }
}
