//! The single owner of a conversation's state, persistence, and execution lifecycle.
use super::{
    SessionHandle, SessionStatus, SessionView,
    command::{Command, OpenSessionOverrides, Reply},
    input::{
        decode_input_envelope, input_message, plain_message, stored_parts_to_protocol_input,
        validate_and_store_input,
    },
};
use crate::{
    ContextProjection, PromptSnapshot, SessionError, SessionOptions, WorkspaceOptions, compaction,
    execution::{
        self, ActiveRun, CommitFact, CompactionCandidate, ContextSnapshot, Environment, Request,
        RunReport, StepEndReport,
    },
    options::apply_model_options_patch,
    projection,
};
use base64::Engine as _;
use rpi_agent::{AgentContext, AgentMessage, CancellationToken, LoopOutcome, ToolResultStage};
use rpi_ai::{
    AssistantContent, Client, Message, Model, RequestOptions, StopReason, ToolResultMessage,
    UserContent, message::ReplayMetadata,
};
use rpi_protocol::{
    ApiErrorBody, ApprovalOutcome, ContextTrigger, ExpandSkillResponse, IncompleteDetails,
    IncompleteReason, Input, InputDelivery, Item, ItemId, PageQuery, RecoverySummary,
    ResourceEntry, Run, RunId, RunStatus, Sequence, ServerEvent, ServerEventPayload,
    Session as ProtocolSession, SessionCloseReason, SessionId, SessionModelRef, SessionResources,
    SessionStorage, StepFinishReason, StepStatus, StepSummary, Timestamp, TitleSource,
    ToolDeclaration, ToolOrigin, UpdateSessionRequest, Usage,
};
use rpi_session::{
    ArchiveUpdate, ArtifactStore, AssistantBlock, AssistantNode, CompactionNode,
    CreateSessionOptions, HistoryNode, InputQueuedEvent, LiveSessionOverlay, LogEvent, ModelOrigin,
    NodeKind, RunAcceptedEvent, RunQuery, SessionLog, SessionMetadataPatch, SessionState,
    StepCompletedEvent, StoreError, StoredPart, TitleUpdate, ToolResultNode, ToolSettledEvent,
    UserNode, WorkingSet, fresh_event_id, item_id_for_number,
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
    Draft(PathBuf),
    Persisted(PathBuf),
    Open(PathBuf),
}

pub(crate) struct Session {
    log: Option<SessionLog>,
    artifacts: ArtifactStore,
    pub(super) approvals: super::approval::Approvals,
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
    pub(super) fail_at: Option<u64>,
    #[cfg(test)]
    pub(super) fail_after_write_at: Option<u64>,
    #[cfg(test)]
    pub(super) crash_after: Option<u64>,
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
        let create_opts = CreateSessionOptions {
            session_id: options.session_id.clone(),
            cwd: cwd.clone(),
            workspace: None,
            model: model_ref,
            origin: options.origin.clone(),
            title: options.title.clone(),
            metadata: options.metadata.clone(),
            memory_artifact_limit_bytes: None,
        };
        let (log, recovered) =
            tokio::task::spawn_blocking(move || Self::load_log(source, &cwd, create_opts))
                .await
                .map_err(task_error)??;

        let artifacts = log.artifacts();
        let state = log.state();
        let item_id_seq = Arc::new(AtomicU64::new(state.next_item_num()));
        let initial_session = state.session_snapshot(LiveSessionOverlay {
            loaded: true,
            storage: log.storage(),
            status: SessionStatus::Idle,
            event_seq: Some(Sequence::ZERO),
            active_subscribers: 0,
            last_error: None,
        });
        let initial = SessionView {
            session: initial_session,
            items: state.active_items(),
            pending_approvals: Vec::new(),
            head_item_id: state.tree().head().cloned(),
            latest_run: state.latest_run(false),
            recovered: recovered.clone(),
        };
        let (snapshots, _) = watch::channel(initial);
        let (events, _) = broadcast::channel(256);
        let (request_tx, requests) = mpsc::channel(execution::REQUEST_CAPACITY);
        let (display_tx, display) = broadcast::channel(256);
        let approvals = super::approval::Approvals::new(
            options.approval,
            registry,
            policy_snapshot,
            state.session_id().as_str(),
        );
        let session = Self {
            log: Some(log),
            artifacts,
            approvals,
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
            recovered,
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
        session.publish();
        Ok(session)
    }

