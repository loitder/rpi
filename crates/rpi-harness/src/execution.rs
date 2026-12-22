//! Per-run Core execution, `RunInputTracker` queue correlation, and bounded requests to the owning session.

use crate::{
    SessionError, WorkspaceOptions,
    context::govern::{CompactionPlan, OverflowController},
    display::{DisplayAdapter, StreamingState},
    policy::SessionPolicy,
    run_policy::RunPolicy,
};
use rpi_agent::{
    Agent, AgentContext, AgentError, AgentHandle, AgentMessage, AgentOptions, AgentToolResult,
    BoxFuture, CancellationToken, ExecutionCommitError, ExecutionFact, ExecutionSink,
    ModelRetryDecision, RequestContext, RequestUpdate, RunResult, ToolResultStage, ToolScheduling,
};
use rpi_ai::{Client, Message, Model, RequestOptions, ToolCall};
use rpi_protocol::{
    ApiErrorBody, InputDelivery, ItemId, RunId, ServerEventPayload, SessionId, StepFinishReason,
    StepStatus, ToolOrigin, Usage,
};
use rpi_session::StepContextSummary;
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex, atomic::AtomicU64},
};
use tokio::sync::{broadcast, mpsc, oneshot};

pub(crate) const REQUEST_CAPACITY: usize = 64;

/// Tracks accepted prompt, steering, follow-up, and hook-injected synthetic user messages in exact
/// `rpi-agent` dequeue order without custom message envelope wrappers.
#[derive(Debug, Default)]
pub(crate) struct RunInputTracker {
    steering: VecDeque<String>,
    follow_up: VecDeque<String>,
    in_flight: VecDeque<Option<String>>,
}

impl RunInputTracker {
    pub fn with_initial_prompt(prompt_id: String) -> Self {
        let mut in_flight = VecDeque::with_capacity(2);
        in_flight.push_back(Some(prompt_id));
        Self {
            steering: VecDeque::new(),
            follow_up: VecDeque::new(),
            in_flight,
        }
    }

    pub fn push_queued(&mut self, delivery: InputDelivery, input_id: String) {
        match delivery {
            InputDelivery::Steer => self.steering.push_back(input_id),
            InputDelivery::FollowUp | InputDelivery::Prompt => self.follow_up.push_back(input_id),
        }
    }

    pub fn sync_from_handle(&mut self, handle: &AgentHandle) {
        let pending = handle.pending();
        while self.steering.len() > pending.steering_len() {
            if let Some(id) = self.steering.pop_front() {
                self.in_flight.push_back(Some(id));
            }
        }
        while self.follow_up.len() > pending.follow_up_len() {
            if let Some(id) = self.follow_up.pop_front() {
                self.in_flight.push_back(Some(id));
            }
        }
    }

    pub fn record_synthetic_users(&mut self, count: usize) {
        for _ in 0..count {
            self.in_flight.push_back(None);
        }
    }

    pub fn clear_unconsumed(&mut self, handle: &AgentHandle) {
        self.sync_from_handle(handle);
        handle.clear();
        self.steering.clear();
        self.follow_up.clear();
    }

    pub fn pop_next_user_input_id(&mut self, handle: &AgentHandle) -> Option<String> {
        self.sync_from_handle(handle);
        self.in_flight.pop_front().flatten()
    }
}

#[derive(Debug, Clone)]
pub(crate) struct StepEndReport {
    pub step_index: usize,
    pub status: StepStatus,
    pub finish_reason: StepFinishReason,
    pub usage: Usage,
    pub may_retry: bool,
    pub model_duration_ms: Option<u64>,
    pub tool_duration_ms: Option<u64>,
}

#[derive(Debug, Clone)]
pub(crate) enum CommitFact {
    Message(AgentMessage),
    ToolStarted(ToolCall),
    ToolResult {
        call: ToolCall,
        result: AgentToolResult,
        stage: ToolResultStage,
    },
}

#[derive(Debug, Clone)]
pub(crate) enum PrepareStepOutcome {
    Ready(RequestContext),
    NeedCompaction {
        plan: Box<CompactionPlan>,
        client: Client,
        model: Model,
        compact_at_tokens: u64,
    },
}

