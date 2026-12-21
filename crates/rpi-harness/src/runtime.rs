//! Session registration, task ownership, and coordinated shutdown.
use crate::{
    RuntimeError, SessionError, SessionHandle, SessionOptions, SessionPersistence, SessionStatus,
    session::{Session, owner::Source},
};
use rpi_agent::CancellationToken;
use rpi_protocol::{SessionCloseReason, SessionId};
use std::{collections::BTreeMap, path::Path, sync::Arc};
use tokio::{sync::Mutex, task::JoinHandle};

#[derive(Default)]
struct Registry {
    sessions: BTreeMap<SessionId, SessionHandle>,
    tasks: BTreeMap<SessionId, Arc<SessionTask>>,
}

/// Execution host owning every live session task until close or shutdown has joined it.
#[derive(Default)]
pub struct Runtime {
    registry: Mutex<Registry>,
    shutdown: CancellationToken,
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runtime")
            .field("shutting_down", &self.shutdown.is_cancelled())
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
struct TaskState {
    task: Option<JoinHandle<Result<(), SessionError>>>,
    outcome: Option<Result<(), Arc<SessionError>>>,
}

/// Shared completion waits for the actual task, including concurrent closers.
#[derive(Default)]
pub(crate) struct SessionTask {
    state: Mutex<TaskState>,
}

impl std::fmt::Debug for SessionTask {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionTask").finish_non_exhaustive()
    }
}

impl SessionTask {
    pub async fn join(&self) -> Result<(), SessionError> {
        // Keep the lock across join: another closer must observe the cached
        // outcome, never an absent handle while the first closer is awaiting it.
        let mut state = self.state.lock().await;
        if state.outcome.is_none() {
            if let Some(task) = state.task.as_mut() {
                let outcome = match task.await {
                    Ok(result) => result,
                    Err(error) => Err(SessionError::Faulted(format!(
                        "session task failed: {error}"
                    ))),
                };
                state.task.take();
                state.outcome = Some(outcome.map_err(Arc::new));
            } else {
                return Err(SessionError::Closed);
            }
        }
        state
            .outcome
            .as_ref()
            .expect("joined session task has an outcome")
            .clone()
            .map_err(SessionError::RunFailed)
    }
}

impl Runtime {
    /// Creates an empty host; session creation requires a Tokio runtime.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a new conversation and transfers it to its unique owner task.
    ///
    /// # Errors
    /// Rejects invalid setup, existing session directories, duplicate identities, or shutdown.
    pub async fn create_session(
        &self,
        mut options: SessionOptions,
    ) -> Result<SessionHandle, RuntimeError> {
        self.ensure_open()?;
        let source = match std::mem::take(&mut options.persistence) {
            SessionPersistence::Memory => Source::Memory,
            SessionPersistence::Draft { store_root } => Source::Draft(store_root),
            SessionPersistence::Persisted { store_root } => Source::Persisted(store_root),
        };
        let session = Session::build(options, source).await?;
        self.register(session).await
    }

    /// Recovers an existing Schema v4 session directory (`<store_root>/<session_id>/`) before
    /// registering its unique owner task.
    ///
    /// Uses `session_dir` regardless of `options.persistence`.
    ///
    /// # Errors
    /// Rejects locked/corrupt logs, unsafe recovery, invalid setup, or shutdown.
    pub async fn open_session(
        &self,
        options: SessionOptions,
        session_dir: impl AsRef<Path>,
    ) -> Result<SessionHandle, RuntimeError> {
        self.ensure_open()?;
        let session =
            Session::build(options, Source::Open(session_dir.as_ref().to_owned())).await?;
        self.register(session).await
    }

    /// Closes and unloads a registered session, releasing its exclusive log write lock and
    /// reclaiming its task registry entry.
    ///
    /// When `force == false` and a run is active, returns `Err(RuntimeError::Session(SessionError::Store(StoreError::Busy { .. })))`
    /// without closing or unloading the session.
    ///
    /// # Errors
    /// Rejects unknown sessions, busy sessions when `force == false`, or task join failures.
    pub async fn close_session(&self, id: &SessionId, force: bool) -> Result<(), RuntimeError> {
        self.close_session_with_reason(id, force, SessionCloseReason::ClientClosed)
            .await
    }

