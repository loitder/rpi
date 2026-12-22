use super::{
    SessionStatus, SessionView,
    command::{Command, OpenSessionOverrides},
};
use crate::{ApprovalMode, ItemQuery, SessionError};
use rpi_agent::CancellationToken;
use rpi_ai::{Client, Model, RequestOptions};
use rpi_protocol::{
    ApprovalId, ApprovalReply, ApprovalRequest, ApprovalStatusFilter, ArtifactId,
    ArtifactLinesPage, ExpandSkillResponse, Input, InputDelivery, Item, ItemId, ListPage,
    PruneSessionRequest, PruneSessionResponse, Run, RunId, Sequence, ServerEvent, Session,
    SessionCloseReason, SessionContextView, SessionId, SessionPermissionsView, SessionResources,
    SessionTreeView, SortOrder, StepSummary, UpdateSessionRequest, node::HistoryNode,
};
use rpi_session::{ArtifactBlob, ArtifactStore, StepQuery};
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc, oneshot, watch};

/// Client handle for one live session owner; controls remain responsive during model and tool work.
#[derive(Debug, Clone)]
pub struct SessionHandle {
    pub(crate) session_id: SessionId,
    pub(crate) artifacts: ArtifactStore,
    pub(crate) commands: mpsc::Sender<Command>,
    pub(crate) snapshot: watch::Receiver<SessionView>,
    pub(crate) events: broadcast::Sender<ServerEvent>,
    pub(crate) shutdown: CancellationToken,
    pub(crate) task: Arc<crate::runtime::SessionTask>,
}

impl SessionHandle {
    /// Stable conversation identity (`ses_*`).
    #[must_use]
    pub fn session_id(&self) -> &SessionId {
        &self.session_id
    }

    /// Returns a clone of this live session's thread-safe [`ArtifactStore`].
    #[must_use]
    pub fn artifacts(&self) -> ArtifactStore {
        self.artifacts.clone()
    }

    /// Reads raw artifact bytes directly from this live session's [`ArtifactStore`] without
    /// blocking execution.
    ///
    /// # Errors
    /// Returns [`SessionError::Store`] if the artifact does not exist or cannot be read.
    pub async fn read_artifact_bytes(
        &self,
        artifact_id: &ArtifactId,
    ) -> Result<ArtifactBlob, SessionError> {
        let artifacts = self.artifacts.clone();
        let id = artifact_id.clone();
        tokio::task::spawn_blocking(move || artifacts.read_bytes(&id))
            .await
            .map_err(|err| SessionError::Faulted(format!("artifact read task failed: {err}")))?
            .map_err(SessionError::from)
    }

    /// Reads paginated 1-based UTF-8 lines from a text or JSON artifact without blocking execution.
    ///
    /// # Errors
    /// Returns [`SessionError::Store`] if the artifact is missing, non-text (e.g. image), or invalid.
    pub async fn read_artifact_lines(
        &self,
        artifact_id: &ArtifactId,
        offset: usize,
        limit: usize,
    ) -> Result<ArtifactLinesPage, SessionError> {
        let artifacts = self.artifacts.clone();
        let id = artifact_id.clone();
        tokio::task::spawn_blocking(move || artifacts.read_lines(&id, offset, limit))
            .await
            .map_err(|err| SessionError::Faulted(format!("artifact read task failed: {err}")))?
            .map_err(SessionError::from)
    }

    /// Returns the current live [`SessionView`] snapshot without blocking execution.
    #[must_use]
    pub fn snapshot(&self) -> SessionView {
        self.snapshot.borrow().clone()
    }

    /// Returns the authoritative [`rpi_protocol::Session`] snapshot.
    #[must_use]
    pub fn session_snapshot(&self) -> Session {
        self.snapshot.borrow().session.clone()
    }

    /// Subscribes to latest-state changes, coalescing updates for slow readers.
    #[must_use]
    pub fn watch(&self) -> watch::Receiver<SessionView> {
        self.snapshot.clone()
    }