#[derive(Debug, Clone)]
pub(crate) enum OverflowAction {
    RetryAfterLevel1Prune,
    RunLevel2Compact {
        plan: Box<CompactionPlan>,
        client: Client,
        model: Model,
        tokens_before: u64,
        usable_input: Option<u64>,
    },
}

pub(crate) type Reply<T> = oneshot::Sender<Result<T, SessionError>>;

pub(crate) enum Request {
    Authorize {
        run_id: RunId,
        call: ToolCall,
        registration: rpi_agent::RegisteredTool,
        reply: Reply<rpi_agent::ToolCallDecision>,
    },
    Start {
        run_id: RunId,
        reply: Reply<()>,
    },
    StepStarted {
        run_id: RunId,
        step_index: usize,
        model_id: String,
        reply: Reply<()>,
    },
    StepRetrying {
        run_id: RunId,
        step_index: usize,
        attempt: usize,
        error: ApiErrorBody,
        reply: Reply<()>,
    },
    StepEnded {
        run_id: RunId,
        report: StepEndReport,
        reply: Reply<()>,
    },
    Commit {
        run_id: RunId,
        fact: CommitFact,
        reply: Reply<()>,
    },
    Check {
        run_id: RunId,
        reply: Reply<()>,
    },
    PrepareStep {
        run_id: RunId,
        reply: Reply<PrepareStepOutcome>,
    },
    CommitCompaction {
        run_id: RunId,
        plan: Box<CompactionPlan>,
        summary: String,
        compact_at_tokens: Option<u64>,
        reply: Reply<()>,
    },
    SnapshotRequestContext {
        run_id: RunId,
        reply: Reply<RequestContext>,
    },
    PersistHookUpdate {
        run_id: RunId,
        base: Box<RequestContext>,
        update: Box<RequestUpdate>,
        refresh_prepared_step: bool,
        reply: Reply<RequestUpdate>,
    },
    RecordSyntheticUsers {
        run_id: RunId,
        count: usize,
        reply: Reply<()>,
    },
    StageARecheck {
        run_id: RunId,
        call: ToolCall,
        result: AgentToolResult,
        reply: Reply<AgentToolResult>,
    },
    StageBFold {
        run_id: RunId,
        calls: Vec<ToolCall>,
        results: Vec<AgentToolResult>,
        reply: Reply<Vec<AgentToolResult>>,
    },
    StepOverflowRetries {
        run_id: RunId,
        reply: Reply<usize>,
    },
    BeginOverflowRecovery {
        run_id: RunId,
        reply: Reply<OverflowAction>,
    },
    FinishOverflowLevel2 {
        run_id: RunId,
        plan: Box<CompactionPlan>,
        summary_result: Result<String, String>,
        tokens_before: u64,
        usable_input: Option<u64>,
        reply: Reply<ModelRetryDecision>,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct RunPort {
    run_id: RunId,
    sender: mpsc::Sender<Request>,
}

impl RunPort {
    pub fn new(run_id: RunId, sender: mpsc::Sender<Request>) -> Self {
        Self { run_id, sender }
    }

    async fn send<T>(
        &self,
        request: Request,
        receive: oneshot::Receiver<Result<T, SessionError>>,
    ) -> Result<T, SessionError> {
        self.sender
            .send(request)
            .await
            .map_err(|_| SessionError::Faulted("session owner closed".into()))?;
        receive.await.map_err(|_| {
            SessionError::Faulted("session owner stopped before acknowledgement".into())
        })?
    }

    pub async fn authorize(
        &self,
        call: ToolCall,
        registration: rpi_agent::RegisteredTool,
    ) -> Result<rpi_agent::ToolCallDecision, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(
            Request::Authorize {
                run_id: self.run_id.clone(),
                call,
                registration,
                reply,
            },
            receive,
        )
        .await
    }

    pub async fn start(&self) -> Result<(), SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(
            Request::Start {
                run_id: self.run_id.clone(),
                reply,
            },
            receive,
        )
        .await
    }

