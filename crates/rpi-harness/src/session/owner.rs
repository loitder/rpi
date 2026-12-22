//! The single owner of a conversation's state, persistence, four-layer context governance,
//! and execution lifecycle.

use super::{
    SessionHandle, SessionStatus, SessionView,
    command::{Command, OpenSessionOverrides, Reply},
    input::{stored_parts_to_protocol_input, validate_and_store_input},
};
use crate::{
    ApprovalMode, InstructionSource, ResourceCatalog, SessionError, SessionOptions,
    WorkspaceOptions,
    context::{
        BuildEnvironment, SessionContext,
        budget::WindowBudget,
        build::{BASE_SYSTEM_PROMPT, api_kind_to_str},
        build_session_context, canonical_model_id,
        govern::{
            CompactionPlan, PruneMode, active_window_nested_paths, build_context_overflow_error,
            evaluate_prune, execute_compaction_plan, fold_step_tool_batch_sync,
            is_effective_overflow_relief, materialize_prune_plan_artifacts, plan_compaction,
            recheck_stage_a_after_hook, simulate_post_compaction_tokens,
            unpack_and_strip_tool_output_meta, wrap_tool_for_stage_a,
        },
    },
    execution::{
        self, ActiveRun, CommitFact, Environment, OverflowAction, PrepareStepOutcome, Request,
        RunReport, StepEndReport,
    },
    options::apply_model_options_patch,
};
use base64::Engine as _;
use rpi_agent::{
    AgentContext, AgentMessage, AgentToolResult, BoxFuture, CancellationToken, LoopOutcome,
    ModelRetryDecision, RequestContext, RequestUpdate, ToolResultStage,
};
use rpi_ai::{
    AssistantContent, Client, Message, Model, RequestOptions, ResolvedModel, StopReason,
    SystemBlock, ToolCall, ToolResultMessage, UserContent, UserMessage, message::ReplayMetadata,
};
use rpi_protocol::{
    ApiErrorBody, ApprovalOutcome, ContextTrigger, ExpandSkillResponse, IncompleteDetails,
    IncompleteReason, Input, InputDelivery, Item, ItemId, PruneSessionRequest,
    PruneSessionResponse, RecoverySummary, ResourceEntry, Run, RunId, RunStatus, Sequence,
    ServerEvent, ServerEventPayload, Session as ProtocolSession, SessionCloseReason,
    SessionContextView, SessionId, SessionModelRef, SessionResources, SessionStorage,
    StepFinishReason, StepStatus, StepSummary, Timestamp, TitleSource, ToolDeclaration, ToolOrigin,
    UpdateSessionRequest, Usage,
};
use rpi_session::{
    ArchiveUpdate, ArtifactStore, AssistantBlock, AssistantNode, CompactionNode,
    ContextPrunedEvent, CreateSessionOptions, EnvDelta, EnvironmentSnapshot, FrozenEnvironment,
    HistoryNode, InputQueuedEvent, InstructionEntry, LiveSessionOverlay, LogEvent, ModelOrigin,
    ModelWindowSnapshot, NodeKind, RunAcceptedEvent, RunQuery, RuntimeEnvSnapshot, SessionLog,
    SessionMetadataPatch, SessionState, StepCompletedEvent, StoreError, StoredPart, TitleUpdate,
    ToolResultNode, ToolSettledEvent, UserNode, fresh_event_id, item_id_for_number,
};
use sha2::{Digest, Sha256};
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

struct LoadedWorkspaceResources {
    sources: Vec<InstructionSource>,
    catalog: ResourceCatalog,
}

struct ManualCompactionOutcome {
    plan: CompactionPlan,
    summary_res: Result<String, SessionError>,
    reply: Reply<(Item, Sequence)>,
}

struct ActiveCompaction {
    cancellation: CancellationToken,
    future: BoxFuture<'static, Box<ManualCompactionOutcome>>,
}

pub(crate) struct Session {
    log: Option<SessionLog>,
    pub(super) artifacts: ArtifactStore,
    pub(super) approvals: super::approval::Approvals,
    fault: Option<String>,
    pub(super) settings: WorkspaceOptions,
    resources: LoadedWorkspaceResources,
    pub(super) frozen_env: FrozenEnvironment,
    system_override: Option<Vec<SystemBlock>>,
    last_observed_runtime_env: RuntimeEnvSnapshot,
    pub(super) environment: Environment,
    pub(super) active: Option<ActiveRun>,
    compacting: Option<ActiveCompaction>,
    settled_tool_metas: BTreeMap<String, crate::context::govern::ToolOutputMeta>,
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
        if settings.max_steps == 0 || settings.bash_timeout.is_zero() {
            return Err(SessionError::Invalid(
                "max_steps and bash_timeout must be positive".into(),
            ));
        }
        settings.context.validate()?;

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
        let instruction_sources =
            crate::resources::load(&settings.cwd, &settings.global_instruction_files).await?;
        let catalog = crate::skills::ResourceCatalog::discover(settings).await?;

        let is_open = matches!(source, Source::Open(_));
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
        let (mut log, recovered) =
            tokio::task::spawn_blocking(move || Self::load_log(source, &cwd, create_opts))
                .await
                .map_err(task_error)??;

        let artifacts = log.artifacts();
        let (tools, declarations, registry) =
            crate::extensions::assemble_workspace_tools(settings, &sandbox_mode, &artifacts);
        let context = match AgentContext::new()
            .with_system(vec![SystemBlock::new(BASE_SYSTEM_PROMPT)])
            .with_tools(tools)
        {
            Ok(ctx) => ctx,
            Err(err) => {
                let _ = tokio::task::spawn_blocking(move || log.close()).await;
                return Err(err.into());
            }
        };

        let frozen_env = build_frozen_environment(&instruction_sources, &catalog, declarations);
        let runtime_env = detect_runtime_env(
            settings.permissions.mode,
            &sandbox_mode,
            log.state().workspace().repo_root.as_deref(),
            log.state().workspace().git_branch.as_deref(),
        );

        // For newly created sessions (`Memory`, `Draft`, or `Persisted`), freeze the opening
        // `EnvironmentSnapshot` at `recordSeq = 2` (buffered in memory for `Draft` sessions).
        if !is_open {
            let model_snap = ModelWindowSnapshot {
                id: canonical_model_id(&options.model),
                context_window: options.model.context_window,
                max_output_tokens: options.model.max_output_tokens,
            };
            let env_event =
                build_env_snapshot_event(&frozen_env, model_snap, runtime_env.clone(), &artifacts);
            let commit_res = if log.storage() == SessionStorage::Memory {
                env_event.and_then(|ev| log.commit(ev).map_err(SessionError::from))
            } else {
                let (returned_log, res) = tokio::task::spawn_blocking(move || {
                    let res = env_event.and_then(|ev| log.commit(ev).map_err(SessionError::from));
                    (log, res)
                })
                .await
                .map_err(task_error)?;
                log = returned_log;
                res
            };
            if let Err(err) = commit_res {
                let _ = tokio::task::spawn_blocking(move || log.close()).await;
                return Err(err);
            }
        }

