use rpi_ai::{Client, Model};
use rpi_harness::{
    ResourceCatalog, Runtime, SessionHandle, SessionOptions, SessionPersistence, WorkspaceOptions,
};
use rpi_protocol::SessionId;
use std::{
    collections::BTreeMap,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) struct Sessions {
    pub source: std::sync::Arc<SessionSource>,
    pub handles: BTreeMap<String, SessionHandle>,
}

pub(crate) struct SessionSource {
    pub approval: rpi_harness::ApprovalOptions,
    pub client: Client,
    pub model: Model,
    pub settings: WorkspaceOptions,
    pub directory: PathBuf,
    pub resources: ResourceCatalog,
}

impl SessionSource {
    pub async fn open(&self, runtime: &Runtime, id: Option<&str>) -> anyhow::Result<SessionHandle> {
        if let Some(id) = id {
            let id: SessionId = id.parse()?;
            if let Ok(handle) = runtime.session(&id).await {
                return Ok(handle);
            }
        }
        let options = SessionOptions {
            approval: self.approval.clone(),
            workspace: self.settings.clone(),
            ..SessionOptions::new(self.client.clone(), self.model.clone())
        };
        let handle = if let Some(id) = id {
            let id: SessionId = id.parse()?;
            runtime
                .open_session(options, self.directory.join(format!("{id}.jsonl")))
                .await?
        } else {
            let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
            let name = format!("session-{nanos}-{}", std::process::id());
            runtime
                .create_session(SessionOptions {
                    persistence: SessionPersistence::Jsonl(
                        self.directory.join(format!("{name}.jsonl")),
                    ),
                    ..options
                })
                .await?
        };
        Ok(handle)
    }
}