    pub async fn step_started(
        &self,
        step_index: usize,
        model_id: String,
    ) -> Result<(), SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(
            Request::StepStarted {
                run_id: self.run_id.clone(),
                step_index,
                model_id,
                reply,
            },
            receive,
        )
        .await
    }

    pub async fn step_retrying(
        &self,
        step_index: usize,
        attempt: usize,
        error: ApiErrorBody,
    ) -> Result<(), SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(
            Request::StepRetrying {
                run_id: self.run_id.clone(),
                step_index,
                attempt,
                error,
                reply,
            },
            receive,
        )
        .await
    }

    pub async fn step_ended(&self, report: StepEndReport) -> Result<(), SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(
            Request::StepEnded {
                run_id: self.run_id.clone(),
                report,
                reply,
            },
            receive,
        )
        .await
    }

    pub async fn check(&self) -> Result<(), SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(
            Request::Check {
                run_id: self.run_id.clone(),
                reply,
            },
            receive,
        )
        .await
    }

    pub async fn prepare_step(&self) -> Result<PrepareStepOutcome, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(
            Request::PrepareStep {
                run_id: self.run_id.clone(),
                reply,
            },
            receive,
        )
        .await
    }

    pub async fn commit_compaction(
        &self,
        plan: CompactionPlan,
        summary: String,
        compact_at_tokens: Option<u64>,
    ) -> Result<(), SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(
            Request::CommitCompaction {
                run_id: self.run_id.clone(),
                plan: Box::new(plan),
                summary,
                compact_at_tokens,
                reply,
            },
            receive,
        )
        .await
    }

    pub async fn snapshot_request_context(&self) -> Result<RequestContext, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(
            Request::SnapshotRequestContext {
                run_id: self.run_id.clone(),
                reply,
            },
            receive,
        )
        .await
    }

    pub async fn persist_hook_update(
        &self,
        base: RequestContext,
        update: RequestUpdate,
        refresh_prepared_step: bool,
    ) -> Result<RequestUpdate, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(
            Request::PersistHookUpdate {
                run_id: self.run_id.clone(),
                base: Box::new(base),
                update: Box::new(update),
                refresh_prepared_step,
                reply,
            },
            receive,
        )
        .await
    }

    pub async fn record_synthetic_users(&self, count: usize) -> Result<(), SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(
            Request::RecordSyntheticUsers {
                run_id: self.run_id.clone(),
                count,
                reply,
            },
            receive,
        )
        .await
    }

    pub async fn stage_a_recheck(
        &self,
        call: ToolCall,
        result: AgentToolResult,
    ) -> Result<AgentToolResult, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(
            Request::StageARecheck {
                run_id: self.run_id.clone(),
                call,
                result,
                reply,
            },
            receive,
        )
        .await
    }

    pub async fn stage_b_fold(
        &self,
        calls: Vec<ToolCall>,
        results: Vec<AgentToolResult>,
    ) -> Result<Vec<AgentToolResult>, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(
            Request::StageBFold {
                run_id: self.run_id.clone(),
                calls,
                results,
                reply,
            },
            receive,
        )
        .await
    }

    pub async fn step_overflow_retries(&self) -> Result<usize, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(
            Request::StepOverflowRetries {
                run_id: self.run_id.clone(),
                reply,
            },
            receive,
        )
        .await
    }

    pub async fn begin_overflow_recovery(&self) -> Result<OverflowAction, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(
            Request::BeginOverflowRecovery {
                run_id: self.run_id.clone(),
                reply,
            },
            receive,
        )
        .await
    }

    pub async fn finish_overflow_level2(
        &self,
        plan: CompactionPlan,
        summary_result: Result<String, String>,
        tokens_before: u64,
        usable_input: Option<u64>,
    ) -> Result<ModelRetryDecision, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(
            Request::FinishOverflowLevel2 {
                run_id: self.run_id.clone(),
                plan: Box::new(plan),
                summary_result,
                tokens_before,
                usable_input,
                reply,
            },
            receive,
        )
        .await
    }
}