    fn load_log(
        source: Source,
        cwd: &Path,
        create_opts: CreateSessionOptions,
    ) -> Result<(SessionLog, Option<RecoverySummary>), SessionError> {
        match source {
            Source::Memory => Ok((SessionLog::create_memory(create_opts)?, None)),
            Source::Draft(store_root) => {
                Ok((SessionLog::create_draft(store_root, create_opts)?, None))
            }
            Source::Persisted(store_root) => {
                Ok((SessionLog::create_persisted(store_root, create_opts)?, None))
            }
            Source::Open(session_dir) => {
                let opened = SessionLog::open(&session_dir)?;
                let expected_cwd = cwd.to_string_lossy();
                if opened.log.state().cwd() != expected_cwd.as_ref() {
                    let _ = opened.log.close();
                    return Err(SessionError::Invalid(
                        "session cwd differs from saved cwd".into(),
                    ));
                }
                Ok((opened.log, opened.recovery))
            }
        }
    }

    pub(super) fn state(&self) -> &SessionState {
        self.log
            .as_ref()
            .expect("session log present while session is alive")
            .state()
    }

    fn storage(&self) -> SessionStorage {
        self.log
            .as_ref()
            .map_or(SessionStorage::Memory, SessionLog::storage)
    }

    pub(crate) fn id(&self) -> &SessionId {
        self.state().session_id()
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
            session_id: self.state().session_id().clone(),
            artifacts: self.artifacts.clone(),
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
        if self.closed || self.log.is_none() {
            return Err(SessionError::Closed);
        }
        Ok(())
    }

    pub(super) fn check_run(&self, run_id: &RunId) -> Result<(), SessionError> {
        self.check()?;
        if self.active.as_ref().map(|active| &active.id) != Some(run_id)
            || self.state().active_run_id() != Some(run_id)
        {
            return Err(SessionError::Store(StoreError::StaleRun {
                expected: self.active.as_ref().map(|active| active.id.clone()),
                actual: run_id.clone(),
            }));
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
        self.state().session_snapshot(LiveSessionOverlay {
            loaded: !self.closed,
            storage: self.storage(),
            status: self.status(),
            event_seq: Some(self.event_seq),
            active_subscribers: 0,
            last_error,
        })
    }

    fn projection(&self) -> Result<ContextProjection, SessionError> {
        let mut projection = projection::project_state(self.state(), &self.artifacts)?;
        projection.system_prompt = self.environment.context.system_prompt().map(str::to_owned);
        projection.tools = self
            .environment
            .context
            .tools()
            .iter()
            .map(|tool| tool.declaration().clone())
            .collect();
        projection.instructions = self.resources.sources.clone();
        Ok(projection)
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
            items: self.state().active_items(),
            pending_approvals: self
                .approvals
                .pending
                .values()
                .map(|pending| pending.request.clone())
                .collect(),
            head_item_id: self.state().tree().head().cloned(),
            latest_run: self.state().latest_run(self.is_cancelling()),
            recovered: self.recovered.clone(),
        }
    }

    pub(super) fn publish(&self) {
        if self.log.is_some() {
            self.snapshots.send_replace(self.snapshot());
        }
    }

    pub(super) fn emit(&mut self, payload: ServerEventPayload) {
        self.event_seq = Sequence::new(self.event_seq.value().saturating_add(1));
        self.publish();
        let _ = self.events.send(ServerEvent::new(
            fresh_event_id(),
            Timestamp::now_utc(),
            self.state().session_id().clone(),
            self.event_seq,
            self.state().record_seq(),
            payload,
        ));
    }

    pub(super) fn emit_session_updated(&mut self) {
        let session = self.session_snapshot();
        self.emit(ServerEventPayload::SessionUpdated {
            session: Box::new(session),
        });
    }

    pub(super) async fn commit(&mut self, event: LogEvent) -> Result<Sequence, SessionError> {
        self.check()?;
        self.state().validate(&event)?;
        let _seq = self
            .state()
            .record_seq()
            .checked_next()
            .ok_or_else(|| SessionError::Invalid("record sequence exhausted".into()))?;
        #[cfg(test)]
        if self.fail_at == Some(_seq.value()) {
            self.fault = Some("injected commit failure".into());
            self.publish();
            return self.check().map(|()| _seq);
        }
        let bumps_revision = matches!(
            event,
            LogEvent::HistoryNode { .. } | LogEvent::BranchSelected { .. }
        );
        let commit_result = if self.storage() == SessionStorage::Memory {
            self.log
                .as_mut()
                .expect("session log present")
                .commit(event)
                .map_err(SessionError::from)
        } else {
            let mut log = self.log.take().expect("session log present");
            match tokio::task::spawn_blocking(move || {
                let result = log.commit(event);
                (log, result)
            })
            .await
            {
                Ok((log, result)) => {
                    self.log = Some(log);
                    result.map_err(SessionError::from)
                }
                Err(error) => Err(task_error(error)),
            }
        };
        let committed = match commit_result {
            Ok(receipt) => receipt,
            Err(error) => {
                self.fault.get_or_insert_with(|| error.to_string());
                self.publish();
                return Err(error);
            }
        };
        #[cfg(test)]
        if self.fail_after_write_at == Some(committed.record_seq.value()) {
            self.fault = Some("injected uncertain synchronization result".into());
            self.publish();
            return self.check().map(|()| committed.record_seq);
        }
        if bumps_revision {
            self.revision = self
                .revision
                .checked_add(1)
                .ok_or_else(|| SessionError::Invalid("context revision exhausted".into()))?;
        }
        self.publish();
        #[cfg(test)]
        if self.crash_after == Some(committed.record_seq.value()) {
            std::process::exit(99);
        }
        Ok(committed.record_seq)
    }

