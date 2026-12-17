//! Phase 4 SDK `SdkApprovalHandler` integration tests over both `LocalClient` and `HttpClient`.

#![cfg(feature = "embedded")]

use rpi_ai::{
    ApiKind, Auth, BlockKind, Client as AiClient, ContentDelta, Model, ProviderOptions, Secret,
    StopReason, Usage as AiUsage,
    api::scripted::{ScriptStep, ScriptedAdapter},
    stream::AdapterEvent,
};
use rpi_client::{
    Client, Endpoint, FnSdkApprovalHandler, ListItemsQuery, drive_run_approvals_with_callback,
};
use rpi_protocol::{
    ApprovalDecision, ApprovalReply, ContentPart, CreateSessionRequest, Input, Item, ItemStatus,
    PermissionEffectDto, PermissionModeDto, PermissionRuleDto, PermissionsConfigDto,
    PersistenceMode, RunStatus, StartRunRequest, ToolSelectorDto,
};
use rpi_server::{
    AuthConfig, AuthToken, BoundAddr, HttpServer, ListenAddr, ModelProfile, ModelRegistry,
    ServerConfig, ServerCore,
};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tokio::sync::oneshot;

const SDK_TEST_TOKEN: &str = "rpi-sdk-approval-test-token";

fn usage_step() -> ScriptStep {
    ScriptStep::Event(AdapterEvent::Usage(AiUsage {
        input_tokens: Some(10),
        output_tokens: Some(5),
        cache_read_tokens: None,
        cache_write_tokens: None,
        reasoning_tokens: None,
    }))
}

fn scripted_bash_registry(command: &str) -> ModelRegistry {
    let scripts = vec![
        vec![
            ScriptStep::Event(AdapterEvent::BlockStart {
                index: 0,
                kind: BlockKind::ToolCall,
            }),
            ScriptStep::Event(AdapterEvent::BlockDelta {
                index: 0,
                delta: ContentDelta::ToolCall {
                    id: "call_sdk_1".into(),
                    name: "bash".into(),
                    arguments: serde_json::json!({ "command": command }).to_string(),
                },
            }),
            ScriptStep::Event(AdapterEvent::BlockEnd {
                index: 0,
                replay: None,
            }),
            usage_step(),
            ScriptStep::Event(AdapterEvent::Done {
                reason: StopReason::ToolUse,
            }),
        ],
        vec![
            ScriptStep::Event(AdapterEvent::BlockStart {
                index: 0,
                kind: BlockKind::Text,
            }),
            ScriptStep::Event(AdapterEvent::BlockDelta {
                index: 0,
                delta: ContentDelta::Text("done".into()),
            }),
            ScriptStep::Event(AdapterEvent::BlockEnd {
                index: 0,
                replay: None,
            }),
            usage_step(),
            ScriptStep::Event(AdapterEvent::Done {
                reason: StopReason::Stop,
            }),
        ],
    ];

    let adapter = ScriptedAdapter::new(ApiKind::OpenAiChat, scripts);
    let mut model = Model::new("offline", "sdk-test-model", ApiKind::OpenAiChat);
    model.capabilities.tool_calling = true;
    let ai_client = AiClient::builder()
        .provider(ProviderOptions::new(
            "offline",
            "http://localhost/v1",
            Auth::Bearer(Secret::new("test-key")),
        ))
        .model(model.clone())
        .adapter(adapter)
        .build()
        .unwrap();

    let mut registry = ModelRegistry::new();
    registry.register(ModelProfile::new(model, ai_client).as_default());
    registry
}