    /// Subscribes to bounded real-time [`ServerEvent`]s; lag never delays execution or commits.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<ServerEvent> {
        self.events.subscribe()
    }

    /// Durably accepts input and starts a new [`Run`] using session default limits/options.
    ///
    /// # Errors
    /// Rejects blank/invalid input, a busy/faulted session, or a closing execution host.
    pub async fn submit(&self, input: Input) -> Result<Run, SessionError> {
        self.submit_with_options(input, None, None).await
    }

    /// Durably accepts input and starts a new [`Run`] with optional per-run `max_steps` and
    /// model [`RequestOptions`] overrides.
    ///
    /// # Errors
    /// Rejects blank/invalid input, zero `max_steps`, a busy/faulted session, or shutdown.
    pub async fn submit_with_options(
        &self,
        input: Input,
        max_steps: Option<usize>,
        options: Option<RequestOptions>,
    ) -> Result<Run, SessionError> {
        if self.shutdown.is_cancelled() {
            return Err(SessionError::ShuttingDown);
        }
        let (reply, receive) = oneshot::channel();
        self.send(Command::Submit {
            input,
            max_steps,
            options,
            reply,
        })
        .await?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    /// Waits for a run's authoritative terminal [`Run`] independently of its event stream.
    ///
    /// Multiple clients may wait concurrently, and settled runs remain queryable until close.
    ///
    /// # Errors
    /// Rejects unknown run identities and reports storage settlement failures.
    pub async fn wait(&self, run_id: &RunId) -> Result<Run, SessionError> {
        if let Some(run) = self.settled_run(run_id) {
            return Ok(run);
        }
        let (reply, receive) = oneshot::channel();
        if self
            .send(Command::Wait {
                run_id: run_id.clone(),
                reply,
            })
            .await
            .is_err()
        {
            return self.settled_run(run_id).ok_or(SessionError::Closed);
        }
        match receive.await {
            Ok(result) => result,
            Err(_) => self.settled_run(run_id).ok_or(SessionError::Closed),
        }
    }

    fn settled_run(&self, run_id: &RunId) -> Option<Run> {
        let snapshot = self.snapshot();
        if snapshot.session.active_run_id.is_some() {
            return None;
        }
        snapshot
            .latest_run
            .filter(|run| &run.id == run_id && run.status.is_terminal())
    }

    /// Queries the authoritative snapshot of a single run by ID.
    ///
    /// # Errors
    /// Returns [`SessionError::Store`] (`UnknownRun`) if `run_id` does not belong to this session.
    pub async fn run(&self, run_id: &RunId) -> Result<Run, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::Run {
            run_id: run_id.clone(),
            reply,
        })
        .await?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    /// Lists paginated runs in this session.
    ///
    /// # Errors
    /// Rejects invalid cursors, zero limits, or a closed session.
    pub async fn runs(
        &self,
        order: SortOrder,
        cursor: Option<&str>,
        limit: Option<usize>,
    ) -> Result<ListPage<Run>, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::Runs {
            order,
            cursor: cursor.map(str::to_owned),
            limit,
            reply,
        })
        .await?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    /// Lists paginated [`StepSummary`] entries across the session or filtered to a single run.
    ///
    /// # Errors
    /// Rejects unknown runs, invalid cursors, zero limits, or a closed session.
    pub async fn steps(&self, query: StepQuery) -> Result<ListPage<StepSummary>, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::Steps { query, reply }).await?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    /// Lists paginated active-path [`Item`]s in this session.
    ///
    /// # Errors
    /// Rejects invalid cursors, zero limits, or a closed session.
    pub async fn items(&self, query: ItemQuery) -> Result<ListPage<Item>, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::Items { query, reply }).await?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    /// Queues steering input at the next safe step boundary of the specified active run.
    ///
    /// # Errors
    /// Rejects stale run identities, blank/invalid input, cancellation, or storage failure.
    pub async fn steer(&self, run_id: &RunId, input: Input) -> Result<Sequence, SessionError> {
        self.enqueue(run_id, input, InputDelivery::Steer).await
    }

    /// Queues follow-up input consumed after current tool continuations wind down.
    ///
    /// # Errors
    /// Rejects stale run identities, blank/invalid input, cancellation, or storage failure.
    pub async fn follow_up(&self, run_id: &RunId, input: Input) -> Result<Sequence, SessionError> {
        self.enqueue(run_id, input, InputDelivery::FollowUp).await
    }

    async fn enqueue(
        &self,
        run_id: &RunId,
        input: Input,
        delivery: InputDelivery,
    ) -> Result<Sequence, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::Enqueue {
            run_id: run_id.clone(),
            input,
            delivery,
            reply,
        })
        .await?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    /// Discards unconsumed queued inputs for the active run.
    ///
    /// # Errors
    /// Rejects a stale run or a closed session.
    pub async fn clear_inputs(&self, run_id: &RunId) -> Result<(), SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::Clear {
            run_id: run_id.clone(),
            reply,
        })
        .await?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    /// Requests cooperative cancellation of the active run; use [`Self::wait`] for terminal state.
    ///
    /// # Errors
    /// Rejects a stale run identity or a closed session.
    pub async fn cancel(&self, run_id: &RunId) -> Result<Run, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::Cancel {
            run_id: run_id.clone(),
            reply,
        })
        .await?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    /// Reads the lightweight immutable conversation tree skeleton without waiting for execution.
    ///
    /// # Errors
    /// Returns [`SessionError::Closed`] if the owner has stopped accepting commands.
    pub async fn tree(&self) -> Result<SessionTreeView, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::Tree { reply }).await?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    /// Reads one immutable [`HistoryNode`] by node ID without waiting for execution.
    ///
    /// # Errors
    /// Returns [`SessionError::Store`] (`UnknownItem`) if `node_id` does not exist, or
    /// [`SessionError::Closed`] if the owner has stopped accepting commands.
    pub async fn node(&self, node_id: &ItemId) -> Result<HistoryNode, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::Node {
            node_id: node_id.clone(),
            reply,
        })
        .await?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    /// Queries loaded `AGENTS.md` instructions, skills, and tool declarations.
    ///
    /// # Errors
    /// Returns [`SessionError::Closed`] when the owner no longer accepts requests.
    pub async fn resources(&self) -> Result<SessionResources, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::Resources { reply }).await?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    /// Expands a discovered skill by name with optional arguments.
    ///
    /// # Errors
    /// Returns [`SessionError::UnknownSkill`] if the skill is not found, or an I/O / closed error.
    pub async fn expand_skill(
        &self,
        name: &str,
        arguments: Option<&str>,
    ) -> Result<ExpandSkillResponse, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::ExpandSkill {
            name: name.to_owned(),
            arguments: arguments.map(str::to_owned),
            reply,
        })
        .await?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    /// Moves the active branch pointer to a complete-message boundary while idle (`None` for empty).
    ///
    /// # Errors
    /// Rejects busy sessions, unknown items, invalid tool boundaries, or storage failure.
    pub async fn checkout(
        &self,
        item_id: Option<ItemId>,
    ) -> Result<(Option<ItemId>, Sequence), SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::Checkout { item_id, reply }).await?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    /// Compacts active context while preserving complete original history in the log.
    ///
    /// When `summary` is `None`, the configured model summarizes the compacted prefix (incorporating
    /// optional `instructions` when provided).
    /// When `retained_from_item_id` is `None`, the latest safe user boundary is selected.
    ///
    /// # Errors
    /// Rejects active runs, invalid boundaries, blank summaries, or storage failure.
    pub async fn compact(
        &self,
        instructions: Option<String>,
        summary: Option<String>,
        retained_from_item_id: Option<ItemId>,
    ) -> Result<(Item, Sequence), SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::Compact {
            instructions,
            summary,
            retained_from_item_id,
            reply,
        })
        .await?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    /// Applies partial session metadata / archive / idle-only model option updates.
    ///
    /// # Errors
    /// Returns [`SessionError::Store`] ([`rpi_session::StoreError::Busy`]) if `patch.options` is supplied while a run is active.
    pub async fn update_metadata(
        &self,
        patch: UpdateSessionRequest,
    ) -> Result<Session, SessionError> {
        self.update_session(patch, None).await
    }

    /// Applies partial session metadata, archive status, generation options, and an optional
    /// idle-only atomic model switch.
    ///
    /// # Errors
    /// Returns [`SessionError::Store`] ([`rpi_session::StoreError::Busy`]) if `patch.options` or `model_switch` is supplied while a run
    /// is active, or [`SessionError::Invalid`] if the replacement model does not support tool calling.
    pub async fn update_session(
        &self,
        patch: UpdateSessionRequest,
        model_switch: Option<(Client, Model, RequestOptions)>,
    ) -> Result<Session, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::UpdateMetadata {
            patch,
            model_switch,
            reply,
        })
        .await?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    /// Applies idle-only runtime overrides during re-entrant `open_session`.
    ///
    /// When `overrides.is_empty()`, returns the current snapshot idempotently even if busy.
    /// When any override is present and a run is active, returns [`SessionError::Store`] ([`rpi_session::StoreError::Busy`]).
    ///
    /// # Errors
    /// Returns [`SessionError::Store`], [`SessionError::Invalid`], or [`SessionError::Closed`].
    pub async fn apply_open_overrides(
        &self,
        overrides: OpenSessionOverrides,
    ) -> Result<Session, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::ApplyOpenOverrides { overrides, reply })
            .await?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    /// Lists pending or all approval requests recorded in this session.
    ///
    /// # Errors
    /// Returns [`SessionError::Closed`] when the owner no longer accepts requests.
    pub async fn approvals(
        &self,
        status: ApprovalStatusFilter,
    ) -> Result<Vec<ApprovalRequest>, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::Approvals { status, reply }).await?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    /// Queries one approval request by ID.
    ///
    /// # Errors
    /// Returns [`SessionError::Store`] ([`rpi_session::StoreError::UnknownApproval`]) if the approval does not belong to this session.
    pub async fn approval(
        &self,
        approval_id: &ApprovalId,
    ) -> Result<ApprovalRequest, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::Approval {
            approval_id: approval_id.clone(),
            reply,
        })
        .await?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    /// Resolves a pending approval request without blocking queries or execution control.
    ///
    /// Re-submitting the exact same decision is idempotent; a different decision returns
    /// [`SessionError::Store`] ([`rpi_session::StoreError::ApprovalConflict`]); disallowed decisions return
    /// [`SessionError::InvalidApprovalDecision`].
    ///
    /// # Errors
    /// Rejects unknown, expired, conflicting, or disallowed decisions.
    pub async fn respond_approval(
        &self,
        approval_id: &ApprovalId,
        reply_body: ApprovalReply,
    ) -> Result<ApprovalRequest, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::RespondApproval {
            approval_id: approval_id.clone(),
            reply_body,
            reply,
        })
        .await?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    /// Cancels any active run, closes the session owner, and releases its log write lock.
    ///
    /// # Errors
    /// Reports a session task that terminated with a storage or runtime fault.
    pub async fn close(&self) -> Result<(), SessionError> {
        self.close_force(true).await
    }

    /// Closes the session owner; when `force == false` and a run is active, returns
    /// [`SessionError::Store`] ([`rpi_session::StoreError::Busy`]) without cancelling or closing.
    ///
    /// # Errors
    /// Returns [`SessionError::Store`] ([`rpi_session::StoreError::Busy`]) when `force == false` and busy, or a task fault on join.
    pub async fn close_force(&self, force: bool) -> Result<(), SessionError> {
        self.close_with_reason(force, SessionCloseReason::ClientClosed)
            .await
    }

    /// Closes the session owner with an explicit [`SessionCloseReason`] emitted in `session.closed`.
    ///
    /// # Errors
    /// Returns [`SessionError::Store`] ([`rpi_session::StoreError::Busy`]) when `force == false` and busy, or a task fault on join.
    pub async fn close_with_reason(
        &self,
        force: bool,
        reason: SessionCloseReason,
    ) -> Result<(), SessionError> {
        if self.snapshot().session.status == SessionStatus::Closed {
            return self.task.join().await;
        }
        let (reply, receive) = oneshot::channel();
        if self
            .send(Command::Close {
                force,
                reason,
                reply,
            })
            .await
            .is_err()
        {
            return self.task.join().await;
        }
        match receive.await {
            Ok(Ok(())) => self.task.join().await,
            Ok(Err(err)) => Err(err),
            Err(_) => self.task.join().await,
        }
    }

    /// Returns the retained concrete failure for a run, including SDK drafts and source chains.
    ///
    /// # Errors
    /// Rejects unknown runs or a closed session task.
    pub async fn run_error(
        &self,
        run_id: &RunId,
    ) -> Result<Option<Arc<SessionError>>, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::Error {
            run_id: run_id.clone(),
            reply,
        })
        .await?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    /// Queries the authoritative compiled [`SessionContextView`] (`GET /context`) for this live
    /// session without blocking active execution or manual compaction.
    ///
    /// # Errors
    /// Returns [`SessionError`] if a referenced artifact cannot be read or the session is closed.
    pub async fn context_view(&self) -> Result<SessionContextView, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::Context { reply }).await?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    /// Lists accepted inputs not yet materialized in history.
    ///
    /// # Errors
    /// Returns [`SessionError::Closed`] when the owner no longer accepts requests.
    pub async fn pending_inputs(&self) -> Result<Vec<Input>, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::Pending { reply }).await?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    /// Explicitly prunes historical tool result outputs outside the requested recent protection
    /// window while idle, recording an orthogonal `ContextPruned` event and emitting `context.pruned`.
    ///
    /// # Errors
    /// Rejects active runs/compaction (`StoreError::Busy`) or storage failures.
    pub async fn prune(
        &self,
        request: PruneSessionRequest,
    ) -> Result<PruneSessionResponse, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::Prune { request, reply }).await?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    /// Replaces model generation options for subsequent runs while idle.
    ///
    /// # Errors
    /// Rejects busy or closed sessions.
    pub async fn set_options(&self, options: RequestOptions) -> Result<(), SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::Options { options, reply }).await?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    /// Hot-switches the active [`ApprovalMode`] for this live session, respecting Managed
    /// governance locks and subagent privilege bounds.
    ///
    /// # Errors
    /// Rejects modes disabled by Managed governance policy, subagent escalation attempts,
    /// or a faulted/closed session.
    pub async fn set_permission_mode(
        &self,
        mode: ApprovalMode,
    ) -> Result<ApprovalMode, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::SetPermissionMode { mode, reply })
            .await?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    /// Updates the session's workspace trust state with a freshly resolved [`rpi_policy::PolicySnapshot`]
    /// and optional repository policy summary injected by the host.
    ///
    /// # Errors
    /// Returns [`SessionError::Closed`] or [`SessionError::Faulted`] if the session is unavailable.
    pub async fn set_workspace_trust(
        &self,
        trust: rpi_policy::WorkspaceTrust,
        known: bool,
        policy_snapshot: rpi_policy::PolicySnapshot,
        repo_policy_summary: Option<rpi_protocol::RepoPolicySummary>,
    ) -> Result<(), SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::SetWorkspaceTrust {
            trust,
            known,
            policy_snapshot,
            repo_policy_summary,
            reply,
        })
        .await?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    /// Queries the live `/permissions` diagnostic view for this session.
    ///
    /// # Errors
    /// Returns [`SessionError::Closed`] or [`SessionError::Faulted`] if the session is unavailable.
    pub async fn permissions_view(&self) -> Result<SessionPermissionsView, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::PermissionsView { reply }).await?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    /// Revokes one live session grant (or session rule) by identifier, returning `true` if a
    /// matching grant was removed.
    ///
    /// # Errors
    /// Returns [`SessionError::Closed`] or [`SessionError::Faulted`] if the session is unavailable.
    pub async fn revoke_grant(&self, grant_id: &str) -> Result<bool, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::RevokeGrant {
            grant_id: grant_id.to_owned(),
            reply,
        })
        .await?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    /// Clears all live session-scoped approval grants and session rules, returning the number
    /// of grants revoked.
    ///
    /// # Errors
    /// Returns [`SessionError::Closed`] or [`SessionError::Faulted`] if the session is unavailable.
    pub async fn clear_grants(&self) -> Result<usize, SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::ClearGrants { reply }).await?;
        receive.await.map_err(|_| SessionError::Closed)?
    }

    async fn send(&self, command: Command) -> Result<(), SessionError> {
        self.commands
            .send(command)
            .await
            .map_err(|_| SessionError::Closed)
    }

    #[cfg(test)]
    pub(crate) async fn fail_at(&self, sequence: u64) -> Result<(), SessionError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::FailAt { sequence, reply }).await?;
        receive.await.map_err(|_| SessionError::Closed)?
    }
}
