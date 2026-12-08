//! Test fixtures drive only the public actor API; they contain no execution engine.
#![expect(
    dead_code,
    reason = "each integration suite uses a different subset of actor fixture helpers"
)]
use rpi_agent::{AgentMessage, CancellationToken};
use rpi_ai::{Client, Model};
use rpi_harness::{
    ContextProjection, PromptSnapshot, Runtime, RuntimeError, SessionError, SessionHandle,
    SessionOptions, SessionPersistence, SessionTree, WorkspaceOptions,
};
use rpi_protocol::{DisplayEvent, PromptInput, RunId, RunOutcome, RunResult, SessionId};
use std::{path::Path, sync::Arc};

pub struct Fixture {
    runtime: Runtime,
    handle: SessionHandle,
    settings: WorkspaceOptions,
    resources: PromptSnapshot,
    projection: ContextProjection,
    tree: SessionTree,
    pending: Vec<PromptInput>,
    last: Option<RunResult>,
}
pub struct DisplayReceiver(tokio::sync::broadcast::Receiver<rpi_harness::RuntimeEvent>);
impl DisplayReceiver {
    pub fn try_recv(
        &mut self,
    ) -> Result<DisplayEvent, tokio::sync::broadcast::error::TryRecvError> {
        self.0.try_recv().map(|event| event.event)
    }
    pub async fn recv(&mut self) -> Result<DisplayEvent, tokio::sync::broadcast::error::RecvError> {
        self.0.recv().await.map(|event| event.event)
    }
}
impl Fixture {
    pub async fn new(
        client: Client,
        model: Model,
        settings: WorkspaceOptions,
    ) -> Result<Self, RuntimeError> {
        let runtime = Runtime::new();
        let handle = runtime
            .create_session(SessionOptions {
                workspace: settings,
                ..SessionOptions::new(client, model)
            })
            .await?;
        Self::attach(runtime, handle).await
    }
    pub async fn create(
        client: Client,
        model: Model,
        settings: WorkspaceOptions,
        path: impl AsRef<Path>,
    ) -> Result<Self, RuntimeError> {
        let runtime = Runtime::new();
        let handle = runtime
            .create_session(SessionOptions {
                persistence: SessionPersistence::Jsonl(path.as_ref().to_owned()),
                workspace: settings,
                ..SessionOptions::new(client, model)
            })
            .await?;
        Self::attach(runtime, handle).await
    }
    pub async fn open(
        client: Client,
        model: Model,
        settings: WorkspaceOptions,
        path: impl AsRef<Path>,
    ) -> Result<Self, RuntimeError> {
        let runtime = Runtime::new();
        let handle = runtime
            .open_session(
                SessionOptions {
                    workspace: settings,
                    ..SessionOptions::new(client, model)
                },
                path,
            )
            .await?;
        Self::attach(runtime, handle).await
    }
    async fn attach(runtime: Runtime, handle: SessionHandle) -> Result<Self, RuntimeError> {
        let (settings, resources) = handle.resources().await?;
        let mut fixture = Self {
            runtime,
            handle,
            settings,
            resources,
            projection: Default::default(),
            tree: Default::default(),
            pending: Vec::new(),
            last: None,
        };
        fixture.refresh().await?;
        Ok(fixture)
    }
    async fn refresh(&mut self) -> Result<(), RuntimeError> {
        self.projection = self.handle.projection().await?;
        self.tree = self.handle.tree().await?;
        self.pending = self.handle.pending_inputs().await?;
        self.last = self.handle.snapshot().last_run;
        Ok(())
    }
    pub async fn accept(&self, input: PromptInput) -> Result<RunId, RuntimeError> {
        self.handle.submit(input).await
    }
    pub fn control_handle(&self) -> SessionHandle {
        self.handle.clone()
    }
    pub async fn run_accepted(
        &mut self,
        run: RunId,
        cancellation: CancellationToken,
    ) -> Result<RunResult, Arc<SessionError>> {
        let result = tokio::select! {
            result = self.handle.wait(run) => result,
            _ = cancellation.cancelled() => { let _ = self.handle.cancel(run).await; self.handle.wait(run).await },
        };
        let diagnostic = self.handle.run_error(run).await.map_err(failure)?;
        self.refresh().await.map_err(failure)?;
        let result = result.map_err(failure)?;
        if let Some(error) = diagnostic {
            return Err(error);
        }
        assert_ne!(
            result.outcome,
            RunOutcome::Failed,
            "failed business result must retain its concrete diagnostic"
        );
        Ok(result)
    }
    pub async fn prompt(
        &mut self,
        input: PromptInput,
        cancellation: CancellationToken,
    ) -> Result<RunResult, Arc<SessionError>> {
        let run = self.handle.submit(input).await.map_err(failure)?;
        self.run_accepted(run, cancellation).await
    }
    pub fn history(&self) -> &[AgentMessage] {
        &self.projection.messages
    }
    pub fn projection(&self) -> &ContextProjection {
        &self.projection
    }
    pub fn tree(&self) -> &SessionTree {
        &self.tree
    }
    pub fn pending_inputs(&self) -> &[PromptInput] {
        &self.pending
    }
    pub fn prompt_snapshot(&self) -> &PromptSnapshot {
        &self.resources
    }
    pub fn settings(&self) -> &WorkspaceOptions {
        &self.settings
    }
    pub fn last_run(&self) -> Option<&RunResult> {
        self.last.as_ref()
    }
    pub fn session_id(&self) -> SessionId {
        self.handle.session_id().clone()
    }
    pub fn record_seq(&self) -> u64 {
        self.handle.snapshot().record_seq
    }
    pub fn subscribe(&self) -> DisplayReceiver {
        DisplayReceiver(self.handle.subscribe())
    }
    pub async fn close(&self) -> Result<(), RuntimeError> {
        self.handle.close().await?;
        self.runtime.shutdown().await
    }
}
fn failure(error: RuntimeError) -> Arc<SessionError> {
    match error {
        RuntimeError::Session(error) => Arc::new(error),
        RuntimeError::RunFailed(error) => error,
        error => Arc::new(SessionError::Invalid(error.to_string())),
    }
}