    pub(super) async fn append_message(
        &mut self,
        message: AgentMessage,
        preallocated_item_ids: &[ItemId],
        tool_origins: BTreeMap<String, ToolOrigin>,
    ) -> Result<HistoryNode, SessionError> {
        let node = self.build_history_node(message, preallocated_item_ids, tool_origins)?;
        self.commit(LogEvent::HistoryNode { node: node.clone() })
            .await?;
        Ok(node)
    }

    fn build_history_node(
        &self,
        message: AgentMessage,
        preallocated_item_ids: &[ItemId],
        tool_origins: BTreeMap<String, ToolOrigin>,
    ) -> Result<HistoryNode, SessionError> {
        let parent_id = self.state().tree().head().cloned();
        let run_id = self.state().active_run_id().cloned();
        let step_index = run_id
            .as_ref()
            .and_then(|rid| self.state().current_step_index(rid));
        let created_at = Timestamp::now_utc();

        match decode_input_envelope(message)? {
            Ok(decoded) => {
                let id = preallocated_item_ids
                    .first()
                    .cloned()
                    .unwrap_or_else(|| self.next_item_id());
                Ok(HistoryNode {
                    id,
                    parent_id,
                    run_id,
                    step_index,
                    created_at,
                    kind: NodeKind::User(UserNode {
                        delivery: decoded.delivery,
                        parts: decoded.parts,
                        input_id: Some(decoded.input_id),
                        skill: None,
                        env_delta: None,
                    }),
                })
            }
            Err(AgentMessage::Model(Message::User(user))) => {
                let mut parts = Vec::with_capacity(user.content.len());
                for part in user.content {
                    match part {
                        UserContent::Text(text) => parts.push(StoredPart::Text { text }),
                        UserContent::Image { mime_type, data } => {
                            let raw = base64::engine::general_purpose::STANDARD
                                .decode(data.trim())
                                .map_err(|err| {
                                    SessionError::InvalidInput(format!(
                                        "invalid base64 image payload: {err}"
                                    ))
                                })?;
                            let art = self.artifacts.write_image(&mime_type, &raw)?;
                            parts.push(StoredPart::Image {
                                artifact_id: art.id,
                                media_type: art.media_type,
                                bytes: art.bytes,
                            });
                        }
                    }
                }
                let id = preallocated_item_ids
                    .first()
                    .cloned()
                    .unwrap_or_else(|| self.next_item_id());
                Ok(HistoryNode {
                    id,
                    parent_id,
                    run_id,
                    step_index,
                    created_at,
                    kind: NodeKind::User(UserNode {
                        delivery: InputDelivery::Prompt,
                        parts,
                        input_id: None,
                        skill: None,
                        env_delta: None,
                    }),
                })
            }
            Err(AgentMessage::Model(Message::Assistant(assistant))) => {
                let mut blocks = Vec::with_capacity(assistant.content.len());
                let mut item_ids = Vec::with_capacity(assistant.content.len());
                for (idx, block) in assistant.content.into_iter().enumerate() {
                    let item_id = preallocated_item_ids
                        .get(idx)
                        .cloned()
                        .unwrap_or_else(|| self.next_item_id());
                    item_ids.push(item_id);
                    let stored_block = match block {
                        AssistantContent::Text(text) => AssistantBlock::Text { text },
                        AssistantContent::Thinking(thinking) => AssistantBlock::Thinking {
                            thinking: thinking.text,
                            signature: match thinking.replay {
                                Some(ReplayMetadata::AnthropicSignature(sig)) => Some(sig),
                                _ => None,
                            },
                        },
                        AssistantContent::RedactedThinking(replay) => {
                            let data = match replay {
                                ReplayMetadata::AnthropicRedacted(data)
                                | ReplayMetadata::AnthropicSignature(data) => data,
                            };
                            AssistantBlock::RedactedThinking { data }
                        }
                        AssistantContent::ToolCall(call) => AssistantBlock::ToolCall {
                            id: call.id,
                            name: call.name,
                            arguments: serde_json::Value::Object(call.arguments),
                        },
                    };
                    blocks.push(stored_block);
                }
                let id = item_ids
                    .first()
                    .cloned()
                    .unwrap_or_else(|| self.next_item_id());
                let origin = ModelOrigin {
                    provider: assistant.origin.provider,
                    api: projection::api_kind_to_str(assistant.origin.api).to_owned(),
                    model: assistant.origin.model,
                    endpoint: (!assistant.origin.endpoint.is_empty())
                        .then_some(assistant.origin.endpoint),
                };
                Ok(HistoryNode {
                    id,
                    parent_id,
                    run_id,
                    step_index,
                    created_at,
                    kind: NodeKind::Assistant(AssistantNode {
                        origin,
                        content: blocks,
                        tool_origins,
                        item_ids,
                    }),
                })
            }
            Err(AgentMessage::Model(Message::ToolResult(result))) => {
                let id = preallocated_item_ids
                    .first()
                    .cloned()
                    .unwrap_or_else(|| self.next_item_id());
                let call_state = run_id.as_ref().and_then(|rid| {
                    self.state()
                        .latest_tool_call_state(rid, &result.tool_call_id)
                });
                let settled = run_id
                    .as_ref()
                    .and_then(|rid| self.state().settled_tool(rid, &result.tool_call_id));
                let tool_name = call_state
                    .map(|rec| rec.tool_name.clone())
                    .unwrap_or_else(|| "unknown".into());
                let origin = call_state
                    .map(|rec| rec.origin.clone())
                    .unwrap_or(ToolOrigin::Dynamic);
                let artifact_id = settled
                    .and_then(|s| s.artifact_id.clone())
                    .or_else(|| call_state.and_then(|rec| rec.artifact_id.clone()));
                let details = settled
                    .and_then(|s| s.details.clone())
                    .or_else(|| call_state.and_then(|rec| rec.details.clone()));
                let approval_id = call_state.and_then(|rec| rec.approval_id.clone());
                let approval_outcome = call_state.and_then(|rec| rec.approval_outcome);
                Ok(HistoryNode {
                    id,
                    parent_id,
                    run_id,
                    step_index,
                    created_at,
                    kind: NodeKind::ToolResult(ToolResultNode {
                        call_id: result.tool_call_id,
                        tool_name,
                        origin,
                        content: result.content,
                        is_error: result.is_error,
                        truncated: false,
                        artifact_id,
                        original_bytes: None,
                        original_lines: None,
                        target_path: None,
                        details,
                        approval_id,
                        approval_outcome,
                        discovered_instructions: Vec::new(),
                    }),
                })
            }
            Err(AgentMessage::Custom { kind, .. }) => Err(SessionError::Invalid(format!(
                "unsupported custom message kind `{kind}` for history node"
            ))),
            Err(_) => Err(SessionError::Invalid(
                "unsupported agent message variant for history node".into(),
            )),
        }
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
        let session_id = self.state().session_id().clone();
        let final_record_seq = self.state().record_seq();
        let mut final_view = self.snapshot();
        // Writer ownership ends and final meta.json flushes BEFORE publishing Closed or acknowledging close.
        if let Some(log) = self.log.take() {
            if log.storage() == SessionStorage::Persisted {
                let _ = tokio::task::spawn_blocking(move || log.close()).await;
            } else {
                let _ = log.close();
            }
        }
        self.closed = true;
        self.event_seq = Sequence::new(self.event_seq.value().saturating_add(1));
        final_view.session.loaded = false;
        final_view.session.status = SessionStatus::Closed;
        final_view.session.event_seq = Some(self.event_seq);
        self.snapshots.send_replace(final_view);
        let _ = self.events.send(ServerEvent::new(
            fresh_event_id(),
            Timestamp::now_utc(),
            session_id,
            self.event_seq,
            final_record_seq,
            ServerEventPayload::SessionClosed {
                reason: close_reason,
            },
        ));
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
            .ok_or_else(|| {
                SessionError::Store(StoreError::StaleRun {
                    expected: self.active.as_ref().map(|active| active.id.clone()),
                    actual: run_id.clone(),
                })
            })
    }