        let state = log.state();
        let last_observed_runtime_env = state
            .latest_environment_snapshot()
            .map(|e| e.runtime.clone())
            .unwrap_or(runtime_env);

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
            resources: LoadedWorkspaceResources {
                sources: instruction_sources,
                catalog,
            },
            frozen_env,
            system_override: None,
            last_observed_runtime_env,
            environment: Environment {
                client: options.client,
                model: options.model,
                options: options.request_options,
                context,
            },
            active: None,
            compacting: None,
            settled_tool_metas: BTreeMap::new(),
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

    pub(super) fn is_busy(&self) -> bool {
        self.active.is_some() || self.compacting.is_some()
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

    fn resolved_target_model(&self) -> ResolvedModel {
        self.environment
            .client
            .resolve_model(&self.environment.model)
    }

    fn compile_session_context(&self) -> Result<SessionContext, SessionError> {
        let resolved = self.resolved_target_model();
        let env = BuildEnvironment::new(
            &self.frozen_env,
            &resolved,
            !self.closed,
            &self.settings.context,
        )
        .with_system_override(self.system_override.as_deref());
        build_session_context(self.state(), &self.artifacts, &env)
    }

    fn current_runtime_env(&self) -> RuntimeEnvSnapshot {
        let (sandbox_mode, _, _) = self.effective_sandbox_status();
        detect_runtime_env(
            self.settings.permissions.mode,
            &sandbox_mode,
            self.state().workspace().repo_root.as_deref(),
            self.state().workspace().git_branch.as_deref(),
        )
    }

    fn observe_env_delta_for_user_turn(&mut self) -> Option<EnvDelta> {
        let current = self.current_runtime_env();
        let mut delta = EnvDelta::default();
        let mut changed = false;

        if current.permission_mode != self.last_observed_runtime_env.permission_mode {
            delta.permission_mode = Some(current.permission_mode.clone());
            changed = true;
        }
        if current.sandbox != self.last_observed_runtime_env.sandbox {
            delta.sandbox = Some(current.sandbox.clone());
            changed = true;
        }
        if current.git_branch != self.last_observed_runtime_env.git_branch
            && let Some(branch) = &current.git_branch
        {
            delta.git_branch = Some(branch.clone());
            changed = true;
        }

        if changed {
            self.last_observed_runtime_env = current;
            Some(delta)
        } else {
            None
        }
    }

    async fn freeze_current_environment_snapshot(&mut self) -> Result<(), SessionError> {
        let runtime_env = self.current_runtime_env();
        let model_snap = ModelWindowSnapshot {
            id: canonical_model_id(&self.environment.model),
            context_window: self.environment.model.context_window,
            max_output_tokens: self.environment.model.max_output_tokens,
        };
        let frozen = self.frozen_env.clone();
        let artifacts = self.artifacts.clone();
        let event = tokio::task::spawn_blocking(move || {
            build_env_snapshot_event(&frozen, model_snap, runtime_env, &artifacts)
        })
        .await
        .map_err(task_error)??;
        if let LogEvent::EnvironmentSnapshot(ref snap) = event {
            self.last_observed_runtime_env = snap.runtime.clone();
        }
        self.commit(event).await?;
        Ok(())
    }

    async fn maybe_refresh_compaction_baseline_env(&mut self) -> Result<(), SessionError> {
        let current = self.current_runtime_env();
        let needs_refresh = match self.state().latest_environment_snapshot() {
            Some(latest) => latest.runtime != current,
            None => true,
        };
        if needs_refresh {
            self.freeze_current_environment_snapshot().await?;
        }
        Ok(())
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
            || self
                .compacting
                .as_ref()
                .is_some_and(|c| c.cancellation.is_cancelled())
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
        } else if self.is_busy() {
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
                .catalog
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
            LogEvent::HistoryNode { .. }
                | LogEvent::BranchSelected { .. }
                | LogEvent::ContextPruned(_)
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
        &mut self,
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

        match message {
            AgentMessage::Model(Message::User(user)) => {
                let matched_input_id = self.active.as_mut().and_then(|active| {
                    active.input_tracker.pop_next_user_input_id(&active.control)
                });

                let queued_record = matched_input_id.as_deref().and_then(|input_id| {
                    self.state()
                        .unconsumed_inputs()
                        .into_iter()
                        .find(|q| q.input_id == input_id)
                        .cloned()
                });

                let (delivery, parts, input_id) = if let Some(queued) = queued_record {
                    (queued.delivery, queued.parts, Some(queued.input_id))
                } else {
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
                    (InputDelivery::Prompt, parts, None)
                };

                let env_delta = self.observe_env_delta_for_user_turn();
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
                        delivery,
                        parts,
                        input_id,
                        skill: None,
                        env_delta,
                    }),
                })
            }
            AgentMessage::Model(Message::Assistant(assistant)) => {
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
                    api: api_kind_to_str(assistant.origin.api).to_owned(),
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
            AgentMessage::Model(Message::ToolResult(result)) => {
                let id = preallocated_item_ids
                    .first()
                    .cloned()
                    .unwrap_or_else(|| self.next_item_id());
                let meta = self
                    .settled_tool_metas
                    .remove(&result.tool_call_id)
                    .unwrap_or_default();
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
                let artifact_id = meta
                    .artifact_id
                    .or_else(|| settled.and_then(|s| s.artifact_id.clone()))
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
                        truncated: meta.truncated,
                        artifact_id,
                        original_bytes: meta.original_bytes,
                        original_lines: meta.original_lines,
                        target_path: meta.target_path,
                        details,
                        approval_id,
                        approval_outcome,
                        discovered_instructions: meta.discovered_instructions,
                    }),
                })
            }
            AgentMessage::Custom { kind, .. } => Err(SessionError::Invalid(format!(
                "unsupported custom message kind `{kind}` for history node"
            ))),
            _ => Err(SessionError::Invalid(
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
            ManualCompactionFinished(Box<ManualCompactionOutcome>),
        }
        loop {
            if self.closing && !self.is_busy() {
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
                compact_result = async {
                    match self.compacting.as_mut() {
                        Some(compacting) => compacting.future.as_mut().await,
                        None => std::future::pending().await,
                    }
                } => Event::ManualCompactionFinished(compact_result),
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
                Event::ManualCompactionFinished(outcome) => {
                    self.finish_manual_compaction(outcome.plan, outcome.summary_res, outcome.reply)
                        .await;
                }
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
        if let Some(compacting) = &self.compacting {
            compacting.cancellation.cancel();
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

    fn current_mut(&mut self, run_id: &RunId) -> Result<&mut ActiveRun, SessionError> {
        let expected = self.active.as_ref().map(|a| a.id.clone());
        self.active
            .as_mut()
            .filter(|active| &active.id == run_id)
            .ok_or_else(|| {
                SessionError::Store(StoreError::StaleRun {
                    expected,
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
                } else if self.is_busy() {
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
            Command::Steps { query, reply } => {
                let result = self.state().query_steps(query).map_err(SessionError::from);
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
                let result = self.current_mut(&run_id).map(|active| {
                    active.input_tracker.clear_unconsumed(&active.control);
                });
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
            Command::Tree { reply } => {
                let _ = reply.send(Ok(self.state().tree_view()));
            }
            Command::Node { node_id, reply } => {
                let result = self
                    .state()
                    .get_node(&node_id)
                    .cloned()
                    .map_err(SessionError::from);
                let _ = reply.send(result);
            }
            Command::Context { reply } => {
                let result = self.context_view().await;
                let _ = reply.send(result);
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
            Command::Options { options, reply } => {
                let result = if self.is_busy() {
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
                let result = if self.is_busy() {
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
            Command::Prune { request, reply } => {
                let result = if self.is_busy() {
                    Err(self.busy_error())
                } else {
                    self.manual_prune(request).await
                };
                let _ = reply.send(result);
            }
            Command::Compact {
                instructions,
                summary,
                retained_from_item_id,
                reply,
            } => {
                if self.closing {
                    let _ = reply.send(Err(SessionError::ShuttingDown));
                } else if self.is_busy() {
                    let _ = reply.send(Err(self.busy_error()));
                } else {
                    self.start_manual_compact(instructions, summary, retained_from_item_id, reply)
                        .await;
                }
            }
            Command::Close {
                force,
                reason,
                reply,
            } => {
                if !force && self.is_busy() {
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

    async fn context_view(&mut self) -> Result<SessionContextView, SessionError> {
        self.check()?;
        let state = self.state().clone();
        let artifacts = self.artifacts.clone();
        let frozen = self.frozen_env.clone();
        let resolved = self.resolved_target_model();
        let loaded = !self.closed;
        let options = self.settings.context.clone();
        let sys_override = self.system_override.clone();
        tokio::task::spawn_blocking(move || {
            let env = BuildEnvironment::new(&frozen, &resolved, loaded, &options)
                .with_system_override(sys_override.as_deref());
            build_session_context(&state, &artifacts, &env).map(|c| c.view)
        })
        .await
        .map_err(task_error)?
    }

    async fn manual_prune(
        &mut self,
        request: PruneSessionRequest,
    ) -> Result<PruneSessionResponse, SessionError> {
        self.check()?;
        let compiled = self.compile_session_context()?;
        let window_budget = WindowBudget::compute(
            self.environment.model.context_window,
            self.environment.model.max_output_tokens,
            &self.settings.context,
        );
        let now = Timestamp::now_utc();
        let Some(plan) = evaluate_prune(
            self.state(),
            &compiled,
            window_budget,
            &self.settings.context,
            self.environment.model.api,
            PruneMode::Manual {
                protect_recent_tokens: request.protect_recent_tokens,
            },
            &now,
        ) else {
            return Ok(PruneSessionResponse {
                pruned_count: 0,
                saved_tokens: 0,
                record_seq: self.state().record_seq(),
            });
        };

        let artifacts = self.artifacts.clone();
        let plan =
            tokio::task::spawn_blocking(move || materialize_prune_plan_artifacts(plan, &artifacts))
                .await
                .map_err(task_error)??;

        let pruned_count = plan.targets.len();
        let saved_tokens = plan.total_saved_tokens;
        let anchor_item_id = plan.anchor_node_id.clone();
        let trigger = plan.trigger;
        let seq = self
            .commit(LogEvent::ContextPruned(ContextPrunedEvent {
                anchor_node_id: plan.anchor_node_id,
                trigger,
                targets: plan.targets,
            }))
            .await?;

        self.emit(ServerEventPayload::ContextPruned {
            anchor_item_id,
            trigger,
            pruned_count,
            saved_tokens,
        });
        self.emit_session_updated();

        Ok(PruneSessionResponse {
            pruned_count,
            saved_tokens,
            record_seq: seq,
        })
    }

    async fn start_manual_compact(
        &mut self,
        instructions: Option<String>,
        summary: Option<String>,
        retained_from_item_id: Option<ItemId>,
        reply: Reply<(Item, Sequence)>,
    ) {
        if let Err(err) = self.check() {
            let _ = reply.send(Err(err));
            return;
        }
        let compiled = match self.compile_session_context() {
            Ok(c) => c,
            Err(err) => {
                let _ = reply.send(Err(err));
                return;
            }
        };
        let window_budget = WindowBudget::compute(
            self.environment.model.context_window,
            self.environment.model.max_output_tokens,
            &self.settings.context,
        );

        let plan = match plan_compaction(
            self.state(),
            &compiled,
            &self.frozen_env,
            window_budget,
            ContextTrigger::Manual,
            retained_from_item_id.as_ref(),
            instructions,
            false,
            None,
            self.revision,
        ) {
            Ok(Some(plan)) => plan,
            Ok(None) => {
                let _ = reply.send(Err(SessionError::Store(
                    StoreError::InvalidCompactionBoundary(
                        "not enough complete conversation turns to compact".into(),
                    ),
                )));
                return;
            }
            Err(err) => {
                let _ = reply.send(Err(err));
                return;
            }
        };

        // Fast synchronous path when caller provides an explicit summary string (zero LLM wait).
        if let Some(explicit_text) = summary {
            if explicit_text.trim().is_empty() {
                let _ = reply.send(Err(SessionError::Invalid(
                    "compaction summary must not be blank".into(),
                )));
                return;
            }
            self.finish_manual_compaction(plan, Ok(explicit_text), reply)
                .await;
            return;
        }

        // Non-blocking background summarization future polled in `Session::serve`'s `tokio::select!`.
        let cancellation = CancellationToken::new();
        let token = cancellation.clone();
        let client = self.environment.client.clone();
        let model = self.environment.model.clone();
        let future = Box::pin(async move {
            let summary_res = execute_compaction_plan(&client, &model, &plan, token).await;
            Box::new(ManualCompactionOutcome {
                plan,
                summary_res,
                reply,
            })
        });
        self.compacting = Some(ActiveCompaction {
            cancellation,
            future,
        });
        self.publish();
    }

    async fn finish_manual_compaction(
        &mut self,
        plan: CompactionPlan,
        summary_res: Result<String, SessionError>,
        reply: Reply<(Item, Sequence)>,
    ) {
        self.compacting = None;
        let result = async {
            self.check()?;
            if self.closing {
                return Err(SessionError::ShuttingDown);
            }
            if self.revision != plan.revision_at_plan
                || self.state().tree().head() != Some(&plan.head_at_plan)
            {
                return Err(SessionError::Invalid("compaction context changed".into()));
            }
            let summary_text = summary_res?;
            self.maybe_refresh_compaction_baseline_env().await?;

            let mut comp_node = CompactionNode {
                trigger: ContextTrigger::Manual,
                is_split_run: plan.is_split_run,
                summarized_through: plan.summarized_through,
                retained_from: plan.retained_from,
                summary: summary_text,
                working_set: plan.working_set,
                focus_instructions: plan.focus_instructions,
                tokens_before: Some(plan.tokens_before),
                tokens_after: None,
            };
            let draft_history_node = HistoryNode {
                id: self.next_item_id(),
                parent_id: self.state().tree().head().cloned(),
                run_id: None,
                step_index: None,
                created_at: Timestamp::now_utc(),
                kind: NodeKind::Compaction(comp_node.clone()),
            };
            let resolved = self.resolved_target_model();
            let build_env = BuildEnvironment::new(
                &self.frozen_env,
                &resolved,
                !self.closed,
                &self.settings.context,
            )
            .with_system_override(self.system_override.as_deref());
            let (tokens_after, _) = simulate_post_compaction_tokens(
                self.state(),
                &self.artifacts,
                &build_env,
                draft_history_node.clone(),
            )?;
            comp_node.tokens_after = Some(tokens_after);

            let final_node = HistoryNode {
                kind: NodeKind::Compaction(comp_node),
                ..draft_history_node
            };
            let seq = self
                .commit(LogEvent::HistoryNode {
                    node: final_node.clone(),
                })
                .await?;
            let compaction_item = self
                .state()
                .project_node_items(&final_node)
                .into_iter()
                .next()
                .expect("compaction node projects one item");
            self.emit_session_updated();
            Ok((compaction_item, seq))
        }
        .await;
        self.publish();
        let _ = reply.send(result);
    }

    async fn expand_skill(
        &mut self,
        name: &str,
        arguments: Option<&str>,
    ) -> Result<ExpandSkillResponse, SessionError> {
        self.check()?;
        let skill = self
            .resources
            .catalog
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
        if (patch.options.is_some() || model_switch.is_some()) && self.is_busy() {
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
        let model_switched = model_switch.is_some();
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
        if model_switched {
            self.freeze_current_environment_snapshot().await?;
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
        if self.is_busy() {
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
            if model_changed {
                self.freeze_current_environment_snapshot().await?;
            }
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
                parts,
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

        let input_msg: AgentMessage = Message::User(UserMessage {
            content: user_content,
        })
        .into();

        self.last_error = None;
        self.current_step_retries = 0;
        self.pending_failed_step = None;
        self.settled_tool_metas.clear();
        let tool_origins = self.current_tool_origins();
        let initial_messages = match self.compile_session_context() {
            Ok(compiled) => compiled
                .model_context
                .messages
                .into_iter()
                .map(AgentMessage::from)
                .collect(),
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
            accepted_seq.to_string(),
            input_msg,
            initial_messages,
            &self.environment,
            &self.settings,
            effective_max_steps,
            options_override,
            self.request_tx.clone(),
            self.display_tx.clone(),
            self.item_id_seq.clone(),
            tool_origins,
        ) {
            Ok(active) => self.active = Some(active),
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
        {
            let active = self.current(run_id)?;
            if self.closing || active.cancellation.is_cancelled() {
                return Err(SessionError::Store(StoreError::StaleRun {
                    expected: None,
                    actual: run_id.clone(),
                }));
            }
        }
        let (parts, user_content) = validate_and_store_input(&input, &self.artifacts)?;
        let input_id = format!(
            "inp_{}",
            fresh_event_id().as_str().trim_start_matches("evt_")
        );
        let seq = self
            .commit(LogEvent::InputQueued(InputQueuedEvent {
                run_id: run_id.clone(),
                input_id: input_id.clone(),
                parts,
                delivery,
            }))
            .await?;
        let active = self.current_mut(run_id)?;
        let msg: AgentMessage = Message::User(UserMessage {
            content: user_content,
        })
        .into();
        active.input_tracker.push_queued(delivery, input_id);
        match delivery {
            InputDelivery::Steer => active.control.steer(msg),
            InputDelivery::FollowUp | InputDelivery::Prompt => active.control.follow_up(msg),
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
                        if let Some(active) = self.active.as_mut() {
                            active.step_auto_compacted = false;
                        }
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
                let result = self.check_run(&run_id).map(|()| {
                    if let Some(active) = self.active.as_mut() {
                        active.input_tracker.sync_from_handle(&active.control);
                    }
                });
                let _ = reply.send(result);
            }
            Request::PrepareStep { run_id, reply } => {
                let result = self.prepare_step_for_run(&run_id).await;
                let _ = reply.send(result);
            }
            Request::CommitCompaction {
                run_id,
                plan,
                summary,
                compact_at_tokens,
                reply,
            } => {
                let result = self
                    .commit_in_run_compaction(&run_id, *plan, summary, compact_at_tokens)
                    .await;
                let _ = reply.send(result);
            }
            Request::SnapshotRequestContext { run_id, reply } => {
                let result = self.snapshot_request_context(&run_id);
                let _ = reply.send(result);
            }
            Request::PersistHookUpdate {
                run_id,
                base,
                update,
                refresh_prepared_step,
                reply,
            } => {
                let result =
                    self.persist_hook_update(&run_id, &base, *update, refresh_prepared_step);
                self.publish();
                let _ = reply.send(result);
            }
            Request::RecordSyntheticUsers {
                run_id,
                count,
                reply,
            } => {
                let result = self.check_run(&run_id).map(|()| {
                    if let Some(active) = self.active.as_mut() {
                        active.input_tracker.record_synthetic_users(count);
                    }
                });
                let _ = reply.send(result);
            }
            Request::StageARecheck {
                run_id,
                call,
                result,
                reply,
            } => {
                let res = self.handle_stage_a_recheck(&run_id, call, result).await;
                let _ = reply.send(res);
            }
            Request::StageBFold {
                run_id,
                calls,
                results,
                reply,
            } => {
                let res = self.handle_stage_b_fold(&run_id, calls, results).await;
                let _ = reply.send(res);
            }
            Request::StepOverflowRetries { run_id, reply } => {
                let res = self.check_run(&run_id).map(|()| {
                    self.active
                        .as_ref()
                        .map_or(0, |a| a.overflow.step_overflow_retries)
                });
                let _ = reply.send(res);
            }
            Request::BeginOverflowRecovery { run_id, reply } => {
                let res = self.begin_overflow_recovery(&run_id).await;
                let _ = reply.send(res);
            }
            Request::FinishOverflowLevel2 {
                run_id,
                plan,
                summary_result,
                tokens_before,
                usable_input,
                reply,
            } => {
                let res = self
                    .finish_overflow_level2(
                        &run_id,
                        *plan,
                        summary_result,
                        tokens_before,
                        usable_input,
                    )
                    .await;
                let _ = reply.send(res);
            }
            Request::Commit {
                run_id,
                fact,
                reply,
            } => {
                let result = self.accept_fact(&run_id, fact).await;
                let _ = reply.send(result);
            }
        }
    }

    async fn prepare_step_for_run(
        &mut self,
        run_id: &RunId,
    ) -> Result<PrepareStepOutcome, SessionError> {
        self.check_run(run_id)?;
        let mut compiled = self.compile_session_context()?;
        let window_budget = WindowBudget::compute(
            self.environment.model.context_window,
            self.environment.model.max_output_tokens,
            &self.settings.context,
        );

        // Layer 2: Automatic cache-aware batch Prune when >= 65% watermark & worthwhile gate passes.
        let now = Timestamp::now_utc();
        if let Some(plan) = evaluate_prune(
            self.state(),
            &compiled,
            window_budget,
            &self.settings.context,
            self.environment.model.api,
            PruneMode::Auto,
            &now,
        ) {
            let artifacts = self.artifacts.clone();
            let plan = tokio::task::spawn_blocking(move || {
                materialize_prune_plan_artifacts(plan, &artifacts)
            })
            .await
            .map_err(task_error)??;
            let pruned_count = plan.targets.len();
            let saved_tokens = plan.total_saved_tokens;
            let anchor_item_id = plan.anchor_node_id.clone();
            self.commit(LogEvent::ContextPruned(ContextPrunedEvent {
                anchor_node_id: plan.anchor_node_id,
                trigger: ContextTrigger::Auto,
                targets: plan.targets,
            }))
            .await?;
            self.emit(ServerEventPayload::ContextPruned {
                anchor_item_id,
                trigger: ContextTrigger::Auto,
                pruned_count,
                saved_tokens,
            });
            compiled = self.compile_session_context()?;
        }

        // Layer 3: Automatic anchored Compaction when >= 85% hard watermark & circuit not broken.
        let should_auto_compact = self.settings.context.auto_compact
            && window_budget.is_some_and(|wb| {
                compiled.view.budget.current_input_tokens >= wb.compact_at_tokens
            })
            && self.active.as_ref().is_some_and(|active| {
                !active.overflow.auto_compact_circuit_open && !active.step_auto_compacted
            });

        if should_auto_compact {
            let wb = window_budget.expect("checked window_budget.is_some()");
            if let Some(active) = self.active.as_mut() {
                active.step_auto_compacted = true;
            }
            if let Some(plan) = plan_compaction(
                self.state(),
                &compiled,
                &self.frozen_env,
                Some(wb),
                ContextTrigger::Auto,
                None,
                None,
                false,
                None,
                self.revision,
            )? {
                return Ok(PrepareStepOutcome::NeedCompaction {
                    plan: Box::new(plan),
                    client: self.environment.client.clone(),
                    model: self.environment.model.clone(),
                    compact_at_tokens: wb.compact_at_tokens,
                });
            }
        }

        // Freeze pre-inference `(head_before, step_summary)` on `ActiveRun`.
        let head_before = self.state().tree().head().cloned();
        if let Some(active) = self.active.as_mut() {
            active.prepared_step = Some((head_before, compiled.step_summary.clone()));
        }

        let messages: Vec<AgentMessage> = compiled
            .model_context
            .messages
            .into_iter()
            .map(AgentMessage::from)
            .collect();
        let agent_ctx = self
            .environment
            .context
            .clone()
            .with_system(compiled.model_context.system)
            .with_cache_hints(compiled.model_context.cache)
            .with_messages(messages);

        Ok(PrepareStepOutcome::Ready(RequestContext::new(
            agent_ctx,
            self.environment.model.clone(),
            self.environment.options.clone(),
        )))
    }

    async fn commit_in_run_compaction(
        &mut self,
        run_id: &RunId,
        plan: CompactionPlan,
        summary: String,
        compact_at_tokens: Option<u64>,
    ) -> Result<(), SessionError> {
        self.check_run(run_id)?;
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.cancellation.is_cancelled())
        {
            return Err(SessionError::Invalid("compaction cancelled".into()));
        }
        if self.revision != plan.revision_at_plan
            || self.state().tree().head() != Some(&plan.head_at_plan)
        {
            return Err(SessionError::Invalid("compaction context changed".into()));
        }

        self.maybe_refresh_compaction_baseline_env().await?;
        let step_index = self.state().current_step_index(run_id);

        let mut comp_node = CompactionNode {
            trigger: plan.trigger,
            is_split_run: plan.is_split_run,
            summarized_through: plan.summarized_through,
            retained_from: plan.retained_from,
            summary,
            working_set: plan.working_set,
            focus_instructions: plan.focus_instructions,
            tokens_before: Some(plan.tokens_before),
            tokens_after: None,
        };
        let draft_node = HistoryNode {
            id: self.next_item_id(),
            parent_id: self.state().tree().head().cloned(),
            run_id: Some(run_id.clone()),
            step_index,
            created_at: Timestamp::now_utc(),
            kind: NodeKind::Compaction(comp_node.clone()),
        };

        let resolved = self.resolved_target_model();
        let build_env = BuildEnvironment::new(
            &self.frozen_env,
            &resolved,
            !self.closed,
            &self.settings.context,
        )
        .with_system_override(self.system_override.as_deref());
        let (tokens_after, _) = simulate_post_compaction_tokens(
            self.state(),
            &self.artifacts,
            &build_env,
            draft_node.clone(),
        )?;
        comp_node.tokens_after = Some(tokens_after);

        let final_node = HistoryNode {
            kind: NodeKind::Compaction(comp_node),
            ..draft_node
        };
        self.commit(LogEvent::HistoryNode {
            node: final_node.clone(),
        })
        .await?;

        if let Some(compact_at) = compact_at_tokens
            && let Some(active) = self.active.as_mut()
        {
            active.overflow.record_auto_compact_outcome(
                plan.tokens_before,
                Some(tokens_after),
                compact_at,
            );
        }

        let items = self.state().project_node_items(&final_node);
        for item in items {
            self.emit(ServerEventPayload::ItemCompleted {
                run_id: run_id.clone(),
                step_index: step_index.unwrap_or(1),
                item: Box::new(item),
            });
        }
        Ok(())
    }

    fn snapshot_request_context(&self, run_id: &RunId) -> Result<RequestContext, SessionError> {
        self.check_run(run_id)?;
        let compiled = self.compile_session_context()?;
        let messages: Vec<AgentMessage> = compiled
            .model_context
            .messages
            .into_iter()
            .map(AgentMessage::from)
            .collect();
        let agent_ctx = self
            .environment
            .context
            .clone()
            .with_system(compiled.model_context.system)
            .with_cache_hints(compiled.model_context.cache)
            .with_messages(messages);
        Ok(RequestContext::new(
            agent_ctx,
            self.environment.model.clone(),
            self.environment.options.clone(),
        ))
    }

    fn persist_hook_update(
        &mut self,
        run_id: &RunId,
        base: &RequestContext,
        update: RequestUpdate,
        refresh_prepared_step: bool,
    ) -> Result<RequestUpdate, SessionError> {
        self.check_run(run_id)?;
        let out_context = if let Some(updated_ctx) = update.context {
            if updated_ctx.messages() != base.context.messages() {
                return Err(SessionError::Invalid(
                    "persistent hooks must not replace committed history; use temporary context transforms".into(),
                ));
            }
            if updated_ctx.system() != base.context.system() {
                self.system_override = Some(updated_ctx.system().to_vec());
            }

            // Wrap any newly introduced dynamic tools with Stage A and preserve provenance of
            // existing registered tools.
            let mut new_tools = Vec::with_capacity(updated_ctx.tools().len());
            let mut new_decls = Vec::with_capacity(updated_ctx.tools().len());
            for tool in updated_ctx.tools() {
                let existing = self
                    .environment
                    .context
                    .tools()
                    .iter()
                    .any(|t| t.same_registration(tool));
                let origin = self.approvals.registry.origin(tool);
                let effective_tool = if existing {
                    tool.clone()
                } else {
                    let wrapped = wrap_tool_for_stage_a(
                        tool.clone(),
                        origin.clone(),
                        self.artifacts.clone(),
                        self.settings.context.clone(),
                    );
                    self.approvals
                        .registry
                        .register(wrapped.clone(), origin.clone(), None);
                    self.approvals
                        .registry
                        .register(tool.clone(), origin.clone(), None);
                    wrapped
                };
                new_decls.push(ToolDeclaration {
                    name: effective_tool.declaration().name.clone(),
                    origin,
                    description: effective_tool.declaration().description.clone(),
                    parameters: Some(effective_tool.declaration().parameters.clone()),
                });
                new_tools.push(effective_tool);
            }

            let step_ctx = updated_ctx.with_tools(new_tools)?;
            self.environment.context = step_ctx.clone().with_messages(Vec::new());
            self.frozen_env.tools = new_decls;
            Some(step_ctx)
        } else {
            None
        };
        if let Some(ref model) = update.model {
            self.environment.model = model.clone();
        }
        if let Some(ref options) = update.options {
            self.environment.options = options.clone();
        }

        if refresh_prepared_step {
            let refreshed = self.compile_session_context()?;
            let head_before = self.state().tree().head().cloned();
            if let Some(active) = self.active.as_mut() {
                active.prepared_step = Some((head_before, refreshed.step_summary));
            }
        }
        Ok(RequestUpdate {
            context: out_context,
            model: update.model,
            options: update.options,
        })
    }

    async fn handle_stage_a_recheck(
        &mut self,
        run_id: &RunId,
        call: ToolCall,
        result: AgentToolResult,
    ) -> Result<AgentToolResult, SessionError> {
        self.check_run(run_id)?;
        let origin = self
            .current_tool_origins()
            .get(&call.name)
            .cloned()
            .unwrap_or(ToolOrigin::Dynamic);
        recheck_stage_a_after_hook(
            result,
            call,
            origin,
            self.artifacts.clone(),
            self.settings.context.clone(),
        )
        .await
    }

    async fn handle_stage_b_fold(
        &mut self,
        run_id: &RunId,
        calls: Vec<ToolCall>,
        results: Vec<AgentToolResult>,
    ) -> Result<Vec<AgentToolResult>, SessionError> {
        self.check_run(run_id)?;
        let cwd = self.settings.cwd.clone();
        let origins = self.current_tool_origins();
        let known_nested = active_window_nested_paths(self.state());
        let artifacts = self.artifacts.clone();
        let opts = self.settings.context.clone();
        tokio::task::spawn_blocking(move || {
            fold_step_tool_batch_sync(
                &cwd,
                &calls,
                results,
                &origins,
                &known_nested,
                &artifacts,
                &opts,
            )
        })
        .await
        .map_err(task_error)?
    }

    async fn begin_overflow_recovery(
        &mut self,
        run_id: &RunId,
    ) -> Result<OverflowAction, SessionError> {
        self.check_run(run_id)?;
        let compiled = self.compile_session_context()?;
        let current_tokens = compiled.view.budget.current_input_tokens;
        let window_budget = WindowBudget::compute(
            self.environment.model.context_window,
            self.environment.model.max_output_tokens,
            &self.settings.context,
        );
        let usable_input = window_budget.map(|wb| wb.usable_input_tokens);

        let current_level = {
            let active = self.current_mut(run_id)?;
            if active.overflow.initial_overflow_tokens.is_none() {
                active.overflow.initial_overflow_tokens = Some(current_tokens);
            }
            active.overflow.step_recovery_level
        };
        let initial_tokens = self
            .current(run_id)?
            .overflow
            .initial_overflow_tokens
            .unwrap_or(current_tokens);

        // Exhausted both recovery levels -> open circuit breaker and abort with structured 422 payload.
        if current_level >= 2 {
            let active = self.current_mut(run_id)?;
            active.overflow.auto_compact_circuit_open = true;
            return Err(build_context_overflow_error(
                &self.environment.model,
                initial_tokens,
                current_tokens,
                2,
                true,
                &compiled.view.breakdown,
            ));
        }

        // Level 1: Aggressive Prune (`prune_protect / 2`, `ContextTrigger::OverflowRecovery`).
        if current_level == 0 {
            {
                let active = self.current_mut(run_id)?;
                active.overflow.step_recovery_level = 1;
            }
            let now = Timestamp::now_utc();
            if let Some(plan) = evaluate_prune(
                self.state(),
                &compiled,
                window_budget,
                &self.settings.context,
                self.environment.model.api,
                PruneMode::OverflowRecovery,
                &now,
            ) {
                let projected_after = current_tokens.saturating_sub(plan.total_saved_tokens);
                if is_effective_overflow_relief(current_tokens, projected_after, usable_input) {
                    let artifacts = self.artifacts.clone();
                    let plan = tokio::task::spawn_blocking(move || {
                        materialize_prune_plan_artifacts(plan, &artifacts)
                    })
                    .await
                    .map_err(task_error)??;
                    let pruned_count = plan.targets.len();
                    let saved_tokens = plan.total_saved_tokens;
                    let anchor_item_id = plan.anchor_node_id.clone();
                    self.commit(LogEvent::ContextPruned(ContextPrunedEvent {
                        anchor_node_id: plan.anchor_node_id,
                        trigger: ContextTrigger::OverflowRecovery,
                        targets: plan.targets,
                    }))
                    .await?;
                    self.emit(ServerEventPayload::ContextPruned {
                        anchor_item_id,
                        trigger: ContextTrigger::OverflowRecovery,
                        pruned_count,
                        saved_tokens,
                    });
                    if let Some(active) = self.active.as_mut() {
                        active.overflow.step_overflow_retries =
                            active.overflow.step_overflow_retries.saturating_add(1);
                    }
                    return Ok(OverflowAction::RetryAfterLevel1Prune);
                }
            }
            // Level 1 insufficient -> escalate directly to Level 2 without sending a doomed request.
        }

        // Level 2: Forced Pre-Shrunk Slow-Path Compact (`compact_keep / 2`).
        {
            let active = self.current_mut(run_id)?;
            active.overflow.step_recovery_level = 2;
        }
        let half_keep = window_budget.map_or(6_000, |wb| wb.compact_keep_tokens / 2);
        let maybe_plan = plan_compaction(
            self.state(),
            &compiled,
            &self.frozen_env,
            window_budget,
            ContextTrigger::OverflowRecovery,
            None,
            None,
            true,
            Some(half_keep),
            self.revision,
        )?;

        let Some(plan) = maybe_plan else {
            let active = self.current_mut(run_id)?;
            active.overflow.auto_compact_circuit_open = true;
            return Err(build_context_overflow_error(
                &self.environment.model,
                initial_tokens,
                current_tokens,
                2,
                true,
                &compiled.view.breakdown,
            ));
        };

        Ok(OverflowAction::RunLevel2Compact {
            plan: Box::new(plan),
            client: self.environment.client.clone(),
            model: self.environment.model.clone(),
            tokens_before: current_tokens,
            usable_input,
        })
    }

    async fn finish_overflow_level2(
        &mut self,
        run_id: &RunId,
        plan: CompactionPlan,
        summary_result: Result<String, String>,
        tokens_before: u64,
        usable_input: Option<u64>,
    ) -> Result<ModelRetryDecision, SessionError> {
        self.check_run(run_id)?;
        let initial_tokens = self
            .current(run_id)?
            .overflow
            .initial_overflow_tokens
            .unwrap_or(tokens_before);

        let Ok(summary) = summary_result else {
            let compiled = self.compile_session_context()?;
            let active = self.current_mut(run_id)?;
            active.overflow.auto_compact_circuit_open = true;
            return Err(build_context_overflow_error(
                &self.environment.model,
                initial_tokens,
                compiled.view.budget.current_input_tokens,
                2,
                true,
                &compiled.view.breakdown,
            ));
        };

        let step_index = self.state().current_step_index(run_id);
        let mut comp_node = CompactionNode {
            trigger: ContextTrigger::OverflowRecovery,
            is_split_run: plan.is_split_run,
            summarized_through: plan.summarized_through,
            retained_from: plan.retained_from,
            summary,
            working_set: plan.working_set,
            focus_instructions: plan.focus_instructions,
            tokens_before: Some(tokens_before),
            tokens_after: None,
        };
        let draft_node = HistoryNode {
            id: self.next_item_id(),
            parent_id: self.state().tree().head().cloned(),
            run_id: Some(run_id.clone()),
            step_index,
            created_at: Timestamp::now_utc(),
            kind: NodeKind::Compaction(comp_node.clone()),
        };

        let resolved = self.resolved_target_model();
        let build_env = BuildEnvironment::new(
            &self.frozen_env,
            &resolved,
            !self.closed,
            &self.settings.context,
        )
        .with_system_override(self.system_override.as_deref());
        let (tokens_after, post_compiled) = simulate_post_compaction_tokens(
            self.state(),
            &self.artifacts,
            &build_env,
            draft_node.clone(),
        )?;

        if !is_effective_overflow_relief(tokens_before, tokens_after, usable_input) {
            let active = self.current_mut(run_id)?;
            active.overflow.auto_compact_circuit_open = true;
            return Err(build_context_overflow_error(
                &self.environment.model,
                initial_tokens,
                tokens_after,
                2,
                true,
                &post_compiled.view.breakdown,
            ));
        }

        self.maybe_refresh_compaction_baseline_env().await?;
        comp_node.tokens_after = Some(tokens_after);
        let final_node = HistoryNode {
            parent_id: self.state().tree().head().cloned(),
            kind: NodeKind::Compaction(comp_node),
            ..draft_node
        };
        self.commit(LogEvent::HistoryNode {
            node: final_node.clone(),
        })
        .await?;

        let items = self.state().project_node_items(&final_node);
        for item in items {
            self.emit(ServerEventPayload::ItemCompleted {
                run_id: run_id.clone(),
                step_index: step_index.unwrap_or(1),
                item: Box::new(item),
            });
        }
        if let Some(active) = self.active.as_mut() {
            active.overflow.step_overflow_retries =
                active.overflow.step_overflow_retries.saturating_add(1);
        }
        Ok(ModelRetryDecision::Retry)
    }

    async fn commit_step_completed(
        &mut self,
        run_id: RunId,
        report: StepEndReport,
    ) -> Result<(), SessionError> {
        let (head_before, step_context) = match self
            .active
            .as_mut()
            .and_then(|active| active.prepared_step.take())
        {
            Some((hb, ctx)) => (hb, Some(ctx)),
            None => (self.state().tree().head().cloned(), None),
        };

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
            step.model_duration_ms = report.model_duration_ms;
            step.tool_duration_ms = report.tool_duration_ms;
            step.context.clone_from(&step_context);
            step
        } else {
            StepSummary {
                step_index: report.step_index,
                run_id: run_id.clone(),
                session_id: self.state().session_id().clone(),
                status: report.status,
                model_id: canonical_model_id(&self.environment.model),
                usage: report.usage,
                finish_reason: Some(report.finish_reason),
                item_ids: Vec::new(),
                retry_count: self.current_step_retries,
                started_at: now.clone(),
                completed_at: Some(now),
                model_duration_ms: report.model_duration_ms,
                tool_duration_ms: report.tool_duration_ms,
                context: step_context.clone(),
            }
        };

        if report.status == StepStatus::Completed
            && let Some(active) = self.active.as_mut()
        {
            active.overflow.on_step_succeeded();
        }

        self.commit(LogEvent::StepCompleted(StepCompletedEvent {
            summary: summary.clone(),
            head_before,
            context: step_context,
        }))
        .await?;
        self.emit(ServerEventPayload::StepCompleted {
            step: Box::new(summary),
        });
        self.emit_session_updated();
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
                let (meta, cleaned_details) = unpack_and_strip_tool_output_meta(result.details);
                let artifact_id = meta.artifact_id.clone();
                if stage == ToolResultStage::Final {
                    self.settled_tool_metas.insert(call.id.clone(), meta);
                }
                self.commit(LogEvent::ToolSettled(ToolSettledEvent {
                    run_id: run_id.clone(),
                    call_id: call.id.clone(),
                    content: result.content,
                    artifact_id,
                    details: cleaned_details,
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

    async fn finish(&mut self, mut report: Result<RunReport, SessionError>) {
        self.drain_display();
        self.clear_approvals(ApprovalOutcome::Cancelled).await;
        let active = self
            .active
            .take()
            .expect("finished future belongs to an active run");
        active.control.clear();
        let run_id = active.id;
        let saved_prepared_step = active.prepared_step;
        if self.fault.is_none()
            && let Err(error) = self.pair_unsettled_calls(&run_id).await
        {
            report = Err(error);
        }
        if self.fault.is_none()
            && let Some((pending_run_id, step_report)) = self.pending_failed_step.take()
            && pending_run_id == run_id
        {
            let (head_before, step_ctx) = match saved_prepared_step.clone() {
                Some((hb, ctx)) => (hb, Some(ctx)),
                None => (self.state().tree().head().cloned(), None),
            };
            if let Err(error) = self
                .commit_settled_step_with_context(
                    run_id.clone(),
                    step_report,
                    head_before,
                    step_ctx,
                )
                .await
            {
                report = Err(error);
            }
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
                let (head_before, step_ctx) = match saved_prepared_step.clone() {
                    Some((hb, ctx)) => (hb, Some(ctx)),
                    None => (self.state().tree().head().cloned(), None),
                };
                if let Err(error) = self
                    .commit_settled_step_with_context(
                        run_id.clone(),
                        StepEndReport {
                            step_index: step.step_index,
                            status,
                            finish_reason,
                            usage: Usage::default(),
                            may_retry: false,
                            model_duration_ms: None,
                            tool_duration_ms: None,
                        },
                        head_before,
                        step_ctx,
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
        self.settled_tool_metas.clear();
        self.settle(run_id, report, override_cancelled).await;
    }

    async fn commit_settled_step_with_context(
        &mut self,
        run_id: RunId,
        report: StepEndReport,
        head_before: Option<ItemId>,
        step_context: Option<rpi_session::StepContextSummary>,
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
            step.model_duration_ms = report.model_duration_ms;
            step.tool_duration_ms = report.tool_duration_ms;
            step.context.clone_from(&step_context);
            step
        } else {
            StepSummary {
                step_index: report.step_index,
                run_id,
                session_id: self.state().session_id().clone(),
                status: report.status,
                model_id: canonical_model_id(&self.environment.model),
                usage: report.usage,
                finish_reason: Some(report.finish_reason),
                item_ids: Vec::new(),
                retry_count: self.current_step_retries,
                started_at: now.clone(),
                completed_at: Some(now),
                model_duration_ms: report.model_duration_ms,
                tool_duration_ms: report.tool_duration_ms,
                context: step_context.clone(),
            }
        };
        self.commit(LogEvent::StepCompleted(StepCompletedEvent {
            summary: summary.clone(),
            head_before,
            context: step_context,
        }))
        .await?;
        self.emit(ServerEventPayload::StepCompleted {
            step: Box::new(summary),
        });
        self.emit_session_updated();
        Ok(())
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
                        source: Box::new(source),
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

fn build_frozen_environment(
    instruction_sources: &[InstructionSource],
    catalog: &ResourceCatalog,
    tools: Vec<ToolDeclaration>,
) -> FrozenEnvironment {
    let instructions = instruction_sources
        .iter()
        .map(|src| {
            let digest = Sha256::digest(src.content.as_bytes());
            let mut sha256 = String::with_capacity(64);
            for b in digest {
                use std::fmt::Write as _;
                let _ = write!(sha256, "{b:02x}");
            }
            InstructionEntry {
                path: src.path.display().to_string(),
                content: src.content.clone(),
                sha256,
            }
        })
        .collect();
    let skills = catalog
        .skills
        .iter()
        .map(|s| ResourceEntry {
            name: s.name.clone(),
            path: s.path.display().to_string(),
            description: (!s.description.is_empty()).then(|| s.description.clone()),
        })
        .collect();
    FrozenEnvironment {
        base_system_prompt: BASE_SYSTEM_PROMPT.to_owned(),
        instructions,
        skills,
        tools,
    }
}

fn build_env_snapshot_event(
    frozen: &FrozenEnvironment,
    model: ModelWindowSnapshot,
    runtime: RuntimeEnvSnapshot,
    artifacts: &ArtifactStore,
) -> Result<LogEvent, SessionError> {
    let stored = artifacts.write_json(frozen)?;
    Ok(LogEvent::EnvironmentSnapshot(EnvironmentSnapshot {
        model,
        runtime,
        snapshot_artifact_id: stored.id,
        instruction_count: frozen.instructions.len(),
        skill_count: frozen.skills.len(),
        tool_count: frozen.tools.len(),
    }))
}

fn detect_runtime_env(
    mode: ApprovalMode,
    sandbox_mode: &rpi_policy::SandboxMode,
    repo_root: Option<&str>,
    fallback_git_branch: Option<&str>,
) -> RuntimeEnvSnapshot {
    let os = format!("{} ({})", std::env::consts::OS, std::env::consts::ARCH);
    let shell = default_shell_path();
    let permission_mode = match mode {
        ApprovalMode::ReadOnly => "read_only",
        ApprovalMode::Auto => "auto",
        ApprovalMode::FullAccess => "full_access",
    }
    .to_owned();
    let sandbox = sandbox_mode.to_string();
    let git_branch = repo_root
        .and_then(|root| read_git_head_branch(Path::new(root)))
        .or_else(|| fallback_git_branch.map(str::to_owned));
    RuntimeEnvSnapshot {
        os,
        shell,
        permission_mode,
        sandbox,
        git_branch,
    }
}

fn default_shell_path() -> String {
    #[cfg(target_os = "macos")]
    {
        if Path::new("/bin/zsh").exists() {
            return "/bin/zsh".to_owned();
        }
    }
    #[cfg(unix)]
    {
        if Path::new("/bin/bash").exists() {
            return "/bin/bash".to_owned();
        }
        "/bin/sh".to_owned()
    }
    #[cfg(not(unix))]
    {
        "cmd.exe".to_owned()
    }
}

fn read_git_head_branch(repo_root: &Path) -> Option<String> {
    let dot_git = repo_root.join(".git");
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else if dot_git.is_file() {
        let raw = std::fs::read_to_string(&dot_git).ok()?;
        let rel = raw.trim().strip_prefix("gitdir:")?.trim();
        let p = Path::new(rel);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            repo_root.join(p)
        }
    } else {
        return None;
    };
    let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let trimmed = head.trim();
    if let Some(branch) = trimmed.strip_prefix("ref: refs/heads/") {
        (!branch.is_empty()).then(|| branch.to_owned())
    } else {
        None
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