impl ExecutionSink for RunPort {
    fn commit<'a>(
        &'a self,
        fact: ExecutionFact<'a>,
    ) -> BoxFuture<'a, Result<(), ExecutionCommitError>> {
        Box::pin(async move {
            let fact = match fact {
                ExecutionFact::Message(message) => CommitFact::Message(message.clone()),
                ExecutionFact::ToolStarted(call) => CommitFact::ToolStarted(call.clone()),
                ExecutionFact::ToolResult {
                    call,
                    result,
                    stage,
                } => CommitFact::ToolResult {
                    call: call.clone(),
                    result: result.clone(),
                    stage,
                },
                _ => return Err(ExecutionCommitError::new("unsupported execution fact")),
            };
            let (reply, receive) = oneshot::channel();
            self.send(
                Request::Commit {
                    run_id: self.run_id.clone(),
                    fact,
                    reply,
                },
                receive,
            )
            .await
            .map_err(|error| ExecutionCommitError::new(error.to_string()).with_source(error))
        })
    }
}

#[derive(Debug)]
pub(crate) struct Environment {
    pub client: Client,
    pub model: Model,
    pub options: RequestOptions,
    pub context: AgentContext,
}

pub(crate) struct RunReport {
    pub result: Result<RunResult, AgentError>,
    pub reached_max_steps: bool,
}

pub(crate) struct ActiveRun {
    pub id: RunId,
    pub cancellation: CancellationToken,
    pub control: AgentHandle,
    pub streaming: Arc<Mutex<StreamingState>>,
    pub input_tracker: RunInputTracker,
    pub prepared_step: Option<(Option<ItemId>, StepContextSummary)>,
    pub overflow: OverflowController,
    pub step_auto_compacted: bool,
    pub future: BoxFuture<'static, Result<RunReport, SessionError>>,
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal helper assembling per-run execution state"
)]
pub(crate) fn prepare(
    session_id: SessionId,
    run_id: RunId,
    initial_prompt_id: String,
    input: AgentMessage,
    initial_messages: Vec<AgentMessage>,
    environment: &Environment,
    settings: &WorkspaceOptions,
    max_steps: usize,
    request_options_override: Option<RequestOptions>,
    requests: mpsc::Sender<Request>,
    display_tx: broadcast::Sender<ServerEventPayload>,
    item_id_seq: Arc<AtomicU64>,
    tool_origins: BTreeMap<String, ToolOrigin>,
) -> Result<ActiveRun, SessionError> {
    let port = RunPort::new(run_id.clone(), requests);
    let policy = Arc::new(RunPolicy::new(max_steps, settings.model_retries));
    let hooks = Arc::new(SessionPolicy::new(port.clone(), settings, policy.clone()));
    let request_options = request_options_override.unwrap_or_else(|| environment.options.clone());
    let options = AgentOptions {
        request_options,
        system: environment.context.system().to_vec(),
        cache: environment.context.cache_hints().clone(),
        messages: initial_messages,
        tools: environment.context.tools().to_vec(),
        tool_scheduling: ToolScheduling::Sequential,
        ..AgentOptions::new(environment.client.clone(), environment.model.clone())
    };
    let mut agent = Agent::new(options)?;
    let streaming = Arc::new(Mutex::new(StreamingState::default()));
    let display = DisplayAdapter {
        events: display_tx,
        port: port.clone(),
        session_id,
        run_id: run_id.clone(),
        item_id_seq,
        streaming: streaming.clone(),
        tool_origins,
    };
    let control = agent.handle();
    let cancellation = CancellationToken::new();
    let token = cancellation.clone();
    let future = Box::pin(async move {
        port.start().await?;
        let result = agent
            .prompt(input)
            .cancellation(token)
            .events(&display)
            .hooks(hooks)
            .execution_sink(Arc::new(port.clone()))
            .await;
        agent.handle().clear();
        Ok(RunReport {
            result,
            reached_max_steps: policy.reached_max_steps(),
        })
    });
    Ok(ActiveRun {
        id: run_id,
        cancellation,
        control,
        streaming,
        input_tracker: RunInputTracker::with_initial_prompt(initial_prompt_id),
        prepared_step: None,
        overflow: OverflowController::default(),
        step_auto_compacted: false,
        future,
    })
}

pub(crate) fn final_assistant(messages: &[AgentMessage]) -> Option<&rpi_ai::AssistantMessage> {
    messages.iter().rev().find_map(|message| match message {
        AgentMessage::Model(Message::Assistant(assistant))
            if !assistant
                .content
                .iter()
                .any(|content| matches!(content, rpi_ai::AssistantContent::ToolCall(_))) =>
        {
            Some(assistant)
        }
        _ => None,
    })
}
