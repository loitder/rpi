use rpi_ai::{Client, Model, RequestOptions};
use rpi_harness::{
    ResourceCatalog, Runtime, SessionHandle, SessionOptions, SessionPersistence, SessionStore,
    WorkspaceOptions,
};
use rpi_protocol::SessionId;
use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicU64, Ordering},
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
    pub request_options: RequestOptions,
    pub settings: WorkspaceOptions,
    pub store: SessionStore,
    pub resources: ResourceCatalog,
}

fn fresh_cli_session_id() -> anyhow::Result<SessionId> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    Ok(SessionId::from_suffix(format!(
        "{nanos:x}_{:x}_{seq:x}",
        std::process::id()
    ))?)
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
            request_options: self.request_options.clone(),
            ..SessionOptions::new(self.client.clone(), self.model.clone())
        };
        let handle = if let Some(id) = id {
            let id: SessionId = id.parse()?;
            let path = self.store.session_path(&id);
            runtime.open_session(options, path).await?
        } else {
            let new_id = fresh_cli_session_id()?;
            let path = self.store.session_path(&new_id);
            runtime
                .create_session(SessionOptions {
                    persistence: SessionPersistence::Jsonl(path),
                    ..options
                })
                .await?
        };
        Ok(handle)
    }
}
