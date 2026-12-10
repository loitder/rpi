//! Per-run Core execution and bounded requests to the owning session.
use crate::{
    ContextProjection, SessionError, WorkspaceOptions, policy::SessionPolicy, run_policy::RunPolicy,
};
use rpi_agent::{
    Agent, AgentContext, AgentError, AgentHandle, AgentMessage, AgentOptions, AgentToolResult,
    BoxFuture, CancellationToken, ExecutionCommitError, ExecutionFact, ExecutionSink,
    RequestContext, RunResult, ToolResultStage, ToolScheduling,
};
use rpi_ai::{Client, Message, Model, RequestOptions, ToolCall};
use rpi_protocol::{DisplayEvent, RunId};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::{broadcast, mpsc, oneshot};

pub(crate) const REQUEST_CAPACITY: usize = 64;

#[derive(Debug, Clone)]
pub(crate) struct ContextSnapshot {
    pub projection: ContextProjection,
    pub revision: u64,
    pub request: RequestContext,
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
    Commit {
        run_id: RunId,
        fact: CommitFact,
        reply: Reply<()>,
    },
    Check {
        run_id: RunId,
        reply: Reply<()>,
    },
    Context {
        run_id: RunId,
        reply: Reply<ContextSnapshot>,
    },
    Configure {
        run_id: RunId,
        context: RequestContext,
        reply: Reply<()>,
    },
    Compact {
        run_id: RunId,
        revision: u64,
        message: AgentMessage,
        budget: usize,
        reply: Reply<ContextProjection>,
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
                run_id: self.run_id,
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
                run_id: self.run_id,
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
                run_id: self.run_id,
                reply,
            },
            receive,
        )
        .await
    }
    pub async fn context(&self) -> Result<ContextSnapshot, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(
            Request::Context {
                run_id: self.run_id,
                reply,
            },
            receive,
        )
        .await
    }
    pub async fn configure(&self, context: RequestContext) -> Result<(), SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(
            Request::Configure {
                run_id: self.run_id,
                context,
                reply,
            },
            receive,
        )
        .await
    }
    pub async fn compact(
        &self,
        revision: u64,
        message: AgentMessage,
        budget: usize,
    ) -> Result<ContextProjection, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(
            Request::Compact {
                run_id: self.run_id,
                revision,
                message,
                budget,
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
                    run_id: self.run_id,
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
impl Environment {
    pub fn request(&self, messages: Vec<AgentMessage>) -> RequestContext {
        RequestContext::new(
            self.context.clone().with_messages(messages),
            self.model.clone(),
            self.options.clone(),
        )
    }
}
pub(crate) struct RunReport {
    pub result: Result<RunResult, AgentError>,
    pub model_requests: usize,
}
pub(crate) struct ActiveRun {
    pub id: RunId,
    pub cancellation: CancellationToken,
    pub control: AgentHandle,
    pub future: BoxFuture<'static, Result<RunReport, SessionError>>,
}

pub(crate) fn prepare(
    run_id: RunId,
    input: AgentMessage,
    environment: &Environment,
    settings: &WorkspaceOptions,
    context: ContextProjection,
    requests: mpsc::Sender<Request>,
    display: broadcast::Sender<DisplayEvent>,
) -> Result<ActiveRun, SessionError> {
    let port = RunPort::new(run_id, requests);
    let policy = Arc::new(RunPolicy {
        requests: AtomicUsize::new(0),
        limit: settings.max_model_requests,
        model_retries: settings.model_retries,
    });
    let hooks = Arc::new(SessionPolicy::new(
        environment.client.clone(),
        port.clone(),
        settings,
        policy.clone(),
    ));
    let options = AgentOptions {
        request_options: environment.options.clone(),
        system_prompt: environment.context.system_prompt().map(str::to_owned),
        messages: context.messages,
        tools: environment.context.tools().to_vec(),
        tool_scheduling: ToolScheduling::Sequential,
        ..AgentOptions::new(environment.client.clone(), environment.model.clone())
    };
    let mut agent = Agent::new(options)?;
    let display = crate::display::DisplayAdapter {
        events: display,
        run_id,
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
            model_requests: policy.requests.load(Ordering::Relaxed),
        })
    });
    Ok(ActiveRun {
        id: run_id,
        cancellation,
        control,
        future,
    })
}

pub(crate) fn model_messages_bytes(
    messages: &[AgentMessage],
) -> Result<usize, rpi_agent::HookError> {
    let messages: Vec<_> = messages
        .iter()
        .filter_map(|message| match message {
            AgentMessage::Model(message) => Some(message),
            _ => None,
        })
        .collect();
    serde_json::to_vec(&messages)
        .map(|bytes| bytes.len())
        .map_err(|error| rpi_agent::HookError::new("cannot measure context").with_source(error))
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
