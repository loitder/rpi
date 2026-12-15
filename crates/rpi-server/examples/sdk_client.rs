//! Minimal M5 SDK wrapper example demonstrating <10-line headless `prompt_and_wait` and SSE streaming.
//!
//! Run with:
//! `cargo run -p rpi-server --example sdk_client`

use futures::StreamExt;
use rpi_ai::{
    ApiKind, Auth, BlockKind, Client, ContentDelta, Model, ProviderOptions, StopReason,
    api::scripted::{ScriptStep, ScriptedAdapter},
    stream::AdapterEvent,
};
use rpi_protocol::{
    CreateSessionRequest, Input, Run, ServerEvent, ServerEventPayload, Session, SessionId,
    StartRunRequest,
};
use rpi_server::{
    BoundAddr, HttpServer, ListenAddr, ModelProfile, ModelRegistry, ServerConfig, ServerCore,
};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Arc,
};
use tokio::sync::oneshot;

/// Minimal reusable Rust SDK client for `rpi-server` (HTTP REST + SSE).
struct RpiClient {
    base_url: String,
    http: reqwest::Client,
}

impl RpiClient {
    fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            http: reqwest::Client::new(),
        }
    }

    async fn create_session(&self) -> Result<Session, reqwest::Error> {
        self.http
            .post(format!("{}/v1/sessions", self.base_url))
            .json(&CreateSessionRequest::default())
            .send()
            .await?
            .error_for_status()?
            .json()
            .await
    }

    /// Submits a prompt and waits until the run settles in a single call.
    async fn prompt_and_wait(
        &self,
        session_id: &SessionId,
        prompt: &str,
        idempotency_key: &str,
    ) -> Result<Run, reqwest::Error> {
        let run: Run = self
            .http
            .post(format!("{}/v1/sessions/{session_id}/runs", self.base_url))
            .header("Idempotency-Key", idempotency_key)
            .json(&StartRunRequest {
                input: Input::text(prompt),
                max_steps: None,
                options: None,
            })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        self.http
            .get(format!(
                "{}/v1/sessions/{session_id}/runs/{}/wait?timeoutMs=30000",
                self.base_url, run.id
            ))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await
    }

    /// Opens an SSE event stream for a loaded session and collects events until `run.completed`.
    async fn subscribe_until_completed(
        &self,
        session_id: &SessionId,
    ) -> Result<Vec<ServerEvent>, reqwest::Error> {
        let resp = self
            .http
            .get(format!("{}/v1/sessions/{session_id}/events", self.base_url))
            .send()
            .await?
            .error_for_status()?;
        let mut bytes_stream = resp.bytes_stream();
        let mut buf = String::new();
        let mut events = Vec::new();
        while let Some(chunk) = bytes_stream.next().await {
            buf.push_str(&String::from_utf8_lossy(&chunk?));
            while let Some(pos) = buf.find("\n\n") {
                let block = buf[..pos].replace('\r', "");
                buf.drain(..pos + 2);
                let data: String = block
                    .lines()
                    .filter_map(|line| line.strip_prefix("data:").map(str::trim_start))
                    .collect::<Vec<_>>()
                    .join("\n");
                if data.is_empty() {
                    continue;
                }
                if let Ok(event) = serde_json::from_str::<ServerEvent>(&data) {
                    let done = matches!(event.payload, ServerEventPayload::RunCompleted { .. });
                    events.push(event);
                    if done {
                        return Ok(events);
                    }
                }
            }
        }
        Ok(events)
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Boot an in-process server backed by a deterministic offline mock model.
    let tmp = tempfile::tempdir()?;
    let adapter = ScriptedAdapter::new(
        ApiKind::OpenAiChat,
        vec![vec![
            ScriptStep::Event(AdapterEvent::BlockStart {
                index: 0,
                kind: BlockKind::Text,
            }),
            ScriptStep::Event(AdapterEvent::BlockDelta {
                index: 0,
                delta: ContentDelta::Text("Hello from rpi-server SDK!".into()),
            }),
            ScriptStep::Event(AdapterEvent::BlockEnd {
                index: 0,
                replay: None,
            }),
            ScriptStep::Event(AdapterEvent::Done {
                reason: StopReason::Stop,
            }),
        ]],
    );
    let mut model = Model::new("offline", "demo-model", ApiKind::OpenAiChat);
    model.capabilities.tool_calling = true;
    let client = Client::builder()
        .provider(ProviderOptions::new(
            "offline",
            "http://localhost/v1",
            Auth::None,
        ))
        .model(model.clone())
        .adapter(adapter)
        .build()?;
    let registry = ModelRegistry::new().with_profile(ModelProfile::new(model, client).as_default());

    let mut cfg = ServerConfig::new(tmp.path(), tmp.path().join("sessions"));
    cfg.listen = ListenAddr::Tcp(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0));
    let core = Arc::new(ServerCore::new(cfg, registry)?);
    let server = HttpServer::bind(core).await?;
    let BoundAddr::Tcp(addr) = server.local_addr().clone() else {
        unreachable!();
    };
    let (tx, rx) = oneshot::channel();
    let handle = tokio::spawn(async move {
        let _ = server
            .serve_with_shutdown(async move {
                let _ = rx.await;
            })
            .await;
    });

    // --- Minimal <10-line SDK usage ---
    let sdk = RpiClient::new(format!("http://{addr}"));
    let session = sdk.create_session().await?;
    let sse_sdk = RpiClient::new(format!("http://{addr}"));
    let sid = session.id.clone();
    let sse_task = tokio::spawn(async move { sse_sdk.subscribe_until_completed(&sid).await });
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    let run = sdk
        .prompt_and_wait(&session.id, "Say hello", "demo-1")
        .await?;
    let events = sse_task.await??;
    println!(
        "Run {} => {:?} ({} SSE events)",
        run.id,
        run.output_text,
        events.len()
    );

    let _ = tx.send(());
    let _ = handle.await;
    Ok(())
}