async fn run_sdk_approval_scenario(client: &Client, workspace: &std::path::Path, allow: bool) {
    let session = client
        .create_session(CreateSessionRequest {
            cwd: Some(workspace.display().to_string()),
            title: Some("sdk-approval".into()),
            persistence: Some(PersistenceMode::Memory),
            permissions: Some(PermissionsConfigDto {
                mode: PermissionModeDto::Auto,
                rules: vec![PermissionRuleDto {
                    id: "ask-bash".into(),
                    tool: ToolSelectorDto::Builtin {
                        name: "bash".into(),
                    },
                    resource: None,
                    effect: PermissionEffectDto::Ask,
                }],
            }),
            ..CreateSessionRequest::default()
        })
        .await
        .unwrap();

    let run = client
        .start_run(
            &session.id,
            StartRunRequest {
                input: Input::text("run command"),
                max_steps: Some(4),
                options: None,
            },
            None,
        )
        .await
        .unwrap();

    let callback = FnSdkApprovalHandler::new(move |req| async move {
        assert_eq!(req.tool_name, "bash");
        if allow {
            ApprovalReply {
                decision: ApprovalDecision::AllowOnce,
                reason: None,
            }
        } else {
            ApprovalReply {
                decision: ApprovalDecision::Deny,
                reason: Some("blocked by CI policy".into()),
            }
        }
    });

    let (settled, summary) = tokio::time::timeout(
        Duration::from_secs(10),
        drive_run_approvals_with_callback(client, &session.id, &run.id, &callback),
    )
    .await
    .unwrap()
    .unwrap();

    assert_eq!(settled.status, RunStatus::Completed);
    assert_eq!(summary.handled, 1);
    if allow {
        assert_eq!(summary.allowed, 1);
        assert_eq!(summary.denied, 0);
    } else {
        assert_eq!(summary.allowed, 0);
        assert_eq!(summary.denied, 1);
    }

    let items = client
        .list_items(&session.id, ListItemsQuery::default())
        .await
        .unwrap();
    let tool_item = items
        .data
        .iter()
        .find(|i| matches!(i, Item::ToolCall { .. }))
        .expect("expected bash ToolCall item");
    match tool_item {
        Item::ToolCall { status, output, .. } => {
            if allow {
                assert_eq!(*status, ItemStatus::Completed);
            } else {
                assert_eq!(*status, ItemStatus::Denied);
                let text: String = output
                    .as_deref()
                    .unwrap_or(&[])
                    .iter()
                    .filter_map(|p| match p {
                        ContentPart::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                assert!(
                    text.contains("blocked by CI policy"),
                    "denied feedback must propagate to tool output, got: {text}"
                );
            }
        }
        other => panic!("unexpected item: {other:?}"),
    }
}

#[tokio::test]
async fn sdk_approval_handler_drives_allow_and_deny_over_local_client() {
    for allow in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let config = ServerConfig::new(dir.path(), dir.path().join("sessions"));
        let core =
            Arc::new(ServerCore::new(config, scripted_bash_registry("printf sdk-ok")).unwrap());
        let client = Client::local(Arc::clone(&core));
        run_sdk_approval_scenario(&client, dir.path(), allow).await;
        core.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn sdk_approval_handler_drives_allow_and_deny_over_http_client() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = ServerConfig::new(dir.path(), dir.path().join("sessions"));
    config.listen = ListenAddr::Tcp(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0));
    config.auth = AuthConfig {
        token: Some(AuthToken::new(SDK_TEST_TOKEN)),
        ..AuthConfig::default()
    };

    let core =
        Arc::new(ServerCore::new(config, scripted_bash_registry("printf sdk-http-ok")).unwrap());
    let server = HttpServer::bind(Arc::clone(&core)).await.unwrap();
    let endpoint = match server.local_addr() {
        BoundAddr::Tcp(addr) => Endpoint::parse(&format!("http://{addr}")).unwrap(),
        _ => unreachable!(),
    };
    let (tx, rx) = oneshot::channel();
    let join = tokio::spawn(async move {
        server
            .serve_with_shutdown(async move {
                let _ = rx.await;
            })
            .await
    });

    let client = Client::http(endpoint, Some(SDK_TEST_TOKEN.to_owned())).unwrap();
    run_sdk_approval_scenario(&client, dir.path(), true).await;

    let _ = tx.send(());
    let _ = tokio::time::timeout(Duration::from_secs(5), join).await;
}
