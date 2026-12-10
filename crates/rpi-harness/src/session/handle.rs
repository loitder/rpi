use super::{
    RuntimeEvent, SessionStatus, SessionView,
    command::{Command, InputQueue},
};
use crate::{ContextProjection, RuntimeError, SessionTree};
use rpi_agent::CancellationToken;
use rpi_protocol::{EntryId, PromptInput, RunId, RunResult, SessionId};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

/// Client for one runner; controls remain responsive during model and tool work.
#[derive(Debug, Clone)]
pub struct SessionHandle {
    pub(crate) session_id: SessionId,
    pub(crate) commands: mpsc::Sender<Command>,
    pub(crate) snapshot: watch::Receiver<SessionView>,
    pub(crate) events: broadcast::Sender<RuntimeEvent>,
    pub(crate) shutdown: CancellationToken,
    pub(crate) task: std::sync::Arc<crate::runtime::SessionTask>,
}

impl SessionHandle {
    /// Resolves an approval without blocking queries or execution control.
    ///
    /// # Errors
    /// Rejects unknown, expired, conflicting or invalid decisions.
    pub async fn respond_approval(
        &self,
        response: rpi_protocol::ApprovalResponse,
    ) -> Result<(), RuntimeError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::RespondApproval { response, reply })
            .await?;
        receive.await.map_err(|_| RuntimeError::Closed)?
    }

    /// Stable conversation identity.
    pub fn session_id(&self) -> &SessionId {
        &self.session_id
    }

    /// Returns current committed history even while the runner is busy.
    pub fn snapshot(&self) -> SessionView {
        self.snapshot.borrow().clone()
    }

    /// Subscribes to latest-state changes, coalescing updates for slow readers.
    pub fn watch(&self) -> watch::Receiver<SessionView> {
        self.snapshot.clone()
    }

    /// Subscribes to bounded display events; lag never delays execution or commits.
    pub fn subscribe(&self) -> broadcast::Receiver<RuntimeEvent> {
        self.events.subscribe()
    }

    /// Durably accepts input and returns its run identity before executing it.
    ///
    /// # Errors
    /// Rejects blank input, a busy/faulted session, or a closing execution host.
    pub async fn submit(&self, input: PromptInput) -> Result<RunId, RuntimeError> {
        if self.shutdown.is_cancelled() {
            return Err(RuntimeError::ShuttingDown);
        }
        let (reply, receive) = oneshot::channel();
        self.send(Command::Submit { input, reply }).await?;
        receive.await.map_err(|_| RuntimeError::Closed)?
    }

    /// Waits for a run's final result independently of its best-effort event stream.
    ///
    /// Multiple clients may wait, and earlier results remain queryable until close.
    /// # Errors
    /// Rejects unknown identities and reports an uncommittable final result.
    pub async fn wait(&self, run_id: RunId) -> Result<RunResult, RuntimeError> {
        if let Some(result) = self.settled_result(run_id) {
            return Ok(result);
        }
        let (reply, receive) = oneshot::channel();
        if self.send(Command::Wait { run_id, reply }).await.is_err() {
            return self.settled_result(run_id).ok_or(RuntimeError::Closed);
        }
        match receive.await {
            Ok(result) => result,
            Err(_) => self.settled_result(run_id).ok_or(RuntimeError::Closed),
        }
    }

    fn settled_result(&self, run_id: RunId) -> Option<RunResult> {
        let snapshot = self.snapshot();
        if snapshot.active_run.is_some() {
            return None;
        }
        snapshot.last_run.filter(|result| result.run_id == run_id)
    }

    /// Queues input at the next steering boundary of the specified active run.
    ///
    /// # Errors
    /// Rejects stale run identities, blank text, cancellation, or storage failure.
    pub async fn steer(&self, run_id: RunId, input: PromptInput) -> Result<(), RuntimeError> {
        self.enqueue(run_id, input, InputQueue::Steering).await
    }

    /// Queues input after steering and automatic tool continuation are exhausted.
    ///
    /// # Errors
    /// Rejects stale run identities, blank text, cancellation, or storage failure.
    pub async fn follow_up(&self, run_id: RunId, input: PromptInput) -> Result<(), RuntimeError> {
        self.enqueue(run_id, input, InputQueue::FollowUp).await
    }

    async fn enqueue(
        &self,
        run_id: RunId,
        input: PromptInput,
        queue: InputQueue,
    ) -> Result<(), RuntimeError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::Enqueue {
            run_id,
            input,
            queue,
            reply,
        })
        .await?;
        receive.await.map_err(|_| RuntimeError::Closed)?
    }

    /// Requests cooperative cancellation; [`Self::wait`] waits for complete cleanup.
    ///
    /// # Errors
    /// Rejects a stale run identity or a closed runner.
    pub async fn cancel(&self, run_id: RunId) -> Result<(), RuntimeError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::Cancel { run_id, reply }).await?;
        receive.await.map_err(|_| RuntimeError::Closed)?
    }

    /// Reads the complete committed conversation tree without waiting for execution.
    ///
    /// # Errors
    /// Returns closed if the runner has already stopped accepting commands.
    pub async fn tree(&self) -> Result<SessionTree, RuntimeError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::Tree { reply }).await?;
        receive.await.map_err(|_| RuntimeError::Closed)?
    }

    /// Moves the active cursor to a valid complete-message boundary while idle.
    ///
    /// Passing `None` selects an empty context and preserves all prior branches.
    /// # Errors
    /// Rejects busy sessions, invalid boundaries, storage failure, or closure.
    pub async fn navigate(&self, entry: Option<EntryId>) -> Result<(), RuntimeError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::Navigate { entry, reply }).await?;
        receive.await.map_err(|_| RuntimeError::Closed)?
    }

    /// Selects a prior entry as the parent of the next accepted run.
    ///
    /// # Errors
    /// Rejects busy sessions, incomplete tool groups, unknown entries, or closure.
    pub async fn branch(&self, entry: EntryId) -> Result<(), RuntimeError> {
        self.navigate(Some(entry)).await
    }

    /// Commits a supplied summary while retaining complete original history.
    ///
    /// The retained boundary must preserve complete tool-call/result groups.
    /// # Errors
    /// Rejects active runs, invalid boundaries, empty summaries, or storage failure.
    pub async fn compact(
        &self,
        summary: String,
        retained_from: EntryId,
    ) -> Result<ContextProjection, RuntimeError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::Compact {
            summary,
            retained_from,
            reply,
        })
        .await?;
        receive.await.map_err(|_| RuntimeError::Closed)?
    }

    /// Stops accepting commands, cancels an active run, and waits for its cleanup.
    ///
    /// # Errors
    /// Reports a runner that terminates without publishing its closed snapshot.
    pub async fn close(&self) -> Result<(), RuntimeError> {
        if self.snapshot().status == SessionStatus::Closed {
            return self.task.join().await;
        }
        let (reply, receive) = oneshot::channel();
        if self.send(Command::Close { reply }).await.is_err() {
            return self.task.join().await;
        }
        if receive.await.is_err() {
            return self.task.join().await;
        }
        self.task.join().await
    }

    async fn send(&self, command: Command) -> Result<(), RuntimeError> {
        self.commands
            .send(command)
            .await
            .map_err(|_| RuntimeError::Closed)
    }

    /// Returns the retained concrete failure, including an SDK draft and source chain.
    ///
    /// # Errors
    /// Rejects unknown runs or a closed session task.
    pub async fn run_error(
        &self,
        run_id: RunId,
    ) -> Result<Option<std::sync::Arc<crate::SessionError>>, RuntimeError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::Error { run_id, reply }).await?;
        receive.await.map_err(|_| RuntimeError::Closed)?
    }
    /// Reads the committed active context and source mapping.
    /// # Errors
    /// Returns closed when the owner no longer accepts requests.
    pub async fn projection(&self) -> Result<ContextProjection, RuntimeError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::Projection { reply }).await?;
        receive.await.map_err(|_| RuntimeError::Closed)?
    }
    /// Lists accepted inputs not yet materialized in history.
    /// # Errors
    /// Returns closed when the owner no longer accepts requests.
    pub async fn pending_inputs(&self) -> Result<Vec<PromptInput>, RuntimeError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::Pending { reply }).await?;
        receive.await.map_err(|_| RuntimeError::Closed)?
    }
    /// Reads loaded settings and resource metadata without accessing execution state.
    /// # Errors
    /// Returns closed when the owner no longer accepts requests.
    pub async fn resources(
        &self,
    ) -> Result<(crate::WorkspaceOptions, crate::PromptSnapshot), RuntimeError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::Resources { reply }).await?;
        receive.await.map_err(|_| RuntimeError::Closed)?
    }
    /// Replaces options for subsequent runs while idle.
    /// # Errors
    /// Rejects busy or closed sessions.
    pub async fn set_options(&self, options: rpi_ai::RequestOptions) -> Result<(), RuntimeError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::Options { options, reply }).await?;
        receive.await.map_err(|_| RuntimeError::Closed)?
    }
    /// Discards queued Core inputs; their durable acceptance remains inspectable.
    /// # Errors
    /// Rejects a stale run or a closed session.
    pub async fn clear_inputs(&self, run_id: RunId) -> Result<(), RuntimeError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::Clear { run_id, reply }).await?;
        receive.await.map_err(|_| RuntimeError::Closed)?
    }
    #[cfg(test)]
    pub(crate) async fn fail_at(&self, sequence: u64) -> Result<(), RuntimeError> {
        let (reply, receive) = oneshot::channel();
        self.send(Command::FailAt { sequence, reply }).await?;
        receive.await.map_err(|_| RuntimeError::Closed)?
    }
}
