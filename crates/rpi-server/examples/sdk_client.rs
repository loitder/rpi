//! Official Rust SDK (`rpi-client`) example demonstrating session creation, SSE streaming,
//! idempotent run submission, and long-polling wait against an in-process `rpi-server`.
//!
//! Run with:
//! `cargo run -p rpi-server --example sdk_client`

use futures::StreamExt;
use rpi_ai::{
    ApiKind, Auth, BlockKind, Client as AiClient, ContentDelta, Model, ProviderOptions, StopReason,
    api::scripted::{ScriptStep, ScriptedAdapter},
    stream::AdapterEvent,
};
use rpi_client::{HttpClient, RpiClient};
use rpi_protocol::{CreateSessionRequest, Input, ServerEventPayload, StartRunRequest};
use rpi_server::{
    BoundAddr, HttpServer, ListenAddr, ModelProfile, ModelRegistry, ServerConfig, ServerCore,
};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Arc,
};
use tokio::sync::oneshot;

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
                delta: ContentDelta::Text("Hello from rpi-client SDK!".into()),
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
    let ai_client = AiClient::builder()
        .provider(ProviderOptions::new(
            "offline",
            "http://localhost/v1",
            Auth::None,
        ))
        .model(model.clone())
        .adapter(adapter)
        .build()?;
    let registry =
        ModelRegistry::new().with_profile(ModelProfile::new(model, ai_client).as_default());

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

    // --- Official rpi-client SDK usage ---
    let sdk = HttpClient::connect(format!("http://{addr}"), None)?;
    let session = sdk.create_session(CreateSessionRequest::default()).await?;

    let mut events = sdk.subscribe_session(&session.id, None).await?;
    let sse_task = tokio::spawn(async move {
        let mut received = Vec::new();
        while let Some(frame) = events.next().await {
            let event = frame?;
            let done = matches!(event.payload, ServerEventPayload::RunCompleted { .. });
            received.push(event);
            if done {
                break;
            }
        }
        Ok::<_, rpi_client::ClientError>(received)
    });

    let run = sdk
        .start_run(
            &session.id,
            StartRunRequest {
                input: Input::text("Say hello"),
                max_steps: None,
                options: None,
            },
            Some("demo-1"),
        )
        .await?;
    let settled = sdk.wait_run(&session.id, &run.id, 30_000).await?;
    let collected = sse_task.await??;

    println!(
        "Run {} => {:?} ({} SSE events)",
        settled.id,
        settled.output_text,
        collected.len()
    );

    let _ = tx.send(());
    let _ = handle.await;
    Ok(())
}
