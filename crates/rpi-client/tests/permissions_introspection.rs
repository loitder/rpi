//! `/permissions` introspection, live grant revocation, and 3-mode hot-switching
//! integration tests over both `LocalClient` and `HttpClient`.

#![cfg(feature = "embedded")]

use rpi_ai::{
    ApiKind, Auth, BlockKind, Client as AiClient, ContentDelta, Model, ProviderOptions, Secret,
    StopReason, Usage as AiUsage,
    api::scripted::{ScriptStep, ScriptedAdapter},
    stream::AdapterEvent,
};
use rpi_client::{Client, Endpoint, ListApprovalsQuery};
use rpi_protocol::{
    ApprovalDecision, ApprovalReply, ApprovalStatusFilter, CreateSessionRequest, Input,
    PermissionMode, PermissionsConfig, RunStatus, SandboxMode, SessionStorage, StartRunRequest,
    UpdateSessionPermissionsRequest, WorkspaceTrust, WorkspaceTrustAction,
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

const PERM_TEST_TOKEN: &str = "rpi-permissions-test-token";

fn usage_step() -> ScriptStep {
    ScriptStep::Event(AdapterEvent::Usage(AiUsage {
        input_tokens: Some(10),
        output_tokens: Some(5),
        cache_read_tokens: None,
        cache_write_tokens: None,
        reasoning_tokens: None,
    }))
}

fn tool_call_then_done(call_id: &str, command: &str) -> Vec<Vec<ScriptStep>> {
    vec![
        vec![
            ScriptStep::Event(AdapterEvent::BlockStart {
                index: 0,
                kind: BlockKind::ToolCall,
            }),
            ScriptStep::Event(AdapterEvent::BlockDelta {
                index: 0,
                delta: ContentDelta::ToolCall {
                    id: call_id.into(),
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
    ]
}

fn scripted_three_turn_bash_registry(command: &str) -> ModelRegistry {
    let mut scripts = Vec::new();
    scripts.extend(tool_call_then_done("call_turn_1", command));
    scripts.extend(tool_call_then_done("call_turn_2", command));
    scripts.extend(tool_call_then_done("call_turn_3", command));

    let adapter = ScriptedAdapter::new(ApiKind::OpenAiChat, scripts);
    let mut model = Model::new("offline", "perm-test-model", ApiKind::OpenAiChat);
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

async fn wait_for_single_pending_approval(
    client: &Client,
    session_id: &rpi_protocol::SessionId,
) -> rpi_protocol::ApprovalRequest {
    for _ in 0..80 {
        let page = client
            .list_approvals(ListApprovalsQuery {
                session_id: Some(session_id.clone()),
                status: ApprovalStatusFilter::Pending,
                ..ListApprovalsQuery::default()
            })
            .await
            .unwrap();
        if let Some(first) = page.data.into_iter().next() {
            return first;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting for pending approval");
}

async fn run_live_grant_revocation_flow(client: &Client, workspace: &std::path::Path) {
    let session = client
        .create_session(CreateSessionRequest {
            cwd: Some(workspace.display().to_string()),
            title: Some("permissions-live-revoke".into()),
            persistence: Some(SessionStorage::Memory),
            permissions: Some(PermissionsConfig {
                mode: PermissionMode::Auto,
                rules: Vec::new(),
            }),
            ..CreateSessionRequest::default()
        })
        .await
        .unwrap();

    // 1. Initial permissions view: Auto mode, zero grants, unknown workspace trust, workspace-write sandbox.
    let initial = client.get_session_permissions(&session.id).await.unwrap();
    assert_eq!(initial.mode, PermissionMode::Auto);
    assert_eq!(initial.sandbox_mode, SandboxMode::WorkspaceWrite);
    assert_eq!(initial.workspace_trust, WorkspaceTrust::Untrusted);
    assert!(!initial.workspace_trust_known);
    assert!(!initial.allow_full_access);
    assert!(initial.session_grants.is_empty());

    // 2. Turn 1: bash call triggers Ask -> approve with AllowSession.
    let run1 = client
        .start_run(
            &session.id,
            StartRunRequest {
                input: Input::text("run turn 1"),
                max_steps: Some(4),
                options: None,
            },
            None,
        )
        .await
        .unwrap();
    let apr1 = wait_for_single_pending_approval(client, &session.id).await;
    client
        .reply_approval(
            &apr1.id,
            ApprovalReply {
                decision: ApprovalDecision::AllowSession,
                reason: None,
            },
        )
        .await
        .unwrap();
    let done1 = client
        .wait_run(&session.id, &run1.id, 10_000)
        .await
        .unwrap();
    assert_eq!(done1.status, RunStatus::Completed);

    // 3. Inspect permissions: live session grant recorded!
    let after_grant = client.get_session_permissions(&session.id).await.unwrap();
    assert_eq!(after_grant.session_grants.len(), 1);
    let grant_id = after_grant.session_grants[0].id.clone();

    // 4. Turn 2: identical bash call auto-allows WITHOUT triggering any approval prompt!
    let run2 = client
        .start_run(
            &session.id,
            StartRunRequest {
                input: Input::text("run turn 2"),
                max_steps: Some(4),
                options: None,
            },
            None,
        )
        .await
        .unwrap();
    let done2 = client
        .wait_run(&session.id, &run2.id, 10_000)
        .await
        .unwrap();
    assert_eq!(done2.status, RunStatus::Completed);

    // 5. Revoke the live session grant via `/permissions` control plane API.
    let revoked = client
        .revoke_session_grant(&session.id, &grant_id)
        .await
        .unwrap();
    assert_eq!(revoked.revoked_count, 1);

    let after_revoke = client.get_session_permissions(&session.id).await.unwrap();
    assert!(after_revoke.session_grants.is_empty());

    // 6. Turn 3: identical bash call MUST immediately trigger Ask again!
    let run3 = client
        .start_run(
            &session.id,
            StartRunRequest {
                input: Input::text("run turn 3"),
                max_steps: Some(4),
                options: None,
            },
            None,
        )
        .await
        .unwrap();
    let apr3 = wait_for_single_pending_approval(client, &session.id).await;
    assert_eq!(apr3.tool_name, "bash");
    client
        .reply_approval(
            &apr3.id,
            ApprovalReply {
                decision: ApprovalDecision::AllowOnce,
                reason: None,
            },
        )
        .await
        .unwrap();
    let done3 = client
        .wait_run(&session.id, &run3.id, 10_000)
        .await
        .unwrap();
    assert_eq!(done3.status, RunStatus::Completed);

    // 7. Hot-switch permission mode (ReadOnly succeeds and links sandbox_mode="read-only";
    //    FullAccess rejected by policy ceiling when allow_full_access is false).
    let switched = client
        .update_session_permissions(
            &session.id,
            UpdateSessionPermissionsRequest {
                mode: Some(PermissionMode::ReadOnly),
                ..UpdateSessionPermissionsRequest::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(switched.mode, PermissionMode::ReadOnly);
    assert_eq!(switched.sandbox_mode, SandboxMode::ReadOnly);

    let full_err = client
        .update_session_permissions(
            &session.id,
            UpdateSessionPermissionsRequest {
                mode: Some(PermissionMode::FullAccess),
                ..UpdateSessionPermissionsRequest::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        full_err.to_string().contains("ceiling") || full_err.to_string().contains("disallowed"),
        "expected policy ceiling rejection, got: {full_err}"
    );

    // 7b. Hot-switch back to Auto (links sandbox_mode="workspace-write") and update workspace trust.
    let back_to_auto = client
        .update_session_permissions(
            &session.id,
            UpdateSessionPermissionsRequest {
                mode: Some(PermissionMode::Auto),
                workspace_trust: Some(WorkspaceTrustAction::Trust),
            },
        )
        .await
        .unwrap();
    assert_eq!(back_to_auto.mode, PermissionMode::Auto);
    assert_eq!(back_to_auto.sandbox_mode, SandboxMode::WorkspaceWrite);
    assert_eq!(back_to_auto.workspace_trust, WorkspaceTrust::Trusted);
    assert!(back_to_auto.workspace_trust_known);

    // 8. Clear grants succeeds cleanly when empty.
    let cleared = client.clear_session_grants(&session.id).await.unwrap();
    assert_eq!(cleared.revoked_count, 0);
}

#[tokio::test]
async fn live_grant_revocation_and_permissions_api_over_local_and_http_clients() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("workspace");
    std::fs::create_dir_all(&ws).unwrap();

    // 1. LocalClient (embedded)
    let mut local_cfg = ServerConfig::new(&ws, dir.path().join("local-sessions"));
    local_cfg.workspace_config = Some(rpi_config::WorkspaceConfig::from_host_layers(
        Vec::new(),
        Some(rpi_config::WorkspaceStore::with_path(
            dir.path().join("local-workspaces.toml"),
        )),
        None,
    ));
    let local_core = Arc::new(
        ServerCore::new(
            local_cfg,
            scripted_three_turn_bash_registry("find . -maxdepth 0 -exec echo local-grant \\;"),
        )
        .unwrap(),
    );
    let local_client = Client::local(Arc::clone(&local_core));
    run_live_grant_revocation_flow(&local_client, &ws).await;
    local_core.shutdown().await.unwrap();

    // 2. HttpClient (live TCP server)
    let mut http_cfg = ServerConfig::new(&ws, dir.path().join("http-sessions"));
    http_cfg.workspace_config = Some(rpi_config::WorkspaceConfig::from_host_layers(
        Vec::new(),
        Some(rpi_config::WorkspaceStore::with_path(
            dir.path().join("http-workspaces.toml"),
        )),
        None,
    ));
    http_cfg.listen = ListenAddr::Tcp(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0));
    http_cfg.auth = AuthConfig {
        token: Some(AuthToken::new(PERM_TEST_TOKEN)),
        allowed_origins: Vec::new(),
    };
    let http_core = Arc::new(
        ServerCore::new(
            http_cfg,
            scripted_three_turn_bash_registry("find . -maxdepth 0 -exec echo http-grant \\;"),
        )
        .unwrap(),
    );
    let server = HttpServer::bind(Arc::clone(&http_core)).await.unwrap();
    let BoundAddr::Tcp(addr) = *server.local_addr() else {
        panic!("expected TCP bound address");
    };
    let (tx, rx) = oneshot::channel::<()>();
    let serve_task = tokio::spawn(async move {
        let _ = server
            .serve_with_shutdown(async move {
                let _ = rx.await;
            })
            .await;
    });

    let http_client = Client::http(
        Endpoint::parse(&format!("http://{addr}")).unwrap(),
        Some(PERM_TEST_TOKEN.into()),
    )
    .unwrap();
    run_live_grant_revocation_flow(&http_client, &ws).await;

    let _ = tx.send(());
    let _ = serve_task.await;
}