    /// Closes and unloads a registered session with an explicit [`SessionCloseReason`].
    ///
    /// # Errors
    /// Rejects unknown sessions, busy sessions when `force == false`, or task join failures.
    pub async fn close_session_with_reason(
        &self,
        id: &SessionId,
        force: bool,
        reason: SessionCloseReason,
    ) -> Result<(), RuntimeError> {
        let handle = self.session(id).await?;
        handle.close_with_reason(force, reason).await?;
        let mut registry = self.registry.lock().await;
        if registry
            .sessions
            .get(id)
            .is_some_and(|existing| existing.snapshot().session.status == SessionStatus::Closed)
        {
            registry.sessions.remove(id);
            registry.tasks.remove(id);
        }
        Ok(())
    }

    fn ensure_open(&self) -> Result<(), RuntimeError> {
        if self.shutdown.is_cancelled() {
            Err(RuntimeError::ShuttingDown)
        } else {
            Ok(())
        }
    }

    #[cfg(test)]
    pub(crate) async fn register_test(
        &self,
        session: Session,
    ) -> Result<SessionHandle, RuntimeError> {
        self.register(session).await
    }

    async fn register(&self, session: Session) -> Result<SessionHandle, RuntimeError> {
        let mut registry = self.registry.lock().await;
        // Setup and recovery happen before this lock. If shutdown won the race,
        // dropping the unregistered owner releases its newly opened writer.
        self.ensure_open()?;
        let id = session.id().clone();
        if registry
            .sessions
            .get(&id)
            .is_some_and(|handle| handle.snapshot().session.status != SessionStatus::Closed)
        {
            return Err(RuntimeError::DuplicateSession(id));
        }
        let task = Arc::new(SessionTask::default());
        let (handle, join) = session.launch(self.shutdown.clone(), task.clone());
        task.state.lock().await.task = Some(join);
        registry.tasks.insert(id.clone(), task);
        registry.sessions.insert(id, handle.clone());
        Ok(handle)
    }

    /// Looks up a registered conversation, including its final closed view if not yet unloaded.
    ///
    /// # Errors
    /// Returns [`RuntimeError::UnknownSession`] for an unregistered identity.
    pub async fn session(&self, id: &SessionId) -> Result<SessionHandle, RuntimeError> {
        self.registry
            .lock()
            .await
            .sessions
            .get(id)
            .cloned()
            .ok_or_else(|| RuntimeError::UnknownSession(id.clone()))
    }

    /// Lists handles for all currently loaded (non-closed) sessions in stable session ID order.
    pub async fn loaded_handles(&self) -> Vec<SessionHandle> {
        self.registry
            .lock()
            .await
            .sessions
            .values()
            .filter(|handle| handle.snapshot().session.status != SessionStatus::Closed)
            .cloned()
            .collect()
    }

    /// Lists immutable published snapshots in stable session identity order.
    pub async fn list(&self) -> Vec<crate::SessionView> {
        self.registry
            .lock()
            .await
            .sessions
            .values()
            .map(SessionHandle::snapshot)
            .collect()
    }

    /// Cancels and joins every task before returning the first shutdown error.
    ///
    /// # Errors
    /// Reports a task that failed, after all other registered tasks have joined.
    pub async fn shutdown(&self) -> Result<(), RuntimeError> {
        self.shutdown.cancel();
        let tasks: Vec<Arc<SessionTask>> =
            self.registry.lock().await.tasks.values().cloned().collect();
        let mut first = None;
        for task in tasks {
            if let Err(error) = task.join().await {
                first.get_or_insert(RuntimeError::from(error));
            }
        }
        let mut registry = self.registry.lock().await;
        registry.tasks.clear();
        registry.sessions.clear();
        first.map_or(Ok(()), Err)
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::sync::Notify;

    #[tokio::test]
    async fn cancelled_join_waiter_preserves_the_task_for_concurrent_closers() {
        let release = Arc::new(Notify::new());
        let pending = release.clone();
        let task = Arc::new(SessionTask::default());
        task.state.lock().await.task = Some(tokio::spawn(async move {
            pending.notified().await;
            Ok(())
        }));
        assert!(
            tokio::time::timeout(Duration::from_millis(10), task.join())
                .await
                .is_err()
        );
        assert!(task.state.lock().await.task.is_some());
        let left = task.join();
        let right = task.join();
        release.notify_one();
        let (left, right) =
            tokio::time::timeout(Duration::from_secs(3), async { tokio::join!(left, right) })
                .await
                .unwrap();
        left.unwrap();
        right.unwrap();
        let state = task.state.lock().await;
        assert!(state.task.is_none());
        assert!(state.outcome.as_ref().unwrap().is_ok());
    }
}
