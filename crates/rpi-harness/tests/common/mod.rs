//! Test fixtures drive only the public actor API; they contain no execution engine.
#![expect(
    dead_code,
    reason = "each integration suite uses a different subset of actor fixture helpers"
)]
use rpi_agent::CancellationToken;
use rpi_ai::{Client, Model};
use rpi_harness::{
    Runtime, RuntimeError, SessionError, SessionHandle, SessionOptions, SessionPersistence,
    WorkspaceOptions,
};
use rpi_protocol::{
    Input, Item, Run, RunId, RunStatus, ServerEvent, ServerEventPayload, SessionContextView,
    SessionId, SessionResources, SessionTreeView,
};
use std::{path::Path, sync::Arc};

pub struct Fixture {
    runtime: Runtime,
    handle: SessionHandle,
    settings: WorkspaceOptions,
    resources: SessionResources,
    context: SessionContextView,
    items: Vec<Item>,
    tree: SessionTreeView,
    pending: Vec<Input>,
    last: Option<Run>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolResultEntry {
    pub tool_call_id: String,
    pub tool_name: String,
    pub content: String,
    pub is_error: bool,
    pub artifact_id: Option<rpi_protocol::ArtifactId>,
}

pub struct DisplayReceiver(tokio::sync::broadcast::Receiver<ServerEvent>);

impl DisplayReceiver {
    pub fn try_recv(
        &mut self,
    ) -> Result<ServerEventPayload, tokio::sync::broadcast::error::TryRecvError> {
        self.0.try_recv().map(|event| event.payload)
    }

    pub async fn recv(
        &mut self,
    ) -> Result<ServerEventPayload, tokio::sync::broadcast::error::RecvError> {
        self.0.recv().await.map(|event| event.payload)
    }

    pub fn try_recv_event(
        &mut self,
    ) -> Result<ServerEvent, tokio::sync::broadcast::error::TryRecvError> {
        self.0.try_recv()
    }
}

impl Fixture {
    pub fn handle(&self) -> &SessionHandle {
        &self.handle
    }

    pub async fn new(
        client: Client,
        model: Model,
        settings: WorkspaceOptions,
    ) -> Result<Self, RuntimeError> {
        let runtime = Runtime::new();
        let handle = runtime
            .create_session(SessionOptions {
                workspace: settings.clone(),
                ..SessionOptions::new(client, model)
            })
            .await?;
        Self::attach(runtime, handle, settings).await
    }

    pub async fn create(
        client: Client,
        model: Model,
        settings: WorkspaceOptions,
        path: impl AsRef<Path>,
    ) -> Result<Self, RuntimeError> {
        let path = path.as_ref();
        let store_root = path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        let session_id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.parse::<SessionId>().ok());
        let runtime = Runtime::new();
        let handle = runtime
            .create_session(SessionOptions {
                session_id,
                persistence: SessionPersistence::Persisted { store_root },
                workspace: settings.clone(),
                ..SessionOptions::new(client, model)
            })
            .await?;
        Self::attach(runtime, handle, settings).await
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
                    workspace: settings.clone(),
                    ..SessionOptions::new(client, model)
                },
                path,
            )
            .await?;
        Self::attach(runtime, handle, settings).await
    }

    async fn attach(
        runtime: Runtime,
        handle: SessionHandle,
        settings: WorkspaceOptions,
    ) -> Result<Self, RuntimeError> {
        let resources = handle.resources().await?;
        let context = handle.context_view().await?;
        let tree = handle.tree(true).await?;
        let pending = handle.pending_inputs().await?;
        let snap = handle.snapshot();
        Ok(Self {
            runtime,
            handle,
            settings,
            resources,
            context,
            items: snap.items,
            tree,
            pending,
            last: snap.latest_run,
        })
    }

    pub async fn refresh(&mut self) -> Result<(), SessionError> {
        self.resources = self.handle.resources().await?;
        self.context = self.handle.context_view().await?;
        self.tree = self.handle.tree(true).await?;
        self.pending = self.handle.pending_inputs().await?;
        let snap = self.handle.snapshot();
        self.items = snap.items;
        self.last = snap.latest_run;
        Ok(())
    }

    pub async fn accept(&self, input: Input) -> Result<RunId, RuntimeError> {
        self.handle
            .submit(input)
            .await
            .map(|run| run.id)
            .map_err(RuntimeError::from)
    }

    pub fn control_handle(&self) -> SessionHandle {
        self.handle.clone()
    }

    pub async fn run_accepted(
        &mut self,
        run: RunId,
        cancellation: CancellationToken,
    ) -> Result<Run, Arc<SessionError>> {
        let result = tokio::select! {
            result = self.handle.wait(&run) => result,
            _ = cancellation.cancelled() => {
                let _ = self.handle.cancel(&run).await;
                self.handle.wait(&run).await
            }
        };
        let diagnostic = self.handle.run_error(&run).await.map_err(failure)?;
        self.refresh().await.map_err(failure)?;
        let result = result.map_err(failure)?;
        if let Some(error) = diagnostic {
            return Err(error);
        }
        assert_ne!(
            result.status,
            RunStatus::Failed,
            "failed business result must retain its concrete diagnostic"
        );
        Ok(result)
    }

    pub async fn prompt(
        &mut self,
        input: Input,
        cancellation: CancellationToken,
    ) -> Result<Run, Arc<SessionError>> {
        let run = self.handle.submit(input).await.map_err(failure)?;
        self.run_accepted(run.id, cancellation).await
    }

    pub fn items(&self) -> &[Item] {
        &self.items
    }

    pub fn tool_results(&self) -> Vec<ToolResultEntry> {
        self.items
            .iter()
            .filter_map(|item| match item {
                Item::ToolCall {
                    call_id,
                    tool_name,
                    output: Some(parts),
                    is_error,
                    artifact_id,
                    ..
                } => {
                    let content = parts
                        .iter()
                        .filter_map(|p| match p {
                            rpi_protocol::ContentPart::Text { text } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    Some(ToolResultEntry {
                        tool_call_id: call_id.clone(),
                        tool_name: tool_name.clone(),
                        content,
                        is_error: is_error.unwrap_or(false),
                        artifact_id: artifact_id.clone(),
                    })
                }
                _ => None,
            })
            .collect()
    }

    pub fn context_view(&self) -> &SessionContextView {
        &self.context
    }

    pub fn resources(&self) -> &SessionResources {
        &self.resources
    }

    pub fn tree(&self) -> &SessionTreeView {
        &self.tree
    }

    pub fn pending_inputs(&self) -> &[Input] {
        &self.pending
    }

    pub fn settings(&self) -> &WorkspaceOptions {
        &self.settings
    }

    pub fn last_run(&self) -> Option<&Run> {
        self.last.as_ref()
    }

    pub fn session_id(&self) -> SessionId {
        self.handle.session_id().clone()
    }

    pub fn record_seq(&self) -> u64 {
        self.handle.snapshot().session.record_seq.value()
    }

    pub fn subscribe(&self) -> DisplayReceiver {
        DisplayReceiver(self.handle.subscribe())
    }

    pub async fn close(&self) -> Result<(), RuntimeError> {
        self.handle.close().await?;
        self.runtime.shutdown().await
    }
}

fn failure(error: SessionError) -> Arc<SessionError> {
    match error {
        SessionError::RunFailed(error) => error,
        error => Arc::new(error),
    }
}
