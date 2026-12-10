//! The single owner of a conversation's state, persistence and execution lifecycle.
use super::{
    RuntimeEvent, SessionHandle, SessionStatus, SessionView,
    command::{Command, InputQueue, Reply},
    identity::{fresh_id, timestamp_ms},
    input::{input_message, plain_message},
    persistence::Storage,
    record::{Fact, Record},
    state::SessionState,
};
use crate::{
    ContextProjection, PromptSnapshot, RuntimeError, SessionError, SessionOptions,
    WorkspaceOptions,
    execution::{self, ActiveRun, CommitFact, ContextSnapshot, Environment, Request, RunReport},
    projection,
};
use rpi_agent::{AgentContext, AgentMessage, RunOutcome as AgentRunOutcome, ToolResultStage};
use rpi_ai::{Message, StopReason, ToolResultMessage};
use rpi_protocol::{DisplayEvent, EntryId, PromptInput, RunId, RunOutcome, RunResult};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

pub(crate) enum Source {
    Memory,
    Create(PathBuf),
    Open(PathBuf),
}

pub(crate) struct Session {
    pub(super) state: SessionState,
    pub(super) approvals: super::approval::Approvals,
    log: Storage,
    fault: Option<String>,
    pub(super) settings: WorkspaceOptions,
    resources: PromptSnapshot,
    pub(super) environment: Environment,
    pub(super) active: Option<ActiveRun>,
    revision: u64,
    event_seq: u64,
    closing: bool,
    closed: bool,
    error: Option<String>,
    errors: BTreeMap<RunId, Arc<SessionError>>,
    waiters: BTreeMap<RunId, Vec<Reply<RunResult>>>,
    closing_replies: Vec<oneshot::Sender<()>>,
    snapshots: watch::Sender<SessionView>,
    events: broadcast::Sender<RuntimeEvent>,
    request_tx: mpsc::Sender<Request>,
    requests: mpsc::Receiver<Request>,
    display_tx: broadcast::Sender<DisplayEvent>,
    display: broadcast::Receiver<DisplayEvent>,
    #[cfg(test)]
    fail_at: Option<u64>,
    #[cfg(test)]
    fail_after_write_at: Option<u64>,
    #[cfg(test)]
    crash_after: Option<u64>,
}
impl Session {
    pub async fn build(mut options: SessionOptions, source: Source) -> Result<Self, SessionError> {
        let settings = &mut options.workspace;
        if settings.max_model_requests == 0
            || settings.max_output_bytes < 256
            || settings.bash_timeout.is_zero()
            || settings.context_budget == Some(0)
            || (settings.auto_compact && settings.context_budget.is_none())
        {
            return Err(SessionError::Invalid("request limit, timeout and context budget must be positive; output limit must be at least 256 bytes; compaction requires a context budget".into()));
        }
        let mut rule_ids = std::collections::BTreeSet::new();
        if settings
            .permissions
            .rules
            .iter()
            .any(|rule| rule.id.trim().is_empty() || !rule_ids.insert(rule.id.clone()))
            || options.approval.timeout.is_some_and(|timeout| {
                timeout.is_zero() || tokio::time::Instant::now().checked_add(timeout).is_none()
            })
        {
            return Err(SessionError::Invalid("permission rule IDs must be nonempty and unique; approval timeout must be positive and representable".into()));
        }
        if !options.model.capabilities.tool_calling {
            return Err(SessionError::Invalid(
                "model must support tool calling".into(),
            ));
        }
        settings.cwd = tokio::fs::canonicalize(&settings.cwd)
            .await
            .map_err(|error| crate::error::io(&settings.cwd, error))?;
        if !settings.cwd.is_dir() {
            return Err(SessionError::Invalid("cwd must be a directory".into()));
        }
        let resources = crate::prompt::load(settings).await?;
        let tools = crate::extensions::tools(settings);
        let registry = crate::permissions::Registry::new(settings, &tools);
        let context = AgentContext::new()
            .with_system_prompt(&resources.system_prompt)
            .with_tools(tools)?;
        let cwd = settings.cwd.clone();
        let (state, log) = tokio::task::spawn_blocking(move || Self::load(&source, &cwd))
            .await
            .map_err(task_error)??;
        let projection = state.projection();
        let initial = SessionView {
            session_id: state.session_id.clone(),
            cwd: settings.cwd.clone(),
            status: SessionStatus::Idle,
            active_run: None,
            last_run: state.last_run.clone(),
            record_seq: state.record_seq,
            event_seq: 0,
            tool_executions: state.tool_executions(&projection.sources),
            messages: projection.messages,
            sources: projection.sources,
            error: None,
            pending_approvals: Vec::new(),
        };
        let (snapshots, _) = watch::channel(initial);
        let (events, _) = broadcast::channel(128);
        let (request_tx, requests) = mpsc::channel(execution::REQUEST_CAPACITY);
        let (display_tx, display) = broadcast::channel(128);
        let mut session = Self {
            state,
            approvals: super::approval::Approvals::new(options.approval, registry),
            log,
            fault: None,
            settings: options.workspace,
            resources,
            environment: Environment {
                client: options.client,
                model: options.model,
                options: options.request_options,
                context,
            },
            active: None,
            revision: 0,
            event_seq: 0,
            closing: false,
            closed: false,
            error: None,
            errors: BTreeMap::new(),
            waiters: BTreeMap::new(),
            closing_replies: Vec::new(),
            snapshots,
            events,
            request_tx,
            requests,
            display_tx,
            display,
            #[cfg(test)]
            fail_at: None,
            #[cfg(test)]
            fail_after_write_at: None,
            #[cfg(test)]
            crash_after: None,
        };
        session.recover().await?;
        session.publish();
        Ok(session)
    }
    fn load(source: &Source, cwd: &Path) -> Result<(SessionState, Storage), SessionError> {
        let (mut log, loaded) = match source {
            Source::Memory => (Storage::Memory, None),
            Source::Create(path) => (Storage::create(path)?, None),
            Source::Open(path) => {
                let (log, loaded) = Storage::open(path)?;
                (log, Some(loaded))
            }
        };
        let mut state = SessionState::new(fresh_id());
        if let Some(loaded) = loaded {
            for record in loaded.records {
                if record.record_seq == 1 {
                    match &record.body {
                        Fact::Header { cwd: stored, .. } if stored == cwd => {}
                        Fact::Header { .. } => {
                            return Err(SessionError::Invalid(
                                "session cwd differs from saved cwd".into(),
                            ));
                        }
                        _ => {
                            return Err(SessionError::Corrupt {
                                record_seq: 1,
                                reason: "missing session header".into(),
                            });
                        }
                    }
                }
                state
                    .validate(&record.body)
                    .map_err(|error| SessionError::Corrupt {
                        record_seq: record.record_seq,
                        reason: error.to_string(),
                    })?;
                state.record_seq = record.record_seq;
                state.apply(record.body);
            }
            if state.record_seq == 0 {
                return Err(SessionError::Corrupt {
                    record_seq: 1,
                    reason: "missing complete session header".into(),
                });
            }
            log.repair_tail(loaded.tail)?;
        } else {
            if let Source::Create(path) = source {
                state.session_id = path
                    .file_stem()
                    .and_then(|value| value.to_str())
                    .and_then(|value| value.parse().ok())
                    .unwrap_or_else(fresh_id);
            }
            let body = Fact::Header {
                session_id: state.session_id.clone(),
                cwd: cwd.into(),
            };
            state.validate(&body)?;
            log.append(&Record {
                schema_version: super::record::SCHEMA_VERSION,
                record_seq: 1,
                timestamp_ms: timestamp_ms(),
                body: body.clone(),
            })?;
            log.sync_parent()?;
            state.record_seq = 1;
            state.apply(body);
        }
        Ok((state, log))
    }
    pub(crate) fn id(&self) -> &rpi_protocol::SessionId {
        &self.state.session_id
    }
    pub fn launch(
        self,
        shutdown: rpi_agent::CancellationToken,
        task: Arc<crate::runtime::SessionTask>,
    ) -> (
        SessionHandle,
        tokio::task::JoinHandle<Result<(), SessionError>>,
    ) {
        let (commands, receive) = mpsc::channel(128);
        let handle = SessionHandle {
            session_id: self.state.session_id.clone(),
            commands,
            snapshot: self.snapshots.subscribe(),
            events: self.events.clone(),
            shutdown: shutdown.clone(),
            task,
        };
        let join = tokio::spawn(self.serve(receive, shutdown));
        (handle, join)
    }
    fn check(&self) -> Result<(), SessionError> {
        if let Some(reason) = &self.fault {
            return Err(SessionError::Faulted(reason.clone()));
        }
        if self.closed {
            return Err(SessionError::Faulted("session is closed".into()));
        }
        Ok(())
    }
    pub(super) fn check_run(&self, run_id: RunId) -> Result<(), SessionError> {
        self.check()?;
        if self.active.as_ref().map(|active| active.id) != Some(run_id)
            || self.state.active != Some(run_id)
        {
            return Err(SessionError::Invalid("stale execution request".into()));
        }
        Ok(())
    }
    fn projection(&self) -> ContextProjection {
        let mut projection = self.state.projection();
        projection.system_prompt = self.environment.context.system_prompt().map(str::to_owned);
        projection.tools = self
            .environment
            .context
            .tools()
            .iter()
            .map(|tool| tool.declaration().clone())
            .collect();
        projection.instructions = self.resources.sources.clone();
        projection
    }
    fn snapshot(&self) -> SessionView {
        let projection = self.state.projection();
        SessionView {
            session_id: self.state.session_id.clone(),
            cwd: self.settings.cwd.clone(),
            status: if self.closed {
                SessionStatus::Closed
            } else if self.fault.is_some() {
                SessionStatus::Faulted
            } else if self
                .active
                .as_ref()
                .is_some_and(|active| active.cancellation.is_cancelled())
            {
                SessionStatus::Cancelling
            } else if !self.approvals.pending.is_empty() {
                SessionStatus::AwaitingApproval
            } else if self.active.is_some() {
                SessionStatus::Running
            } else {
                SessionStatus::Idle
            },
            active_run: self.active.as_ref().map(|active| active.id),
            last_run: self.state.last_run.clone(),
            record_seq: self.state.record_seq,
            event_seq: self.event_seq,
            tool_executions: self.state.tool_executions(&projection.sources),
            messages: projection.messages,
            sources: projection.sources,
            error: self.error.clone().or_else(|| self.fault.clone()),
            pending_approvals: self
                .approvals
                .pending
                .values()
                .map(|pending| pending.request.clone())
                .collect(),
        }
    }
    pub(super) fn publish(&self) {
        self.snapshots.send_replace(self.snapshot());
    }
    pub(super) fn emit(&mut self, event: DisplayEvent) {
        self.event_seq = self.event_seq.saturating_add(1);
        self.publish();
        let _ = self.events.send(RuntimeEvent {
            session_id: self.state.session_id.clone(),
            event_seq: self.event_seq,
            record_seq: self.state.record_seq,
            event,
        });
    }
    pub(super) async fn commit(&mut self, body: Fact) -> Result<u64, SessionError> {
        self.check()?;
        self.state.validate(&body)?;
        let seq = self
            .state
            .record_seq
            .checked_add(1)
            .ok_or_else(|| SessionError::Invalid("record sequence exhausted".into()))?;
        #[cfg(test)]
        if self.fail_at == Some(seq) {
            self.fault = Some("injected commit failure".into());
            self.publish();
            return self.check().map(|()| seq);
        }
        let record = Record {
            schema_version: super::record::SCHEMA_VERSION,
            record_seq: seq,
            timestamp_ms: timestamp_ms(),
            body,
        };
        let result = if matches!(self.log, Storage::Memory) {
            Ok(())
        } else {
            let mut log = std::mem::replace(&mut self.log, Storage::Memory);
            let record = record.clone();
            match tokio::task::spawn_blocking(move || {
                let result = log.append(&record);
                (log, result)
            })
            .await
            {
                Ok((log, result)) => {
                    self.log = log;
                    result
                }
                Err(error) => Err(task_error(error)),
            }
        };
        if let Err(error) = result {
            self.fault.get_or_insert_with(|| error.to_string());
            self.publish();
            return Err(error);
        }
        #[cfg(test)]
        if self.fail_after_write_at == Some(seq) {
            self.fault = Some("injected uncertain synchronization result".into());
            self.publish();
            return self.check().map(|()| seq);
        }
        if matches!(record.body, Fact::Entry { .. } | Fact::CursorMoved { .. }) {
            self.revision = self
                .revision
                .checked_add(1)
                .ok_or_else(|| SessionError::Invalid("context revision exhausted".into()))?;
        }
        self.state.record_seq = seq;
        self.state.apply(record.body);
        self.publish();
        #[cfg(test)]
        if self.crash_after == Some(seq) {
            std::process::exit(99);
        }
        Ok(seq)
    }
    pub(super) async fn append_message(
        &mut self,
        message: AgentMessage,
    ) -> Result<(), SessionError> {
        let fact = self.state.message_fact(message)?;
        self.commit(fact).await.map(|_| ())
    }
    async fn recover(&mut self) -> Result<(), SessionError> {
        if let Some(run_id) = self.state.active {
            let pending: Vec<_> = self.state.pending_approvals.values().cloned().collect();
            for request in pending {
                self.commit(Fact::PermissionDecided {
                    run_id,
                    entry_id: request.entry_id,
                    call_id: request.call_id,
                    request_id: Some(request.request_id),
                    outcome: rpi_protocol::ApprovalOutcome::Expired,
                    reason: "approval expired during recovery".into(),
                    origin: request.origin,
                    rule_id: request.rule_id,
                    scope: None,
                })
                .await?;
            }
            for call_id in projection::pending_calls(&self.state.projection().messages)? {
                let started = self.state.was_started(run_id, &call_id);
                let content = if started {
                    "interrupted execution: tool side effects are unknown; this call was not replayed"
                } else {
                    "interrupted before tool execution; tool was not executed; this call was not replayed"
                };
                let result = self
                    .state
                    .tools
                    .get(&(run_id, call_id.clone()))
                    .cloned()
                    .unwrap_or(ToolResultMessage {
                        tool_call_id: call_id,
                        content: content.into(),
                        is_error: true,
                    });
                self.append_message(Message::ToolResult(result).into())
                    .await?;
            }
            self.commit(Fact::RunSettled { result: RunResult { run_id, outcome: RunOutcome::Interrupted, text: String::new(), error: Some("previous execution interrupted; accepted inputs are retained; no work was replayed".into()), model_requests: 0 } }).await?;
        }
        Ok(())
    }
    async fn serve(
        mut self,
        mut commands: mpsc::Receiver<Command>,
        shutdown: rpi_agent::CancellationToken,
    ) -> Result<(), SessionError> {
        enum Event {
            ApprovalTimeout,
            Shutdown,
            Command(Option<Command>),
            Request(Option<Request>),
            Display(Result<DisplayEvent, broadcast::error::RecvError>),
            Finished(Result<RunReport, SessionError>),
        }
        loop {
            if self.closing && self.active.is_none() {
                break;
            }
            let deadline = self.approvals.deadline();
            let event = tokio::select! {
                _ = async { match deadline { Some(deadline) => tokio::time::sleep_until(deadline).await, None => std::future::pending().await } } => Event::ApprovalTimeout,
                _ = shutdown.cancelled(), if !self.closing => Event::Shutdown,
                request = self.requests.recv() => Event::Request(request),
                command = commands.recv(), if !commands.is_closed() || !commands.is_empty() => Event::Command(command),
                result = async { match self.active.as_mut() { Some(active) => active.future.as_mut().await, None => std::future::pending().await } } => Event::Finished(result),
                event = self.display.recv() => Event::Display(event),
            };
            match event {
                Event::ApprovalTimeout => self.expire_approvals().await,
                Event::Shutdown | Event::Command(None) => self.begin_close().await,
                Event::Command(Some(command)) => self.command(command).await,
                Event::Request(Some(request)) => self.request(request).await,
                Event::Request(None) => {
                    return Err(SessionError::Faulted(
                        "execution request channel closed".into(),
                    ));
                }
                Event::Finished(report) => self.finish(report).await,
                Event::Display(Ok(event)) => self.emit(event),
                Event::Display(Err(broadcast::error::RecvError::Lagged(skipped))) => {
                    self.event_seq = self.event_seq.saturating_add(skipped);
                    self.publish();
                }
                Event::Display(Err(broadcast::error::RecvError::Closed)) => {}
            }
        }
        commands.close();
        self.drain_display();
        // Writer ownership ends before publishing Closed or acknowledging close.
        self.log = Storage::Memory;
        self.closed = true;
        self.publish();
        for reply in self.closing_replies {
            let _ = reply.send(());
        }
        Ok(())
    }
    fn drain_display(&mut self) {
        // Only the run future produces display events; it is not polled while
        // this bounded ring is drained. Preserve causal order before barriers.
        for _ in 0..=128 {
            match self.display.try_recv() {
                Ok(event) => self.emit(event),
                Err(broadcast::error::TryRecvError::Lagged(skipped)) => {
                    self.event_seq = self.event_seq.saturating_add(skipped);
                    self.publish();
                }
                Err(_) => break,
            }
        }
    }
    async fn begin_close(&mut self) {
        self.closing = true;
        if let Some(active) = &self.active {
            active.cancellation.cancel();
        }
        self.clear_approvals(rpi_protocol::ApprovalOutcome::Cancelled)
            .await;
        self.publish();
    }
    fn current(&self, run_id: RunId) -> Result<&ActiveRun, RuntimeError> {
        self.active
            .as_ref()
            .filter(|active| active.id == run_id)
            .ok_or(RuntimeError::StaleRun {
                expected: self.active.as_ref().map(|active| active.id),
                actual: run_id,
            })
    }
    async fn command(&mut self, command: Command) {
        match command {
            Command::RespondApproval { response, reply } => {
                let result = self.respond_approval(response).await;
                let _ = reply.send(result);
            }
            Command::Submit { input, reply } => {
                let result = if self.closing {
                    Err(RuntimeError::ShuttingDown)
                } else if self.active.is_some() {
                    Err(RuntimeError::Busy)
                } else {
                    self.submit(input).await.map_err(RuntimeError::from)
                };
                let _ = reply.send(result);
            }
            Command::Wait { run_id, reply } => {
                if let Some(result) = self.state.result(run_id) {
                    let _ = reply.send(Ok(result.clone()));
                } else if self
                    .active
                    .as_ref()
                    .is_some_and(|active| active.id == run_id)
                {
                    let waiters = self.waiters.entry(run_id).or_default();
                    waiters.retain(|waiter| !waiter.is_closed());
                    waiters.push(reply);
                } else if let Some(error) = self.errors.get(&run_id) {
                    let _ = reply.send(Err(RuntimeError::RunFailed(error.clone())));
                } else {
                    let _ = reply.send(Err(RuntimeError::UnknownRun(run_id)));
                }
            }
            Command::Error { run_id, reply } => {
                let result = if self.state.has_run(run_id) {
                    Ok(self.errors.get(&run_id).cloned())
                } else {
                    Err(RuntimeError::UnknownRun(run_id))
                };
                let _ = reply.send(result);
            }
            Command::Enqueue {
                run_id,
                input,
                queue,
                reply,
            } => {
                let result = self.enqueue(run_id, input, queue).await;
                let _ = reply.send(result);
            }
            Command::Clear { run_id, reply } => {
                let result = self.current(run_id).map(|active| active.control.clear());
                let _ = reply.send(result);
            }
            Command::Cancel { run_id, reply } => {
                let result = self
                    .current(run_id)
                    .map(|active| active.cancellation.cancel());
                if result.is_ok() {
                    self.clear_approvals(rpi_protocol::ApprovalOutcome::Cancelled)
                        .await;
                }
                self.publish();
                let _ = reply.send(result);
            }
            Command::Tree { reply } => {
                let _ = reply.send(Ok(self.state.tree.clone()));
            }
            Command::Projection { reply } => {
                let _ = reply.send(Ok(self.projection()));
            }
            Command::Pending { reply } => {
                let _ = reply.send(Ok(self.state.unconsumed_inputs()));
            }
            Command::Resources { reply } => {
                let _ = reply.send(Ok((self.settings.clone(), self.resources.clone())));
            }
            Command::Options { options, reply } => {
                let result = if self.active.is_some() {
                    Err(RuntimeError::Busy)
                } else {
                    self.environment.options = options;
                    Ok(())
                };
                let _ = reply.send(result);
            }
            Command::Navigate { entry, reply } => {
                let result = if self.active.is_some() {
                    Err(RuntimeError::Busy)
                } else {
                    self.commit(Fact::CursorMoved { cursor: entry })
                        .await
                        .map(|_| ())
                        .map_err(RuntimeError::from)
                };
                let _ = reply.send(result);
            }
            Command::Compact {
                summary,
                retained_from,
                reply,
            } => {
                let result = if self.active.is_some() {
                    Err(RuntimeError::Busy)
                } else {
                    self.manual_compact(summary, retained_from)
                        .await
                        .map_err(RuntimeError::from)
                };
                let _ = reply.send(result);
            }
            Command::Close { reply } => {
                self.closing_replies.push(reply);
                self.begin_close().await;
            }
            #[cfg(test)]
            Command::FailAt { sequence, reply } => {
                self.fail_at = Some(sequence);
                let _ = reply.send(Ok(()));
            }
        }
    }
    async fn submit(&mut self, input: PromptInput) -> Result<RunId, SessionError> {
        self.check()?;
        let run_id = self.state.next_run_id()?;
        self.commit(Fact::RunAccepted { run_id, input }).await?;
        let input = self.state.input(run_id)?;
        self.error = None;
        match execution::prepare(
            run_id,
            input,
            &self.environment,
            &self.settings,
            self.projection(),
            self.request_tx.clone(),
            self.display_tx.clone(),
        ) {
            Ok(active) => self.active = Some(active),
            // Acceptance is already a fact. Even setup failure must settle it,
            // rather than leave a durable active run with no execution future.
            Err(error) => self.settle(run_id, Err(error), None).await,
        }
        self.publish();
        Ok(run_id)
    }
    async fn enqueue(
        &mut self,
        run_id: RunId,
        input: PromptInput,
        queue: InputQueue,
    ) -> Result<(), RuntimeError> {
        let active = self.current(run_id)?;
        if self.closing || active.cancellation.is_cancelled() {
            return Err(RuntimeError::StaleRun {
                expected: None,
                actual: run_id,
            });
        }
        let control = active.control.clone();
        let id = self
            .commit(Fact::InputQueued {
                run_id,
                input: input.clone(),
                steering: matches!(queue, InputQueue::Steering),
            })
            .await?;
        match queue {
            InputQueue::Steering => control.steer(input_message(id, input)),
            InputQueue::FollowUp => control.follow_up(input_message(id, input)),
        }
        Ok(())
    }
    async fn request(&mut self, request: Request) {
        self.drain_display();
        match request {
            Request::Authorize {
                run_id,
                call,
                registration,
                reply,
            } => self.authorize(run_id, call, registration, reply).await,
            Request::Start { run_id, reply } => {
                let result = async {
                    self.check_run(run_id)?;
                    self.commit(Fact::RunStarted { run_id }).await?;
                    self.emit(DisplayEvent::RunStarted { run_id });
                    Ok(())
                }
                .await;
                let _ = reply.send(result);
            }
            Request::Check { run_id, reply } => {
                let _ = reply.send(self.check_run(run_id));
            }
            Request::Context { run_id, reply } => {
                let result = self.check_run(run_id).map(|()| ContextSnapshot {
                    projection: self.projection(),
                    revision: self.revision,
                    request: self.environment.request(self.state.projection().messages),
                });
                let _ = reply.send(result);
            }
            Request::Configure {
                run_id,
                context,
                reply,
            } => {
                let result = self.configure(run_id, context);
                self.publish();
                let _ = reply.send(result);
            }
            Request::Commit {
                run_id,
                fact,
                reply,
            } => {
                let result = self.accept_fact(run_id, fact).await;
                let _ = reply.send(result);
            }
            Request::Compact {
                run_id,
                revision,
                message,
                budget,
                reply,
            } => {
                let result = self.accept_summary(run_id, revision, message, budget).await;
                let _ = reply.send(result);
            }
        }
    }
    fn configure(
        &mut self,
        run_id: RunId,
        context: rpi_agent::RequestContext,
    ) -> Result<(), SessionError> {
        self.check_run(run_id)?;
        if context.context.messages() != self.state.projection().messages {
            return Err(SessionError::Invalid("persistent hooks must not replace committed history; use temporary context transforms".into()));
        }
        let context_tools = context.context.tools().to_vec();
        let checked = context
            .context
            .with_messages(Vec::new())
            .with_tools(context_tools)?;
        self.environment.context = checked;
        self.environment.model = context.model;
        self.environment.options = context.options;
        Ok(())
    }
    async fn accept_fact(&mut self, run_id: RunId, fact: CommitFact) -> Result<(), SessionError> {
        self.check_run(run_id)?;
        match fact {
            CommitFact::Message(message) => self.append_message(message).await,
            CommitFact::ToolStarted(call) => self.start_authorized_tool(run_id, call).await,
            CommitFact::ToolResult {
                call,
                result,
                stage,
            } => {
                self.commit(Fact::ToolSettled {
                    run_id,
                    call_id: call.id.clone(),
                    content: result.content.clone(),
                    details: result.details.clone(),
                    is_error: result.is_error,
                    final_result: stage == ToolResultStage::Final,
                })
                .await?;
                if stage == ToolResultStage::Final {
                    self.emit(DisplayEvent::ToolSettled {
                        run_id,
                        call_id: call.id,
                        name: call.name,
                        content: result.content,
                        details: result.details,
                        is_error: result.is_error,
                    });
                }
                Ok(())
            }
        }
    }
    async fn manual_compact(
        &mut self,
        text: String,
        retained_from: EntryId,
    ) -> Result<ContextProjection, SessionError> {
        let projection = self.state.projection();
        let retained = projection
            .sources
            .iter()
            .position(|id| *id == retained_from)
            .ok_or_else(|| {
                SessionError::Invalid("retention entry is outside active context".into())
            })?;
        if retained == 0
            || text.trim().is_empty()
            || !projection::pending_calls(&projection.messages[..retained])?.is_empty()
        {
            return Err(SessionError::Invalid(
                "summary must replace a nonempty complete prefix".into(),
            ));
        }
        let data = serde_json::to_value(projection::Summary {
            text,
            retained_from,
            summarized_through: projection.sources[retained - 1],
        })
        .map_err(|error| SessionError::Invalid(error.to_string()))?;
        self.append_message(AgentMessage::Custom {
            kind: "rpi.summary".into(),
            data,
        })
        .await?;
        Ok(self.projection())
    }
    async fn accept_summary(
        &mut self,
        run_id: RunId,
        revision: u64,
        message: AgentMessage,
        budget: usize,
    ) -> Result<ContextProjection, SessionError> {
        self.check_run(run_id)?;
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.cancellation.is_cancelled())
        {
            return Err(SessionError::Invalid(
                "automatic compaction cancelled".into(),
            ));
        }
        if self.revision != revision {
            return Err(SessionError::Invalid("compaction context changed".into()));
        }
        if !matches!(&message, AgentMessage::Custom { kind, .. } if kind == "rpi.summary") {
            return Err(SessionError::Invalid("invalid summary candidate".into()));
        }
        let fact = self.state.message_fact(message)?;
        self.state.validate(&fact)?;
        let mut candidate = self.state.clone();
        candidate.record_seq += 1;
        candidate.apply(fact.clone());
        let bytes = execution::model_messages_bytes(&candidate.projection().messages)
            .map_err(|error| SessionError::Invalid(error.to_string()))?;
        if bytes > budget {
            return Err(SessionError::Invalid(
                "generated summary still exceeds context budget".into(),
            ));
        }
        self.commit(fact).await?;
        Ok(self.projection())
    }
    async fn finish(&mut self, mut report: Result<RunReport, SessionError>) {
        self.drain_display();
        self.clear_approvals(rpi_protocol::ApprovalOutcome::Cancelled)
            .await;
        let active = self
            .active
            .take()
            .expect("finished future belongs to an active run");
        active.control.clear();
        let run_id = active.id;
        // A denied start is a certain, non-storage barrier rejection. Core stops
        // committing after a barrier error; the owner pairs accepted calls before
        // publishing the failed/cancelled run, without replaying any tool.
        if self.fault.is_none()
            && let Err(error) = self.pair_unsettled_calls(run_id).await
        {
            report = Err(error);
        }
        let override_outcome = (active.cancellation.is_cancelled()
            && self.fault.is_none()
            && matches!(&report, Ok(report) if report.result.as_ref().is_err_and(|error| matches!(error.kind(), rpi_agent::AgentErrorKind::Commit(_)))))
            .then_some(RunOutcome::Cancelled);
        self.settle(run_id, report, override_outcome).await;
    }
    async fn pair_unsettled_calls(&mut self, run_id: RunId) -> Result<(), SessionError> {
        for call_id in projection::pending_calls(&self.state.projection().messages)? {
            let result = if let Some(result) = self.state.tools.get(&(run_id, call_id.clone())) {
                result.clone()
            } else {
                let content = if self.state.was_started(run_id, &call_id) {
                    "execution stopped after tool start; side effects may have occurred; call was not replayed"
                } else {
                    "execution stopped before tool start; tool was not executed"
                };
                self.commit(Fact::ToolSettled {
                    run_id,
                    call_id: call_id.clone(),
                    content: content.into(),
                    details: None,
                    is_error: true,
                    final_result: true,
                })
                .await?;
                ToolResultMessage {
                    tool_call_id: call_id,
                    content: content.into(),
                    is_error: true,
                }
            };
            self.append_message(Message::ToolResult(result).into())
                .await?;
        }
        Ok(())
    }
    async fn settle(
        &mut self,
        run_id: RunId,
        report: Result<RunReport, SessionError>,
        override_outcome: Option<RunOutcome>,
    ) {
        let (mut outcome, mut diagnostic, count) = match report {
            Ok(report) => (
                match &report.result {
                    Ok(result) => match result.outcome {
                        AgentRunOutcome::Completed => RunOutcome::Completed,
                        AgentRunOutcome::Cancelled => RunOutcome::Cancelled,
                        _ => RunOutcome::Failed,
                    },
                    Err(_) => RunOutcome::Failed,
                },
                report.result.err().map(|source| SessionError::Run {
                    run_id,
                    source: source.map_messages(plain_message),
                }),
                report.model_requests,
            ),
            Err(error) => (RunOutcome::Failed, Some(error), 0),
        };
        if let Some(override_outcome) = override_outcome {
            outcome = override_outcome;
            diagnostic = None;
        }
        let projection = self.state.projection();
        let messages: Vec<_> = projection
            .messages
            .into_iter()
            .zip(projection.sources)
            .filter(|(_, id)| {
                self.state
                    .tree
                    .entries
                    .iter()
                    .any(|entry| entry.id == *id && entry.run_id == Some(run_id))
            })
            .map(|(message, _)| message)
            .collect();
        let assistant = execution::final_assistant(&messages);
        let text = assistant.map_or_else(String::new, |message| message.text());
        if outcome == RunOutcome::Completed {
            let incomplete = match assistant {
                Some(message) if message.stop_reason != StopReason::Stop => Some(format!(
                    "model stopped with {:?}; adjust max_tokens or inspect the response",
                    message.stop_reason
                )),
                _ if text.trim().is_empty() => Some("model returned no final text".into()),
                _ => None,
            };
            if let Some(reason) = incomplete {
                outcome = RunOutcome::Failed;
                diagnostic = Some(SessionError::Incomplete { run_id, reason });
            }
        }
        let result = RunResult {
            run_id,
            outcome,
            text,
            error: diagnostic.as_ref().map(ToString::to_string),
            model_requests: count,
        };
        let settlement = match self
            .commit(Fact::RunSettled {
                result: result.clone(),
            })
            .await
        {
            Ok(_) => Ok(result.clone()),
            Err(error) => {
                diagnostic = Some(error);
                Err(())
            }
        };
        if let Some(error) = diagnostic {
            self.error = Some(error.to_string());
            self.errors.insert(run_id, Arc::new(error));
        }
        self.publish();
        if settlement.is_ok() {
            self.emit(DisplayEvent::RunSettled(result.clone()));
        }
        for reply in self.waiters.remove(&run_id).unwrap_or_default() {
            let response = if settlement.is_ok() {
                Ok(result.clone())
            } else {
                Err(RuntimeError::RunFailed(
                    self.errors
                        .get(&run_id)
                        .expect("failed settlement retains its diagnostic")
                        .clone(),
                ))
            };
            let _ = reply.send(response);
        }
    }
}
fn task_error(error: tokio::task::JoinError) -> SessionError {
    SessionError::Faulted(format!("session filesystem task failed: {error}"))
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
