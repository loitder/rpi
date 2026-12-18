//! The single owner of a conversation's state, persistence, and execution lifecycle.
use super::{
    SessionHandle, SessionStatus, SessionView,
    command::{Command, Reply},
    identity::{fresh_event_id, fresh_session_id, item_id_for_number, now_utc},
    input::{input_message, plain_message, validate_and_convert_input},
    persistence::Storage,
    record::{Fact, Record, SCHEMA_VERSION},
    state::SessionState,
};
use crate::{
    ContextProjection, PromptSnapshot, SessionError, SessionOptions, WorkspaceOptions, compaction,
    execution::{
        self, ActiveRun, CommitFact, ContextSnapshot, Environment, Request, RunReport,
        StepEndReport,
    },
    options::apply_model_options_patch,
    projection,
    store::{paginate_items, paginate_runs, paginate_steps},
};
use rpi_agent::{AgentContext, AgentMessage, CancellationToken, LoopOutcome, ToolResultStage};
use rpi_ai::{
    AssistantContent, Client, Message, Model, RequestOptions, StopReason, ToolResultMessage,
};
use rpi_protocol::{
    ApiErrorBody, ApprovalOutcome, ExpandSkillResponse, IncompleteDetails, IncompleteReason, Input,
    InputDelivery, Item, ItemId, RecoverySummary, ResourceEntry, Run, RunId, RunStatus, Sequence,
    ServerEvent, ServerEventPayload, Session as ProtocolSession, SessionCloseReason,
    SessionModelRef, SessionResources, StepFinishReason, StepStatus, StepSummary, ToolDeclaration,
    ToolOrigin, UpdateSessionRequest, Usage,
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::sync::{broadcast, mpsc, watch};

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
    pub(super) resources: PromptSnapshot,
    pub(super) environment: Environment,
    pub(super) active: Option<ActiveRun>,
    item_id_seq: Arc<AtomicU64>,
    current_step_retries: usize,
    pending_failed_step: Option<(RunId, StepEndReport)>,
    recovered: Option<RecoverySummary>,
    revision: u64,
    event_seq: Sequence,
    closing: bool,
    closed: bool,
    close_reason: Option<SessionCloseReason>,
    last_error: Option<ApiErrorBody>,
    errors: BTreeMap<RunId, Arc<SessionError>>,
    waiters: BTreeMap<RunId, Vec<Reply<Run>>>,
    closing_replies: Vec<Reply<()>>,
    snapshots: watch::Sender<SessionView>,
    events: broadcast::Sender<ServerEvent>,
    request_tx: mpsc::Sender<Request>,
    requests: mpsc::Receiver<Request>,
    display_tx: broadcast::Sender<ServerEventPayload>,
    display: broadcast::Receiver<ServerEventPayload>,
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
        if settings.max_steps == 0
            || settings.max_output_bytes < 256
            || settings.bash_timeout.is_zero()
            || settings.context_budget == Some(0)
            || (settings.auto_compact && settings.context_budget.is_none())
        {
            return Err(SessionError::Invalid(
                "max_steps, timeout and context budget must be positive; output limit must be at least 256 bytes; compaction requires a context budget".into(),
            ));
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
            return Err(SessionError::Invalid(
                "permission rule IDs must be nonempty and unique; approval timeout must be positive and representable".into(),
            ));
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
        let policy_snapshot = load_policy_snapshot(settings)?;
        let sandbox_mode =
            crate::permissions::effective_sandbox_mode(settings.permissions.mode, &policy_snapshot);
        let resources = crate::prompt::load(settings).await?;
        let tools = crate::extensions::tools(settings, &sandbox_mode);
        let registry = crate::permissions::Registry::new(settings, &tools);
        let context = AgentContext::new()
            .with_system_prompt(&resources.system_prompt)
            .with_tools(tools)?;
        let cwd = settings.cwd.clone();
        let model_ref = SessionModelRef {
            id: options.model.key.id.clone(),
            provider: Some(options.model.key.provider.clone()),
        };
        let initial_title = options.title.clone();
        let initial_metadata = options.metadata.clone();
        let initial_parent = options.parent_session_id.clone();
        let (state, log, truncated_tail_bytes) = tokio::task::spawn_blocking(move || {
            Self::load(
                &source,
                &cwd,
                model_ref,
                initial_title,
                initial_metadata,
                initial_parent,
            )
        })
        .await
        .map_err(task_error)??;

        let item_id_seq = Arc::new(AtomicU64::new(state.next_item_num()));
        let initial_session =
            state.session_snapshot(true, SessionStatus::Idle, Some(Sequence::ZERO), None);
        let initial = SessionView {
            session: initial_session,
            items: state.active_items(),
            pending_approvals: Vec::new(),
            head_item_id: state.head_item_id(),
            latest_run: state.latest_run(false),
            recovered: None,
        };
        let (snapshots, _) = watch::channel(initial);
        let (events, _) = broadcast::channel(256);
        let (request_tx, requests) = mpsc::channel(execution::REQUEST_CAPACITY);
        let (display_tx, display) = broadcast::channel(256);
        let approvals = super::approval::Approvals::new(
            options.approval,
            registry,
            policy_snapshot,
            state.session_id.as_str(),
        );
        let mut session = Self {
            state,
            approvals,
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
            item_id_seq,
            current_step_retries: 0,
            pending_failed_step: None,
            recovered: None,
            revision: 0,
            event_seq: Sequence::ZERO,
            closing: false,
            closed: false,
            close_reason: None,
            last_error: None,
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
        session.recover(truncated_tail_bytes).await?;
        session.publish();
        Ok(session)
    }

    fn load(
        source: &Source,
        cwd: &Path,
        model: SessionModelRef,
        title: Option<String>,
        metadata: BTreeMap<String, String>,
        parent_session_id: Option<rpi_protocol::SessionId>,
    ) -> Result<(SessionState, Storage, u64), SessionError> {
        let (mut log, loaded) = match source {
            Source::Memory => (Storage::Memory, None),
            Source::Create(path) => (Storage::create(path)?, None),
            Source::Open(path) => {
                let (log, loaded) = Storage::open(path)?;
                (log, Some(loaded))
            }
        };
        let mut state = SessionState::new(fresh_session_id(), cwd.to_path_buf(), model.clone());
        let mut truncated_tail_bytes = 0;
        if let Some(loaded) = loaded {
            for record in loaded.records {
                if record.record_seq.value() == 1 {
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
                        record_seq: record.record_seq.value(),
                        reason: error.to_string(),
                    })?;
                state.record_seq = record.record_seq;
                state.apply(record.body, record.timestamp);
            }
            if state.record_seq == Sequence::ZERO {
                return Err(SessionError::Corrupt {
                    record_seq: 1,
                    reason: "missing complete session header".into(),
                });
            }
            truncated_tail_bytes = log.repair_tail(loaded.tail)?;
        } else {
            if let Source::Create(path) = source {
                state.session_id = path
                    .file_stem()
                    .and_then(|value| value.to_str())
                    .and_then(|value| value.parse().ok())
                    .unwrap_or_else(fresh_session_id);
            }
            let created_at = now_utc();
            let body = Fact::Header {
                session_id: state.session_id.clone(),
                cwd: cwd.into(),
                model,
                title,
                metadata,
                parent_session_id,
                created_at: created_at.clone(),
            };
            state.validate(&body)?;
            log.append(&Record {
                schema_version: SCHEMA_VERSION,
                record_seq: Sequence::new(1),
                timestamp: created_at.clone(),
                body: body.clone(),
            })?;
            log.sync_parent()?;
            state.record_seq = Sequence::new(1);
            state.apply(body, created_at);
        }
        Ok((state, log, truncated_tail_bytes))
    }

    pub(crate) fn id(&self) -> &rpi_protocol::SessionId {
        &self.state.session_id
    }

    pub fn launch(
        self,
        shutdown: CancellationToken,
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

    fn next_item_id(&self) -> ItemId {
        let n = self.item_id_seq.fetch_add(1, Ordering::SeqCst);
        item_id_for_number(n)
    }

    fn current_tool_origins(&self) -> BTreeMap<String, ToolOrigin> {
        self.environment
            .context
            .tools()
            .iter()
            .map(|tool| {
                (
                    tool.declaration().name.clone(),
                    self.approvals.registry.origin(tool),
                )
            })
            .collect()
    }

    pub(super) fn check(&self) -> Result<(), SessionError> {
        if let Some(reason) = &self.fault {
            return Err(SessionError::Faulted(reason.clone()));
        }
        if self.closed {
            return Err(SessionError::Closed);
        }
        Ok(())
    }

    pub(super) fn check_run(&self, run_id: &RunId) -> Result<(), SessionError> {
        self.check()?;
        if self.active.as_ref().map(|active| &active.id) != Some(run_id)
            || self.state.active.as_ref() != Some(run_id)
        {
            return Err(SessionError::StaleRun {
                expected: self.active.as_ref().map(|active| active.id.clone()),
                actual: run_id.clone(),
            });
        }
        Ok(())
    }

    fn is_cancelling(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| active.cancellation.is_cancelled())
    }

    fn status(&self) -> SessionStatus {
        if self.closed {
            SessionStatus::Closed
        } else if self.fault.is_some() {
            SessionStatus::Faulted
        } else if self.is_cancelling() {
            SessionStatus::Cancelling
        } else if !self.approvals.pending.is_empty() {
            SessionStatus::RequiresAction
        } else if self.active.is_some() {
            SessionStatus::Busy
        } else {
            SessionStatus::Idle
        }
    }

    fn session_snapshot(&self) -> ProtocolSession {
        let last_error = self.last_error.clone().or_else(|| {
            self.fault
                .as_ref()
                .map(|msg| SessionError::Faulted(msg.clone()).to_api_error())
        });
        self.state.session_snapshot(
            !self.closed,
            self.status(),
            Some(self.event_seq),
            last_error,
        )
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

    fn resources_view(&self) -> SessionResources {
        SessionResources {
            instructions: self
                .resources
                .sources
                .iter()
                .map(|src| src.path.display().to_string())
                .collect(),
            skills: self
                .resources
                .resources
                .skills
                .iter()
                .map(|skill| ResourceEntry {
                    name: skill.name.clone(),
                    path: skill.path.display().to_string(),
                    description: (!skill.description.is_empty()).then(|| skill.description.clone()),
                })
                .collect(),
            tools: self
                .environment
                .context
                .tools()
                .iter()
                .map(|tool| ToolDeclaration {
                    name: tool.declaration().name.clone(),
                    origin: self.approvals.registry.origin(tool),
                    description: tool.declaration().description.clone(),
                    parameters: Some(tool.declaration().parameters.clone()),
                })
                .collect(),
        }
    }

    fn snapshot(&self) -> SessionView {
        SessionView {
            session: self.session_snapshot(),
            items: self.state.active_items(),
            pending_approvals: self
                .approvals
                .pending
                .values()
                .map(|pending| pending.request.clone())
                .collect(),
            head_item_id: self.state.head_item_id(),
            latest_run: self.state.latest_run(self.is_cancelling()),
            recovered: self.recovered.clone(),
        }
    }

    pub(super) fn publish(&self) {
        self.snapshots.send_replace(self.snapshot());
    }

    pub(super) fn emit(&mut self, payload: ServerEventPayload) {
        self.event_seq = Sequence::new(self.event_seq.value().saturating_add(1));
        self.publish();
        let _ = self.events.send(ServerEvent::new(
            fresh_event_id(),
            now_utc(),
            self.state.session_id.clone(),
            self.event_seq,
            self.state.record_seq,
            payload,
        ));
    }

    pub(super) fn emit_session_updated(&mut self) {
        let session = self.session_snapshot();
        self.emit(ServerEventPayload::SessionUpdated {
            session: Box::new(session),
        });
    }

    pub(super) async fn commit(&mut self, body: Fact) -> Result<Sequence, SessionError> {
        self.check()?;
        self.state.validate(&body)?;
        let seq = self
            .state
            .record_seq
            .checked_next()
            .ok_or_else(|| SessionError::Invalid("record sequence exhausted".into()))?;
        #[cfg(test)]
        if self.fail_at == Some(seq.value()) {
            self.fault = Some("injected commit failure".into());
            self.publish();
            return self.check().map(|()| seq);
        }
        let timestamp = now_utc();
        let record = Record {
            schema_version: SCHEMA_VERSION,
            record_seq: seq,
            timestamp: timestamp.clone(),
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
        if self.fail_after_write_at == Some(seq.value()) {
            self.fault = Some("injected uncertain synchronization result".into());
            self.publish();
            return self.check().map(|()| seq);
        }
        if matches!(
            record.body,
            Fact::Entry { .. } | Fact::BranchSelected { .. }
        ) {
            self.revision = self
                .revision
                .checked_add(1)
                .ok_or_else(|| SessionError::Invalid("context revision exhausted".into()))?;
        }
        self.state.record_seq = seq;
        self.state.apply(record.body, timestamp);
        self.publish();
        #[cfg(test)]
        if self.crash_after == Some(seq.value()) {
            std::process::exit(99);
        }
        Ok(seq)
    }

    pub(super) async fn append_message(
        &mut self,
        message: AgentMessage,
        preallocated_item_ids: &[ItemId],
        tool_origins: BTreeMap<String, ToolOrigin>,
    ) -> Result<crate::SessionEntry, SessionError> {
        let item_seq = self.item_id_seq.clone();
        let fact = self.state.message_fact(
            message,
            preallocated_item_ids,
            tool_origins,
            now_utc(),
            || {
                let n = item_seq.fetch_add(1, Ordering::SeqCst);
                item_id_for_number(n)
            },
        )?;
        let Fact::Entry { ref entry } = fact else {
            unreachable!("message_fact always produces Fact::Entry");
        };
        let entry_clone = entry.clone();
        self.commit(fact).await?;
        Ok(entry_clone)
    }

    async fn recover(&mut self, truncated_tail_bytes: u64) -> Result<(), SessionError> {
        let mut interrupted_runs = 0;
        let mut expired_approvals = 0;
        if let Some(run_id) = self.state.active.clone() {
            interrupted_runs = 1;
            let pending: Vec<_> = self.state.pending_approvals.values().cloned().collect();
            for request in pending {
                let entry_id = self
                    .state
                    .approval_entry_id(&request.id)
                    .cloned()
                    .unwrap_or_else(|| request.item_id.clone());
                self.commit(Fact::PermissionDecided {
                    run_id: run_id.clone(),
                    entry_id,
                    item_id: request.item_id,
                    call_id: request.call_id,
                    approval_id: Some(request.id),
                    outcome: ApprovalOutcome::Expired,
                    reason: "approval expired during recovery".into(),
                    origin: request.origin,
                    rule_id: request.rule_id,
                    scope: None,
                })
                .await?;
                expired_approvals += 1;
            }
            for call_id in projection::pending_calls(&self.state.projection().messages)? {
                let started = self.state.was_started(&run_id, &call_id);
                let content = if started {
                    "interrupted execution: tool side effects are unknown; this call was not replayed"
                } else {
                    "interrupted before tool execution; tool was not executed; this call was not replayed"
                };
                let result = self
                    .state
                    .tools
                    .get(&(run_id.clone(), call_id.clone()))
                    .cloned()
                    .unwrap_or(ToolResultMessage {
                        tool_call_id: call_id,
                        content: content.into(),
                        is_error: true,
                    });
                self.append_message(Message::ToolResult(result).into(), &[], BTreeMap::new())
                    .await?;
            }
            for mut step in self.state.unsettled_steps(&run_id) {
                step.status = StepStatus::Cancelled;
                step.finish_reason = Some(StepFinishReason::Cancelled);
                step.completed_at = Some(now_utc());
                self.commit(Fact::StepCompleted { summary: step }).await?;
            }
            let run_state = self
                .state
                .runs
                .get(&run_id)
                .cloned()
                .expect("active run exists");
            let settled_run = Run {
                id: run_id,
                session_id: self.state.session_id.clone(),
                status: RunStatus::Incomplete,
                max_steps: run_state.max_steps,
                step_count: run_state.step_count,
                current_step_index: None,
                required_action: None,
                output_text: None,
                incomplete_details: Some(IncompleteDetails {
                    reason: IncompleteReason::Interrupted,
                }),
                error: None,
                usage: run_state.usage,
                created_at: run_state.created_at,
                started_at: run_state.started_at,
                completed_at: Some(now_utc()),
            };
            self.commit(Fact::RunSettled { run: settled_run }).await?;
        }
        if truncated_tail_bytes > 0 || interrupted_runs > 0 || expired_approvals > 0 {
            self.recovered = Some(RecoverySummary {
                truncated_tail_bytes,
                interrupted_runs,
                expired_approvals,
            });
        }
        Ok(())
    }

    async fn serve(
        mut self,
        mut commands: mpsc::Receiver<Command>,
        shutdown: CancellationToken,
    ) -> Result<(), SessionError> {
        enum Event {
            ApprovalTimeout,
            Shutdown,
            Command(Option<Command>),
            Request(Option<Request>),
            Display(Result<ServerEventPayload, broadcast::error::RecvError>),
            Finished(Result<RunReport, SessionError>),
        }
        loop {
            if self.closing && self.active.is_none() {
                break;
            }
            let deadline = self.approvals.deadline();
            let event = tokio::select! {
                _ = async {
                    match deadline {
                        Some(deadline) => tokio::time::sleep_until(deadline).await,
                        None => std::future::pending().await,
                    }
                } => Event::ApprovalTimeout,
                _ = shutdown.cancelled(), if !self.closing => Event::Shutdown,
                request = self.requests.recv() => Event::Request(request),
                command = commands.recv(), if !commands.is_closed() || !commands.is_empty() => Event::Command(command),
                result = async {
                    match self.active.as_mut() {
                        Some(active) => active.future.as_mut().await,
                        None => std::future::pending().await,
                    }
                } => Event::Finished(result),
                event = self.display.recv() => Event::Display(event),
            };
            match event {
                Event::ApprovalTimeout => self.expire_approvals().await,
                Event::Shutdown => {
                    self.close_reason
                        .get_or_insert(SessionCloseReason::ServerShutdown);
                    self.begin_close().await;
                }
                Event::Command(None) => {
                    self.close_reason
                        .get_or_insert(SessionCloseReason::ClientClosed);
                    self.begin_close().await;
                }
                Event::Command(Some(command)) => self.command(command).await,
                Event::Request(Some(request)) => self.request(request).await,
                Event::Request(None) => {
                    return Err(SessionError::Faulted(
                        "execution request channel closed".into(),
                    ));
                }
                Event::Finished(report) => self.finish(report).await,
                Event::Display(Ok(payload)) => self.emit(payload),
                Event::Display(Err(broadcast::error::RecvError::Lagged(skipped))) => {
                    self.event_seq = Sequence::new(self.event_seq.value().saturating_add(skipped));
                    self.publish();
                }
                Event::Display(Err(broadcast::error::RecvError::Closed)) => {}
            }
        }
        commands.close();
        self.drain_display();
        let close_reason = self.close_reason.unwrap_or_else(|| {
            if self.fault.is_some() {
                SessionCloseReason::Faulted
            } else if shutdown.is_cancelled() {
                SessionCloseReason::ServerShutdown
            } else {
                SessionCloseReason::ClientClosed
            }
        });
        // Writer ownership ends before publishing Closed or acknowledging close.
        self.log = Storage::Memory;
        self.closed = true;
        self.emit(ServerEventPayload::SessionClosed {
            reason: close_reason,
        });
        for reply in self.closing_replies {
            let _ = reply.send(Ok(()));
        }
        Ok(())
    }

    fn drain_display(&mut self) {
        // Only the run future produces display events; it is not polled while
        // this bounded ring is drained. Preserve causal order before barriers.
        for _ in 0..=256 {
            match self.display.try_recv() {
                Ok(payload) => self.emit(payload),
                Err(broadcast::error::TryRecvError::Lagged(skipped)) => {
                    self.event_seq = Sequence::new(self.event_seq.value().saturating_add(skipped));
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
        self.clear_approvals(ApprovalOutcome::Cancelled).await;
        self.publish();
    }

    fn current(&self, run_id: &RunId) -> Result<&ActiveRun, SessionError> {
        self.active
            .as_ref()
            .filter(|active| &active.id == run_id)
            .ok_or_else(|| SessionError::StaleRun {
                expected: self.active.as_ref().map(|active| active.id.clone()),
                actual: run_id.clone(),
            })
    }

    pub(super) fn busy_error(&self) -> SessionError {
        SessionError::Busy {
            active_run_id: self.active.as_ref().map(|active| active.id.clone()),
        }
    }

    async fn command(&mut self, command: Command) {
        match command {
            Command::RespondApproval {
                approval_id,
                reply_body,
                reply,
            } => {
                let result = self.respond_approval(approval_id, reply_body).await;
                let _ = reply.send(result);
            }
            Command::Approvals { status, reply } => {
                let _ = reply.send(Ok(self.state.approvals_list(status)));
            }
            Command::Approval { approval_id, reply } => {
                let result = self
                    .state
                    .approval_by_id(&approval_id)
                    .ok_or(SessionError::UnknownApproval(approval_id));
                let _ = reply.send(result);
            }
            Command::Submit {
                input,
                max_steps,
                options,
                reply,
            } => {
                let result = if self.closing {
                    Err(SessionError::ShuttingDown)
                } else if self.active.is_some() {
                    Err(self.busy_error())
                } else {
                    self.submit(input, max_steps, options).await
                };
                let _ = reply.send(result);
            }
            Command::Wait { run_id, reply } => {
                if let Some(run) = self.state.settled_run(&run_id) {
                    let _ = reply.send(Ok(run.clone()));
                } else if self
                    .active
                    .as_ref()
                    .is_some_and(|active| active.id == run_id)
                {
                    let waiters = self.waiters.entry(run_id).or_default();
                    waiters.retain(|waiter| !waiter.is_closed());
                    waiters.push(reply);
                } else if let Some(error) = self.errors.get(&run_id) {
                    let _ = reply.send(Err(SessionError::RunFailed(error.clone())));
                } else {
                    let _ = reply.send(Err(SessionError::UnknownRun(run_id)));
                }
            }
            Command::Run { run_id, reply } => {
                let result = self
                    .state
                    .run_snapshot(&run_id, self.is_cancelling())
                    .ok_or(SessionError::UnknownRun(run_id));
                let _ = reply.send(result);
            }
            Command::Runs {
                order,
                cursor,
                limit,
                reply,
            } => {
                let runs = self.state.all_runs(order, self.is_cancelling());
                let result = paginate_runs(runs, cursor.as_deref(), limit, self.state.record_seq);
                let _ = reply.send(result);
            }
            Command::Steps {
                run_id,
                cursor,
                limit,
                reply,
            } => {
                let result = self.state.run_steps(&run_id).and_then(|steps| {
                    paginate_steps(steps, cursor.as_deref(), limit, self.state.record_seq)
                });
                let _ = reply.send(result);
            }
            Command::Items { query, reply } => {
                let result =
                    paginate_items(self.state.active_items(), query, self.state.record_seq);
                let _ = reply.send(result);
            }
            Command::Error { run_id, reply } => {
                let result = if self.state.has_run(&run_id) {
                    Ok(self.errors.get(&run_id).cloned())
                } else {
                    Err(SessionError::UnknownRun(run_id))
                };
                let _ = reply.send(result);
            }
            Command::Enqueue {
                run_id,
                input,
                delivery,
                reply,
            } => {
                let result = self.enqueue(&run_id, input, delivery).await;
                let _ = reply.send(result);
            }
            Command::Clear { run_id, reply } => {
                let result = self.current(&run_id).map(|active| active.control.clear());
                let _ = reply.send(result);
            }
            Command::Cancel { run_id, reply } => {
                let result = self
                    .current(&run_id)
                    .map(|active| active.cancellation.cancel());
                if result.is_ok() {
                    self.clear_approvals(ApprovalOutcome::Cancelled).await;
                    self.publish();
                    self.emit_session_updated();
                }
                let response = result.and_then(|()| {
                    self.state
                        .run_snapshot(&run_id, self.is_cancelling())
                        .ok_or(SessionError::UnknownRun(run_id))
                });
                let _ = reply.send(response);
            }
            Command::Tree {
                include_items,
                reply,
            } => {
                let _ = reply.send(Ok(self.state.tree_view(include_items)));
            }
            Command::Projection { reply } => {
                let _ = reply.send(Ok(self.projection()));
            }
            Command::Pending { reply } => {
                let _ = reply.send(Ok(self.state.unconsumed_inputs()));
            }
            Command::Resources { reply } => {
                let _ = reply.send(Ok(self.resources_view()));
            }
            Command::ExpandSkill {
                name,
                arguments,
                reply,
            } => {
                let result = self.expand_skill(&name, arguments.as_deref()).await;
                let _ = reply.send(result);
            }
            Command::PromptSnapshot { reply } => {
                let _ = reply.send(Ok(self.resources.clone()));
            }
            Command::Options { options, reply } => {
                let result = if self.active.is_some() {
                    Err(self.busy_error())
                } else {
                    self.environment.options = options;
                    Ok(())
                };
                let _ = reply.send(result);
            }
            Command::SetPermissionMode { mode, reply } => {
                let result = self.set_permission_mode(mode);
                let _ = reply.send(result);
            }
            Command::SetWorkspaceTrust {
                trust,
                known,
                policy_snapshot,
                repo_policy_summary,
                reply,
            } => {
                let result =
                    self.set_workspace_trust(trust, known, policy_snapshot, repo_policy_summary);
                let _ = reply.send(result);
            }
            Command::PermissionsView { reply } => {
                let result = self.permissions_view();
                let _ = reply.send(result);
            }
            Command::RevokeGrant { grant_id, reply } => {
                let result = self.revoke_grant(&grant_id);
                let _ = reply.send(result);
            }
            Command::ClearGrants { reply } => {
                let result = self.clear_grants();
                let _ = reply.send(result);
            }
            Command::UpdateMetadata {
                patch,
                model_switch,
                reply,
            } => {
                let result = self.update_metadata(patch, model_switch).await;
                let _ = reply.send(result);
            }
            Command::Checkout { item_id, reply } => {
                let result = if self.active.is_some() {
                    Err(self.busy_error())
                } else {
                    match self.state.resolve_boundary_entry(item_id.as_ref(), false) {
                        Ok(target_entry) => self
                            .commit(Fact::BranchSelected {
                                head_entry_id: target_entry,
                            })
                            .await
                            .map(|seq| {
                                self.emit_session_updated();
                                (self.state.head_item_id(), seq)
                            }),
                        Err(err) => Err(err),
                    }
                };
                let _ = reply.send(result);
            }
            Command::Compact {
                summary,
                retained_from_item_id,
                reply,
            } => {
                let result = if self.active.is_some() {
                    Err(self.busy_error())
                } else {
                    self.manual_compact(summary, retained_from_item_id).await
                };
                let _ = reply.send(result);
            }
            Command::Close {
                force,
                reason,
                reply,
            } => {
                if !force && self.active.is_some() {
                    let _ = reply.send(Err(self.busy_error()));
                } else {
                    self.close_reason = Some(reason);
                    self.closing_replies.push(reply);
                    self.begin_close().await;
                }
            }
            #[cfg(test)]
            Command::FailAt { sequence, reply } => {
                self.fail_at = Some(sequence);
                let _ = reply.send(Ok(()));
            }
        }
    }

    async fn expand_skill(
        &mut self,
        name: &str,
        arguments: Option<&str>,
    ) -> Result<ExpandSkillResponse, SessionError> {
        self.check()?;
        let skill = self
            .resources
            .resources
            .skills
            .iter()
            .find(|skill| skill.name == name)
            .ok_or_else(|| SessionError::UnknownSkill(name.to_owned()))?;
        let expanded_text = skill.expand(arguments).await?;
        Ok(ExpandSkillResponse {
            name: skill.name.clone(),
            path: skill.path.display().to_string(),
            expanded_text,
        })
    }

    async fn update_metadata(
        &mut self,
        patch: UpdateSessionRequest,
        model_switch: Option<(Client, Model, RequestOptions)>,
    ) -> Result<ProtocolSession, SessionError> {
        self.check()?;
        if (patch.options.is_some() || model_switch.is_some()) && self.active.is_some() {
            return Err(self.busy_error());
        }
        if let Some((_, ref model, _)) = model_switch
            && !model.capabilities.tool_calling
        {
            return Err(SessionError::Invalid(
                "model must support tool calling".into(),
            ));
        }
        let new_model_ref = model_switch.as_ref().map(|(_, model, _)| SessionModelRef {
            id: model.key.id.clone(),
            provider: Some(model.key.provider.clone()),
        });
        let metadata_changed = patch.title.is_some()
            || patch.metadata.is_some()
            || patch.archived.is_some()
            || new_model_ref.is_some();
        if metadata_changed {
            let new_title = patch.title.or_else(|| self.state.title.clone());
            let new_metadata = patch
                .metadata
                .unwrap_or_else(|| self.state.metadata.clone());
            let updated_at = now_utc();
            let new_archived_at = match patch.archived {
                Some(true) => Some(
                    self.state
                        .archived_at
                        .clone()
                        .unwrap_or_else(|| updated_at.clone()),
                ),
                Some(false) => None,
                None => self.state.archived_at.clone(),
            };
            self.commit(Fact::SessionMetadataUpdated {
                title: new_title,
                metadata: new_metadata,
                archived_at: new_archived_at,
                model: new_model_ref,
                updated_at,
            })
            .await?;
        }
        if let Some((client, model, opts)) = model_switch {
            self.environment.client = client;
            self.environment.model = model;
            self.environment.options = opts;
        } else if let Some(ref opts) = patch.options {
            self.environment.options = apply_model_options_patch(&self.environment.options, opts);
        }
        if metadata_changed {
            self.emit_session_updated();
        }
        Ok(self.session_snapshot())
    }

    async fn submit(
        &mut self,
        input: Input,
        max_steps: Option<usize>,
        options_override: Option<RequestOptions>,
    ) -> Result<Run, SessionError> {
        self.check()?;
        validate_and_convert_input(&input)?;
        let effective_max_steps = max_steps.unwrap_or(self.settings.max_steps);
        if effective_max_steps == 0 {
            return Err(SessionError::Invalid("max_steps must be positive".into()));
        }
        let had_title = self.state.title.is_some();
        let run_id = self.state.next_run_id()?;
        let created_at = now_utc();
        self.commit(Fact::RunAccepted {
            run_id: run_id.clone(),
            input,
            max_steps: effective_max_steps,
            created_at,
        })
        .await?;
        if !had_title && self.state.title.is_some() {
            self.emit_session_updated();
        }
        let created_run = self
            .state
            .run_snapshot(&run_id, false)
            .expect("accepted run exists");
        self.emit(ServerEventPayload::RunCreated {
            run: Box::new(created_run.clone()),
        });
        let input_msg = self.state.input(&run_id)?;
        self.last_error = None;
        self.current_step_retries = 0;
        self.pending_failed_step = None;
        let tool_origins = self.current_tool_origins();
        match execution::prepare(
            self.state.session_id.clone(),
            run_id.clone(),
            input_msg,
            &self.environment,
            &self.settings,
            effective_max_steps,
            options_override,
            self.projection(),
            self.request_tx.clone(),
            self.display_tx.clone(),
            self.item_id_seq.clone(),
            tool_origins,
        ) {
            Ok(active) => self.active = Some(active),
            // Acceptance is already a fact. Even setup failure must settle it,
            // rather than leave a durable active run with no execution future.
            Err(error) => self.settle(run_id.clone(), Err(error), false).await,
        }
        self.publish();
        let snapshot = self
            .state
            .run_snapshot(&run_id, self.is_cancelling())
            .unwrap_or(created_run);
        Ok(snapshot)
    }

    async fn enqueue(
        &mut self,
        run_id: &RunId,
        input: Input,
        delivery: InputDelivery,
    ) -> Result<Sequence, SessionError> {
        validate_and_convert_input(&input)?;
        let active = self.current(run_id)?;
        if self.closing || active.cancellation.is_cancelled() {
            return Err(SessionError::StaleRun {
                expected: None,
                actual: run_id.clone(),
            });
        }
        let control = active.control.clone();
        let seq = self
            .commit(Fact::InputQueued {
                run_id: run_id.clone(),
                input: input.clone(),
                delivery,
            })
            .await?;
        let msg = input_message(seq.value(), delivery, input);
        match delivery {
            InputDelivery::Steer => control.steer(msg),
            InputDelivery::FollowUp | InputDelivery::Prompt => control.follow_up(msg),
        }
        Ok(seq)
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
                    self.check_run(&run_id)?;
                    self.commit(Fact::RunStarted {
                        run_id: run_id.clone(),
                        started_at: now_utc(),
                    })
                    .await?;
                    if let Some(run) = self.state.run_snapshot(&run_id, false) {
                        self.emit(ServerEventPayload::RunStarted { run: Box::new(run) });
                        self.emit_session_updated();
                    }
                    Ok(())
                }
                .await;
                let _ = reply.send(result);
            }
            Request::StepStarted {
                run_id,
                step_index,
                model_id,
                reply,
            } => {
                let result = async {
                    self.check_run(&run_id)?;
                    if !self.state.step_started(&run_id, step_index) {
                        self.current_step_retries = 0;
                        self.pending_failed_step = None;
                        self.commit(Fact::StepStarted {
                            run_id: run_id.clone(),
                            step_index,
                            model_id: model_id.clone(),
                            started_at: now_utc(),
                        })
                        .await?;
                        self.emit(ServerEventPayload::StepStarted {
                            run_id,
                            step_index,
                            model_id,
                        });
                    }
                    Ok(())
                }
                .await;
                let _ = reply.send(result);
            }
            Request::StepRetrying {
                run_id,
                step_index,
                attempt,
                error,
                reply,
            } => {
                let result = async {
                    self.check_run(&run_id)?;
                    self.pending_failed_step = None;
                    self.current_step_retries = attempt;
                    self.emit(ServerEventPayload::StepRetrying {
                        run_id,
                        step_index,
                        attempt,
                        error,
                    });
                    Ok(())
                }
                .await;
                let _ = reply.send(result);
            }
            Request::StepEnded {
                run_id,
                report,
                reply,
            } => {
                let result = async {
                    self.check_run(&run_id)?;
                    if report.may_retry {
                        self.pending_failed_step = Some((run_id, report));
                        Ok(())
                    } else {
                        self.pending_failed_step = None;
                        self.commit_step_completed(run_id, report).await
                    }
                }
                .await;
                let _ = reply.send(result);
            }
            Request::Check { run_id, reply } => {
                let _ = reply.send(self.check_run(&run_id));
            }
            Request::Context { run_id, reply } => {
                let result = self.check_run(&run_id).map(|()| ContextSnapshot {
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
                let result = self.configure(&run_id, context);
                self.publish();
                let _ = reply.send(result);
            }
            Request::Commit {
                run_id,
                fact,
                reply,
            } => {
                let result = self.accept_fact(&run_id, fact).await;
                let _ = reply.send(result);
            }
            Request::Compact {
                run_id,
                revision,
                message,
                budget,
                reply,
            } => {
                let result = self
                    .accept_summary(&run_id, revision, message, budget)
                    .await;
                let _ = reply.send(result);
            }
        }
    }

    async fn commit_step_completed(
        &mut self,
        run_id: RunId,
        report: StepEndReport,
    ) -> Result<(), SessionError> {
        let existing = self
            .state
            .runs
            .get(&run_id)
            .and_then(|run| run.steps.get(&report.step_index))
            .cloned();
        let summary = if let Some(mut step) = existing {
            step.status = report.status;
            step.finish_reason = Some(report.finish_reason);
            step.usage = report.usage;
            step.retry_count = self.current_step_retries;
            step.completed_at = Some(now_utc());
            step
        } else {
            StepSummary {
                step_index: report.step_index,
                run_id: run_id.clone(),
                session_id: self.state.session_id.clone(),
                status: report.status,
                model_id: self.environment.model.key.id.clone(),
                usage: report.usage,
                finish_reason: Some(report.finish_reason),
                item_ids: Vec::new(),
                retry_count: self.current_step_retries,
                started_at: now_utc(),
                completed_at: Some(now_utc()),
            }
        };
        self.commit(Fact::StepCompleted {
            summary: summary.clone(),
        })
        .await?;
        self.emit(ServerEventPayload::StepCompleted {
            step: Box::new(summary),
        });
        self.emit_session_updated();
        Ok(())
    }

    fn configure(
        &mut self,
        run_id: &RunId,
        context: rpi_agent::RequestContext,
    ) -> Result<(), SessionError> {
        self.check_run(run_id)?;
        if context.context.messages() != self.state.projection().messages {
            return Err(SessionError::Invalid(
                "persistent hooks must not replace committed history; use temporary context transforms".into(),
            ));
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

    async fn accept_fact(&mut self, run_id: &RunId, fact: CommitFact) -> Result<(), SessionError> {
        self.check_run(run_id)?;
        match fact {
            CommitFact::Message(message) => {
                let is_assistant = matches!(&message, AgentMessage::Model(Message::Assistant(_)));
                let preallocated = if is_assistant {
                    self.active
                        .as_ref()
                        .map(|a| {
                            a.streaming
                                .lock()
                                .expect("streaming lock poisoned")
                                .take_block_item_ids()
                        })
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                let tool_origins =
                    if let AgentMessage::Model(Message::Assistant(assistant)) = &message {
                        let all_origins = self.current_tool_origins();
                        assistant
                            .content
                            .iter()
                            .filter_map(|block| match block {
                                AssistantContent::ToolCall(call) => Some((
                                    call.id.clone(),
                                    all_origins
                                        .get(&call.name)
                                        .cloned()
                                        .unwrap_or(ToolOrigin::Dynamic),
                                )),
                                _ => None,
                            })
                            .collect()
                    } else {
                        BTreeMap::new()
                    };
                let entry = self
                    .append_message(message, &preallocated, tool_origins)
                    .await?;
                let step_index = entry.step_index.unwrap_or(1);
                let items = self.state.project_entry_items(&entry);
                for item in items {
                    match &item {
                        Item::ToolCall { call_id, id, .. } => {
                            let already_started = self
                                .active
                                .as_ref()
                                .map(|a| {
                                    let mut guard =
                                        a.streaming.lock().expect("streaming lock poisoned");
                                    guard.call_item_ids.insert(call_id.clone(), id.clone());
                                    guard.take_tool_started(call_id)
                                })
                                .unwrap_or(false);
                            if !already_started {
                                self.emit(ServerEventPayload::ItemStarted {
                                    run_id: run_id.clone(),
                                    step_index,
                                    item: Box::new(item),
                                });
                            }
                        }
                        Item::UserMessage { .. }
                        | Item::AssistantMessage { .. }
                        | Item::Reasoning { .. }
                        | Item::Custom { .. }
                        | Item::Compaction { .. } => {
                            self.emit(ServerEventPayload::ItemCompleted {
                                run_id: run_id.clone(),
                                step_index,
                                item: Box::new(item),
                            });
                        }
                        _ => {}
                    }
                }
                Ok(())
            }
            CommitFact::ToolStarted(call) => self.start_authorized_tool(run_id, call).await,
            CommitFact::ToolResult {
                call,
                result,
                stage,
            } => {
                self.commit(Fact::ToolSettled {
                    run_id: run_id.clone(),
                    call_id: call.id.clone(),
                    content: result.content.clone(),
                    details: result.details.clone(),
                    is_error: result.is_error,
                    final_result: stage == ToolResultStage::Final,
                })
                .await?;
                if stage == ToolResultStage::Final
                    && let Some(rec) = self.state.latest_tool_call_record(run_id, &call.id)
                    && let Some(item) = self.state.build_tool_call_item(&rec.entry_id, &call.id)
                {
                    let step_index = self.state.current_step_index(run_id).unwrap_or(1);
                    self.emit(ServerEventPayload::ItemCompleted {
                        run_id: run_id.clone(),
                        step_index,
                        item: Box::new(item),
                    });
                }
                Ok(())
            }
        }
    }

    async fn manual_compact(
        &mut self,
        summary: Option<String>,
        retained_from_item_id: Option<ItemId>,
    ) -> Result<(Item, Sequence), SessionError> {
        self.check()?;
        let (retained_idx, retained_entry_id, retained_item_id) = self
            .state
            .resolve_compaction_boundary(retained_from_item_id.as_ref())?;
        let projection = self.state.projection();
        let text = match summary {
            Some(text) => {
                if text.trim().is_empty() {
                    return Err(SessionError::Invalid(
                        "compaction summary must not be blank".into(),
                    ));
                }
                text
            }
            None => {
                compaction::generate_summary_text(
                    &self.environment.client,
                    &self.environment.model,
                    &projection.messages[..retained_idx],
                    CancellationToken::new(),
                )
                .await?
            }
        };
        let data = serde_json::to_value(projection::Summary {
            text,
            retained_from: retained_entry_id,
            retained_from_item_id: retained_item_id,
            summarized_through: projection.sources[retained_idx - 1].clone(),
        })
        .map_err(|error| SessionError::Invalid(error.to_string()))?;
        let entry = self
            .append_message(
                AgentMessage::Custom {
                    kind: "rpi.summary".into(),
                    data,
                },
                &[],
                BTreeMap::new(),
            )
            .await?;
        let compaction_item = self
            .state
            .project_entry_items(&entry)
            .into_iter()
            .next()
            .expect("compaction entry projects one item");
        self.emit_session_updated();
        Ok((compaction_item, self.state.record_seq))
    }

    async fn accept_summary(
        &mut self,
        run_id: &RunId,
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
        let candidate_id = self.next_item_id();
        let fact = self.state.message_fact(
            message,
            std::slice::from_ref(&candidate_id),
            BTreeMap::new(),
            now_utc(),
            || self.next_item_id(),
        )?;
        self.state.validate(&fact)?;
        let mut candidate = self.state.clone();
        candidate.record_seq = candidate.record_seq.next();
        candidate.apply(fact.clone(), now_utc());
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
        self.clear_approvals(ApprovalOutcome::Cancelled).await;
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
            && let Err(error) = self.pair_unsettled_calls(&run_id).await
        {
            report = Err(error);
        }
        if self.fault.is_none()
            && let Some((pending_run_id, step_report)) = self.pending_failed_step.take()
            && pending_run_id == run_id
            && let Err(error) = self
                .commit_step_completed(run_id.clone(), step_report)
                .await
        {
            report = Err(error);
        }
        if self.fault.is_none() {
            let unsettled = self.state.unsettled_steps(&run_id);
            for step in unsettled {
                let status = if active.cancellation.is_cancelled() {
                    StepStatus::Cancelled
                } else {
                    StepStatus::Failed
                };
                let finish_reason = if active.cancellation.is_cancelled() {
                    StepFinishReason::Cancelled
                } else {
                    StepFinishReason::Error
                };
                if let Err(error) = self
                    .commit_step_completed(
                        run_id.clone(),
                        StepEndReport {
                            step_index: step.step_index,
                            status,
                            finish_reason,
                            usage: Usage::default(),
                            may_retry: false,
                        },
                    )
                    .await
                {
                    report = Err(error);
                    break;
                }
            }
        }
        let override_cancelled = active.cancellation.is_cancelled()
            && self.fault.is_none()
            && matches!(
                &report,
                Ok(report)
                    if report.result.as_ref().is_err_and(|error| {
                        matches!(error.kind(), rpi_agent::AgentErrorKind::Commit(_))
                    })
            );
        self.settle(run_id, report, override_cancelled).await;
    }

    async fn pair_unsettled_calls(&mut self, run_id: &RunId) -> Result<(), SessionError> {
        for call_id in projection::pending_calls(&self.state.projection().messages)? {
            let result = if let Some(result) =
                self.state.tools.get(&(run_id.clone(), call_id.clone()))
            {
                result.clone()
            } else {
                let content = if self.state.was_started(run_id, &call_id) {
                    "execution stopped after tool start; side effects may have occurred; call was not replayed"
                } else {
                    "execution stopped before tool start; tool was not executed"
                };
                self.commit(Fact::ToolSettled {
                    run_id: run_id.clone(),
                    call_id: call_id.clone(),
                    content: content.into(),
                    details: None,
                    is_error: true,
                    final_result: true,
                })
                .await?;
                if let Some(rec) = self.state.latest_tool_call_record(run_id, &call_id)
                    && let Some(item) = self.state.build_tool_call_item(&rec.entry_id, &call_id)
                {
                    let step_index = self.state.current_step_index(run_id).unwrap_or(1);
                    self.emit(ServerEventPayload::ItemCompleted {
                        run_id: run_id.clone(),
                        step_index,
                        item: Box::new(item),
                    });
                }
                ToolResultMessage {
                    tool_call_id: call_id,
                    content: content.into(),
                    is_error: true,
                }
            };
            self.append_message(Message::ToolResult(result).into(), &[], BTreeMap::new())
                .await?;
        }
        Ok(())
    }

    async fn settle(
        &mut self,
        run_id: RunId,
        report: Result<RunReport, SessionError>,
        override_cancelled: bool,
    ) {
        let (mut status, mut incomplete_details, mut diagnostic) = match report {
            Ok(report) if report.reached_max_steps => (
                RunStatus::Incomplete,
                Some(IncompleteDetails {
                    reason: IncompleteReason::MaxSteps,
                }),
                None,
            ),
            Ok(report) => match report.result {
                Ok(result) => match result.outcome {
                    LoopOutcome::Completed => (RunStatus::Completed, None, None),
                    LoopOutcome::Cancelled => (RunStatus::Cancelled, None, None),
                    _ => (
                        RunStatus::Failed,
                        None,
                        Some(SessionError::Incomplete {
                            run_id: run_id.clone(),
                            reason: "run ended by hook before completion".into(),
                        }),
                    ),
                },
                Err(source) => (
                    RunStatus::Failed,
                    None,
                    Some(SessionError::Run {
                        run_id: run_id.clone(),
                        source: Box::new(source.map_messages(plain_message)),
                    }),
                ),
            },
            Err(error) => (RunStatus::Failed, None, Some(error)),
        };

        if override_cancelled {
            status = RunStatus::Cancelled;
            incomplete_details = None;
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
                    .any(|entry| &entry.id == id && entry.run_id.as_ref() == Some(&run_id))
            })
            .map(|(message, _)| message)
            .collect();
        let assistant = execution::final_assistant(&messages);
        let text = assistant.map_or_else(String::new, |message| message.text());
        if status == RunStatus::Completed {
            match assistant {
                Some(message) if message.stop_reason == StopReason::Length => {
                    status = RunStatus::Incomplete;
                    incomplete_details = Some(IncompleteDetails {
                        reason: IncompleteReason::MaxTokens,
                    });
                }
                Some(message) if message.stop_reason != StopReason::Stop => {
                    status = RunStatus::Failed;
                    diagnostic = Some(SessionError::Incomplete {
                        run_id: run_id.clone(),
                        reason: format!(
                            "model stopped with {:?}; inspect the response",
                            message.stop_reason
                        ),
                    });
                }
                _ if text.trim().is_empty() => {
                    status = RunStatus::Failed;
                    diagnostic = Some(SessionError::Incomplete {
                        run_id: run_id.clone(),
                        reason: "model returned no final text".into(),
                    });
                }
                _ => {}
            }
        }

        let run_state = self
            .state
            .runs
            .get(&run_id)
            .cloned()
            .expect("accepted run exists");
        let error_body = diagnostic.as_ref().map(SessionError::to_api_error);
        let settled_run = Run {
            id: run_id.clone(),
            session_id: self.state.session_id.clone(),
            status,
            max_steps: run_state.max_steps,
            step_count: run_state.step_count,
            current_step_index: None,
            required_action: None,
            output_text: (!text.is_empty()).then_some(text),
            incomplete_details,
            error: error_body.clone(),
            usage: run_state.usage,
            created_at: run_state.created_at,
            started_at: run_state.started_at,
            completed_at: Some(now_utc()),
        };

        let settlement = match self
            .commit(Fact::RunSettled {
                run: settled_run.clone(),
            })
            .await
        {
            Ok(_) => Ok(settled_run.clone()),
            Err(error) => {
                diagnostic = Some(error);
                Err(())
            }
        };
        if let Some(error) = diagnostic {
            self.last_error = Some(error.to_api_error());
            self.errors.insert(run_id.clone(), Arc::new(error));
        }
        self.publish();
        if settlement.is_ok() {
            self.emit(ServerEventPayload::RunCompleted {
                run: Box::new(settled_run.clone()),
            });
            self.emit_session_updated();
        }
        for reply in self.waiters.remove(&run_id).unwrap_or_default() {
            let response = if settlement.is_ok() {
                Ok(settled_run.clone())
            } else {
                Err(SessionError::RunFailed(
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

pub(super) fn load_policy_snapshot(
    workspace: &WorkspaceOptions,
) -> Result<rpi_policy::PolicySnapshot, SessionError> {
    let mut snapshot = workspace.policy_snapshot.clone().unwrap_or_else(|| {
        rpi_policy::PolicySnapshot::empty(workspace.cwd.clone(), workspace.workspace_trust)
    });

    if !workspace.permissions.rules.is_empty() {
        let source = PathBuf::from("<session>");
        let mut seen_ids: std::collections::HashSet<String> = snapshot
            .rules
            .iter()
            .filter(|r| r.tier == rpi_policy::ConfigTier::RuntimeCli)
            .map(|r| r.id.clone())
            .collect();
        for rule in &workspace.permissions.rules {
            let compiled = rpi_policy::CompiledRule::from_config(
                rpi_policy::ConfigTier::RuntimeCli,
                rule,
                workspace.home_dir.as_deref(),
                &source,
            )
            .map_err(|err| SessionError::Invalid(format!("invalid permission rule: {err}")))?;
            if !seen_ids.insert(compiled.id.clone()) {
                return Err(SessionError::Invalid(format!(
                    "duplicate permission rule id `{}`",
                    compiled.id
                )));
            }
            snapshot.rules.push(compiled);
        }
    }

    Ok(snapshot)
}

fn task_error(error: tokio::task::JoinError) -> SessionError {
    SessionError::Faulted(format!("session filesystem task failed: {error}"))
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