    pub(super) fn busy_error(&self) -> SessionError {
        SessionError::Store(StoreError::Busy {
            active_run_id: self.active.as_ref().map(|active| active.id.clone()),
        })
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
                let _ = reply.send(Ok(self.state().approvals_list(status)));
            }
            Command::Approval { approval_id, reply } => {
                let result = self
                    .state()
                    .approval_by_id(&approval_id)
                    .ok_or_else(|| SessionError::Store(StoreError::UnknownApproval(approval_id)));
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
                if let Some(run) = self.state().settled_run(&run_id) {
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
                    let _ = reply.send(Err(SessionError::Store(StoreError::UnknownRun(run_id))));
                }
            }
            Command::Run { run_id, reply } => {
                let result = self
                    .state()
                    .run_snapshot(&run_id, self.is_cancelling())
                    .ok_or_else(|| SessionError::Store(StoreError::UnknownRun(run_id)));
                let _ = reply.send(result);
            }
            Command::Runs {
                order,
                cursor,
                limit,
                reply,
            } => {
                let result = self
                    .state()
                    .query_runs_with_cancelling(
                        RunQuery {
                            order,
                            cursor,
                            limit,
                        },
                        self.is_cancelling(),
                    )
                    .map_err(SessionError::from);
                let _ = reply.send(result);
            }
            Command::Steps {
                run_id,
                cursor,
                limit,
                reply,
            } => {
                let result = self
                    .state()
                    .query_steps(&run_id, PageQuery { cursor, limit })
                    .map_err(SessionError::from);
                let _ = reply.send(result);
            }
            Command::Items { query, reply } => {
                let result = self.state().query_items(query).map_err(SessionError::from);
                let _ = reply.send(result);
            }
            Command::Error { run_id, reply } => {
                let result = if self.state().has_run(&run_id) {
                    Ok(self.errors.get(&run_id).cloned())
                } else {
                    Err(SessionError::Store(StoreError::UnknownRun(run_id)))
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
                    self.state()
                        .run_snapshot(&run_id, self.is_cancelling())
                        .ok_or_else(|| SessionError::Store(StoreError::UnknownRun(run_id)))
                });
                let _ = reply.send(response);
            }
            Command::Tree {
                include_items,
                reply,
            } => {
                let _ = reply.send(Ok(self.state().tree_view(include_items)));
            }
            Command::Projection { reply } => {
                let _ = reply.send(self.projection());
            }
            Command::Pending { reply } => {
                let pending = self
                    .state()
                    .unconsumed_inputs()
                    .into_iter()
                    .map(|queued| stored_parts_to_protocol_input(&queued.parts))
                    .collect();
                let _ = reply.send(Ok(pending));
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
            Command::ApplyOpenOverrides { overrides, reply } => {
                let result = self.apply_open_overrides(overrides).await;
                let _ = reply.send(result);
            }
            Command::Checkout { item_id, reply } => {
                let result = if self.active.is_some() {
                    Err(self.busy_error())
                } else {
                    match self.state().resolve_boundary_node(item_id.as_ref(), false) {
                        Ok(target_node) => self
                            .commit(LogEvent::BranchSelected {
                                head_node_id: target_node,
                            })
                            .await
                            .map(|seq| {
                                self.emit_session_updated();
                                (self.state().tree().head().cloned(), seq)
                            }),
                        Err(err) => Err(err.into()),
                    }
                };
                let _ = reply.send(result);
            }
            Command::Compact {
                instructions,
                summary,
                retained_from_item_id,
                reply,
            } => {
                let result = if self.active.is_some() {
                    Err(self.busy_error())
                } else {
                    self.manual_compact(instructions, summary, retained_from_item_id)
                        .await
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
            let updated_at = Timestamp::now_utc();
            let title = patch.title.map(|value| TitleUpdate {
                value,
                source: TitleSource::User,
            });
            let archive = patch.archived.map(|archived| {
                if archived {
                    ArchiveUpdate::Archive {
                        at: updated_at.clone(),
                    }
                } else {
                    ArchiveUpdate::Unarchive
                }
            });
            self.commit(LogEvent::SessionMetadataUpdated(SessionMetadataPatch {
                title,
                metadata: patch.metadata,
                archive,
                model: new_model_ref,
                updated_at,
            }))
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

    async fn apply_open_overrides(
        &mut self,
        overrides: OpenSessionOverrides,
    ) -> Result<ProtocolSession, SessionError> {
        self.check()?;
        if overrides.is_empty() {
            return Ok(self.session_snapshot());
        }
        if self.active.is_some() {
            return Err(self.busy_error());
        }
        if let Some(max_steps) = overrides.max_steps
            && max_steps == 0
        {
            return Err(SessionError::Invalid("max_steps must be positive".into()));
        }
        if let Some(timeout) = overrides.approval_timeout
            && (timeout.is_zero() || tokio::time::Instant::now().checked_add(timeout).is_none())
        {
            return Err(SessionError::Invalid(
                "approval timeout must be positive and representable".into(),
            ));
        }
        if let Some((_, ref model, _)) = overrides.model_switch
            && !model.capabilities.tool_calling
        {
            return Err(SessionError::Invalid(
                "model must support tool calling".into(),
            ));
        }

        if let Some(mode) = overrides.permission_mode {
            self.set_permission_mode(mode)?;
        }
        if let Some(max_steps) = overrides.max_steps {
            self.settings.max_steps = max_steps;
        }
        if let Some(timeout) = overrides.approval_timeout {
            self.approvals.options.timeout = Some(timeout);
        }

        let mut model_changed = false;
        if let Some((client, model, opts)) = overrides.model_switch {
            let new_model_ref = SessionModelRef {
                id: model.key.id.clone(),
                provider: Some(model.key.provider.clone()),
            };
            if &new_model_ref != self.state().model() {
                self.commit(LogEvent::SessionMetadataUpdated(SessionMetadataPatch {
                    title: None,
                    metadata: None,
                    archive: None,
                    model: Some(new_model_ref),
                    updated_at: Timestamp::now_utc(),
                }))
                .await?;
                model_changed = true;
            }
            self.environment.client = client;
            self.environment.model = model;
            self.environment.options = opts;
        } else if let Some(ref opts) = overrides.options {
            self.environment.options = apply_model_options_patch(&self.environment.options, opts);
        }

        if model_changed {
            self.emit_session_updated();
        } else {
            self.publish();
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
        let effective_max_steps = max_steps.unwrap_or(self.settings.max_steps);
        if effective_max_steps == 0 {
            return Err(SessionError::Invalid("max_steps must be positive".into()));
        }
        let (parts, user_content) = validate_and_store_input(&input, &self.artifacts)?;
        let had_title = self.state().title().is_some();
        let run_id = self.state().next_run_id();
        let created_at = Timestamp::now_utc();
        let accepted_seq = self
            .commit(LogEvent::RunAccepted(RunAcceptedEvent {
                run_id: run_id.clone(),
                parts: parts.clone(),
                max_steps: effective_max_steps,
                created_at,
            }))
            .await?;
        if !had_title && self.state().title().is_some() {
            self.emit_session_updated();
        }
        let created_run = self
            .state()
            .run_snapshot(&run_id, false)
            .expect("accepted run exists");
        self.emit(ServerEventPayload::RunCreated {
            run: Box::new(created_run.clone()),
        });
        let input_msg = input_message(
            accepted_seq.to_string(),
            InputDelivery::Prompt,
            parts,
            user_content,
        );
        self.last_error = None;
        self.current_step_retries = 0;
        self.pending_failed_step = None;
        let tool_origins = self.current_tool_origins();
        let projection = match self.projection() {
            Ok(proj) => proj,
            Err(error) => {
                self.settle(run_id.clone(), Err(error), false).await;
                self.publish();
                return Ok(self
                    .state()
                    .run_snapshot(&run_id, self.is_cancelling())
                    .unwrap_or(created_run));
            }
        };
        match execution::prepare(
            self.state().session_id().clone(),
            run_id.clone(),
            input_msg,
            &self.environment,
            &self.settings,
            effective_max_steps,
            options_override,
            projection,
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
            .state()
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
        let active = self.current(run_id)?;
        if self.closing || active.cancellation.is_cancelled() {
            return Err(SessionError::Store(StoreError::StaleRun {
                expected: None,
                actual: run_id.clone(),
            }));
        }
        let control = active.control.clone();
        let (parts, user_content) = validate_and_store_input(&input, &self.artifacts)?;
        let input_id = format!(
            "inp_{}",
            fresh_event_id().as_str().trim_start_matches("evt_")
        );
        let seq = self
            .commit(LogEvent::InputQueued(InputQueuedEvent {
                run_id: run_id.clone(),
                input_id: input_id.clone(),
                parts: parts.clone(),
                delivery,
            }))
            .await?;
        let msg = input_message(input_id, delivery, parts, user_content);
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
                    self.commit(LogEvent::RunStarted {
                        run_id: run_id.clone(),
                        started_at: Timestamp::now_utc(),
                    })
                    .await?;
                    if let Some(run) = self.state().run_snapshot(&run_id, false) {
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
                    if !self.state().step_started(&run_id, step_index) {
                        self.current_step_retries = 0;
                        self.pending_failed_step = None;
                        self.commit(LogEvent::StepStarted {
                            run_id: run_id.clone(),
                            step_index,
                            model_id: model_id.clone(),
                            started_at: Timestamp::now_utc(),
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
                let result = self.check_run(&run_id).and_then(|()| {
                    let projection = self.projection()?;
                    let messages = projection.messages.clone();
                    Ok(ContextSnapshot {
                        projection,
                        revision: self.revision,
                        request: self.environment.request(messages),
                    })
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
                candidate,
                budget,
                reply,
            } => {
                let result = self
                    .accept_summary(&run_id, revision, candidate, budget)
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
            .state()
            .step_summary(&run_id, report.step_index)
            .cloned();
        let now = Timestamp::now_utc();
        let summary = if let Some(mut step) = existing {
            step.status = report.status;
            step.finish_reason = Some(report.finish_reason);
            step.usage = report.usage;
            step.retry_count = self.current_step_retries;
            step.completed_at = Some(now);
            step
        } else {
            StepSummary {
                step_index: report.step_index,
                run_id: run_id.clone(),
                session_id: self.state().session_id().clone(),
                status: report.status,
                model_id: self.environment.model.key.id.clone(),
                usage: report.usage,
                finish_reason: Some(report.finish_reason),
                item_ids: Vec::new(),
                retry_count: self.current_step_retries,
                started_at: now.clone(),
                completed_at: Some(now),
            }
        };
        let head_before = self.state().tree().head().cloned();
        self.commit(LogEvent::StepCompleted(StepCompletedEvent {
            summary: summary.clone(),
            head_before,
            context: None,
        }))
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
        let projected = self.projection()?;
        if !projection::same_committed_messages(context.context.messages(), &projected.messages) {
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
                let node = self
                    .append_message(message, &preallocated, tool_origins)
                    .await?;
                let step_index = node.step_index.unwrap_or(1);
                let items = self.state().project_node_items(&node);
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
                let details = result.details.map(|val| match val {
                    serde_json::Value::Object(map) => map,
                    other => {
                        let mut map = serde_json::Map::new();
                        map.insert("value".into(), other);
                        map
                    }
                });
                self.commit(LogEvent::ToolSettled(ToolSettledEvent {
                    run_id: run_id.clone(),
                    call_id: call.id.clone(),
                    content: result.content.clone(),
                    artifact_id: None,
                    details,
                    is_error: result.is_error,
                    final_result: stage == ToolResultStage::Final,
                }))
                .await?;
                if stage == ToolResultStage::Final
                    && let Some(rec) = self.state().latest_tool_call_state(run_id, &call.id)
                    && let Some(item) = self.state().build_tool_call_item(&rec.node_id, &call.id)
                {
                    let step_index = self.state().current_step_index(run_id).unwrap_or(1);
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
        instructions: Option<String>,
        summary: Option<String>,
        retained_from_item_id: Option<ItemId>,
    ) -> Result<(Item, Sequence), SessionError> {
        self.check()?;
        let (summarized_through, retained_from) = self
            .state()
            .resolve_compaction_boundary(retained_from_item_id.as_ref())?;
        let projection = self.projection()?;
        let retained_idx = projection
            .sources
            .iter()
            .position(|id| id == &retained_from)
            .ok_or_else(|| {
                SessionError::Store(StoreError::InvalidCompactionBoundary(
                    "retention node is not present in projected context".into(),
                ))
            })?;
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
                    instructions.as_deref(),
                    CancellationToken::new(),
                )
                .await?
            }
        };
        let node = HistoryNode {
            id: self.next_item_id(),
            parent_id: self.state().tree().head().cloned(),
            run_id: None,
            step_index: None,
            created_at: Timestamp::now_utc(),
            kind: NodeKind::Compaction(CompactionNode {
                trigger: ContextTrigger::Manual,
                summarized_through,
                retained_from,
                is_split_run: false,
                summary: text,
                focus_instructions: instructions,
                working_set: WorkingSet::default(),
                tokens_before: None,
                tokens_after: None,
            }),
        };
        let seq = self
            .commit(LogEvent::HistoryNode { node: node.clone() })
            .await?;
        let compaction_item = self
            .state()
            .project_node_items(&node)
            .into_iter()
            .next()
            .expect("compaction node projects one item");
        self.emit_session_updated();
        Ok((compaction_item, seq))
    }

    async fn accept_summary(
        &mut self,
        run_id: &RunId,
        revision: u64,
        candidate: CompactionCandidate,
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
        let node = HistoryNode {
            id: self.next_item_id(),
            parent_id: self.state().tree().head().cloned(),
            run_id: Some(run_id.clone()),
            step_index: self.state().current_step_index(run_id),
            created_at: Timestamp::now_utc(),
            kind: NodeKind::Compaction(CompactionNode {
                trigger: ContextTrigger::Auto,
                summarized_through: candidate.summarized_through,
                retained_from: candidate.retained_from,
                is_split_run: false,
                summary: candidate.summary,
                focus_instructions: candidate.focus_instructions,
                working_set: WorkingSet::default(),
                tokens_before: None,
                tokens_after: None,
            }),
        };
        let event = LogEvent::HistoryNode { node };
        let simulated = self.state().simulate_event(event.clone())?;
        let simulated_projection = projection::project_state(&simulated, &self.artifacts)?;
        let bytes = execution::model_messages_bytes(&simulated_projection.messages)
            .map_err(|error| SessionError::Invalid(error.to_string()))?;
        if bytes > budget {
            return Err(SessionError::Invalid(
                "generated summary still exceeds context budget".into(),
            ));
        }
        self.commit(event).await?;
        self.projection()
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
            let unsettled = self.state().unsettled_steps(&run_id);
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
        let pending = self
            .state()
            .tree()
            .pending_calls_at(self.state().tree().head())?;
        for call_id in pending {
            let result = if let Some(settled) = self.state().settled_tool(run_id, &call_id) {
                ToolResultMessage {
                    tool_call_id: call_id,
                    content: settled.content.clone(),
                    is_error: settled.is_error,
                }
            } else {
                let content = if self.state().was_tool_started(run_id, &call_id) {
                    "execution stopped after tool start; side effects may have occurred; call was not replayed"
                } else {
                    "execution stopped before tool start; tool was not executed"
                };
                self.commit(LogEvent::ToolSettled(ToolSettledEvent {
                    run_id: run_id.clone(),
                    call_id: call_id.clone(),
                    content: content.into(),
                    artifact_id: None,
                    details: None,
                    is_error: true,
                    final_result: true,
                }))
                .await?;
                if let Some(rec) = self.state().latest_tool_call_state(run_id, &call_id)
                    && let Some(item) = self.state().build_tool_call_item(&rec.node_id, &call_id)
                {
                    let step_index = self.state().current_step_index(run_id).unwrap_or(1);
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
        let mut assistant_from_result: Option<rpi_ai::AssistantMessage> = None;
        let (mut status, mut incomplete_details, mut diagnostic) = match report {
            Ok(report) if report.reached_max_steps => {
                if let Ok(ref res) = report.result {
                    assistant_from_result = execution::final_assistant(&res.new_messages).cloned();
                }
                (
                    RunStatus::Incomplete,
                    Some(IncompleteDetails {
                        reason: IncompleteReason::MaxSteps,
                    }),
                    None,
                )
            }
            Ok(report) => match report.result {
                Ok(result) => {
                    assistant_from_result =
                        execution::final_assistant(&result.new_messages).cloned();
                    match result.outcome {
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
                    }
                }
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

        // Fall back to committed nodes for this run if `RunResult` wasn't returned.
        let text = if let Some(ref message) = assistant_from_result {
            message.text()
        } else {
            self.state()
                .active_nodes()
                .into_iter()
                .rev()
                .find_map(|node| {
                    if node.run_id.as_ref() != Some(&run_id) {
                        return None;
                    }
                    let NodeKind::Assistant(assistant) = &node.kind else {
                        return None;
                    };
                    if assistant
                        .content
                        .iter()
                        .any(|b| matches!(b, AssistantBlock::ToolCall { .. }))
                    {
                        return None;
                    }
                    let mut out = String::new();
                    for block in &assistant.content {
                        if let AssistantBlock::Text { text } = block {
                            out.push_str(text);
                        }
                    }
                    Some(out)
                })
                .unwrap_or_default()
        };

        if status == RunStatus::Completed {
            match assistant_from_result.as_ref() {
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

        let run_snap = self
            .state()
            .run_snapshot(&run_id, false)
            .expect("accepted run exists");
        let error_body = diagnostic.as_ref().map(SessionError::to_api_error);
        let settled_run = Run {
            id: run_id.clone(),
            session_id: self.state().session_id().clone(),
            status,
            max_steps: run_snap.max_steps,
            step_count: run_snap.step_count,
            current_step_index: None,
            required_action: None,
            output_text: (!text.is_empty()).then_some(text),
            incomplete_details,
            error: error_body.clone(),
            usage: run_snap.usage,
            created_at: run_snap.created_at,
            started_at: run_snap.started_at,
            completed_at: Some(Timestamp::now_utc()),
        };

        let settlement = match self
            .commit(LogEvent::RunSettled {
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
