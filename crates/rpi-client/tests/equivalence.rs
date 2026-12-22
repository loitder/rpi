//! Parameterized contract equivalence suite across Embedded (`LocalClient`), TCP (`HttpClient`),
//! and Unix Domain Socket (`HttpClient`), plus HTTP-specific auth and SSE reconnect tests.

use futures::StreamExt;
use rpi_ai::{
    ApiKind, Auth, BlockKind, Client as AiClient, ContentDelta, Model, ProviderOptions, Secret,
    StopReason, Usage as AiUsage,
    api::scripted::{ScriptStep, ScriptedAdapter},
    stream::AdapterEvent,
};
use rpi_client::{
    Client, ClientError, CloseMode, Endpoint, ExportSessionQuery, HttpClient, ListApprovalsQuery,
    ListItemsQuery, ListRunsQuery, ListSessionsQuery, PageQuery, RpiClient, TreeItems,
};
use rpi_protocol::{
    ApprovalDecision, ApprovalReply, CheckoutRequest, CompactSessionRequest, ContextNodeStatus,
    ContextTrigger, CreateSessionRequest, ErrorCode, ExpandSkillRequest, ExportFormat,
    ForkSessionRequest, GcOptions, Input, OpenSessionRequest, PermissionEffectDto,
    PermissionModeDto, PermissionsConfigDto, PolicyRuleDto, PruneReason, PruneSessionRequest,
    RepairTarget, ResyncReason, RunStatus, Sequence, ServerEvent, ServerEventPayload, SessionId,
    SessionStorage, StartRunRequest, Timestamp, UpdateSessionRequest,
};
use rpi_server::{
    AuthConfig, AuthToken, BoundAddr, HttpServer, ListenAddr, ModelProfile, ModelRegistry,
    ServerConfig, ServerCore,
};
use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::Path,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::oneshot,
};

const TEST_TOKEN: &str = "rpi-equivalence-test-token";

struct RunningServer {
    endpoint: Endpoint,
    core: Arc<ServerCore>,
    shutdown_tx: Option<oneshot::Sender<()>>,
    join: Option<tokio::task::JoinHandle<Result<(), rpi_server::ServerError>>>,
}

impl RunningServer {
    async fn start(config: ServerConfig, registry: ModelRegistry) -> Self {
        let core = Arc::new(ServerCore::new(config, registry).expect("valid server config"));
        let server = HttpServer::bind(Arc::clone(&core))
            .await
            .expect("bind test server");
        let endpoint = match server.local_addr() {
            BoundAddr::Tcp(addr) => Endpoint::parse(&format!("http://{addr}")).expect("tcp url"),
            BoundAddr::Unix(path) => Endpoint::unix(path.clone()).expect("unix endpoint"),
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
        Self {
            endpoint,
            core,
            shutdown_tx: Some(tx),
            join: Some(join),
        }
    }

    async fn stop(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(join) = self.join.take() {
            let _ = tokio::time::timeout(Duration::from_secs(5), join).await;
        }
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

fn usage_step(input: u64, output: u64) -> ScriptStep {
    ScriptStep::Event(AdapterEvent::Usage(AiUsage {
        input_tokens: Some(input),
        output_tokens: Some(output),
        cache_read_tokens: None,
        cache_write_tokens: None,
        reasoning_tokens: None,
    }))
}

fn make_scripted_profile(id: &str, scripts: Vec<Vec<ScriptStep>>, default: bool) -> ModelProfile {
    let adapter = ScriptedAdapter::new(ApiKind::OpenAiChat, scripts);
    let mut model = Model::new("offline", id, ApiKind::OpenAiChat);
    model.capabilities.tool_calling = true;
    model.capabilities.reasoning = true;
    model.context_window = Some(64_000);
    model.max_output_tokens = Some(4_096);
    let client = AiClient::builder()
        .provider(ProviderOptions::new(
            "offline",
            "http://localhost/v1",
            Auth::Bearer(Secret::new("never-leak-this-provider-key")),
        ))
        .model(model.clone())
        .adapter(adapter)
        .build()
        .expect("valid scripted client");
    let profile = ModelProfile::new(model, client);
    if default {
        profile.as_default()
    } else {
        profile
    }
}

fn build_contract_registry() -> ModelRegistry {
    let primary_scripts = vec![
        // Step 1: invoke bash tool (triggers approval under `ask` mode).
        vec![
            ScriptStep::Event(AdapterEvent::BlockStart {
                index: 0,
                kind: BlockKind::ToolCall,
            }),
            ScriptStep::Event(AdapterEvent::BlockDelta {
                index: 0,
                delta: ContentDelta::ToolCall {
                    id: "call_bash_1".into(),
                    name: "bash".into(),
                    arguments: r#"{"command":"cat big.txt"}"#.into(),
                },
            }),
            ScriptStep::Event(AdapterEvent::BlockEnd {
                index: 0,
                replay: None,
            }),
            usage_step(20, 10),
            ScriptStep::Event(AdapterEvent::Done {
                reason: StopReason::ToolUse,
            }),
        ],
        // Step 2: produce final text reply after tool result.
        vec![
            ScriptStep::Event(AdapterEvent::BlockStart {
                index: 0,
                kind: BlockKind::Text,
            }),
            ScriptStep::Event(AdapterEvent::BlockDelta {
                index: 0,
                delta: ContentDelta::Text("All steps completed!".into()),
            }),
            ScriptStep::Event(AdapterEvent::BlockEnd {
                index: 0,
                replay: None,
            }),
            usage_step(35, 12),
            ScriptStep::Event(AdapterEvent::Done {
                reason: StopReason::Stop,
            }),
        ],
    ];

    let secondary_scripts = vec![vec![
        ScriptStep::Event(AdapterEvent::BlockStart {
            index: 0,
            kind: BlockKind::Text,
        }),
        ScriptStep::Event(AdapterEvent::BlockDelta {
            index: 0,
            delta: ContentDelta::Text("Reply from model-b".into()),
        }),
        ScriptStep::Event(AdapterEvent::BlockEnd {
            index: 0,
            replay: None,
        }),
        usage_step(10, 6),
        ScriptStep::Event(AdapterEvent::Done {
            reason: StopReason::Stop,
        }),
    ]];

    ModelRegistry::new()
        .with_profile(make_scripted_profile("model-a", primary_scripts, true))
        .with_profile(make_scripted_profile("model-b", secondary_scripts, false))
}

fn setup_workspace_with_skill(workspace: &Path) {
    let skill_dir = workspace.join(".agents").join("skills").join("review");
    std::fs::create_dir_all(&skill_dir).expect("create skill dir");
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: review\ndescription: Review Rust code\n---\nCheck invariants carefully.\n",
    )
    .expect("write skill file");
    std::fs::write(
        workspace.join("big.txt"),
        "contract-ok-context-payload-line\n".repeat(30),
    )
    .expect("write big.txt fixture");
}

async fn next_event(stream: &mut rpi_client::ClientEventStream) -> ServerEvent {
    tokio::time::timeout(Duration::from_secs(5), stream.next())
        .await
        .expect("timed out waiting for SSE event")
        .expect("event stream ended unexpectedly")
        .expect("event stream yielded error")
}

/// Executes the full behavioral contract against any [`Client`] transport (Embedded, TCP, or Unix).
async fn run_contract_suite(client: Client, workspace: &Path, expected_local: bool) {
    assert_eq!(client.is_local(), expected_local);

    // 1. Discovery endpoints
    let health = client.health().await.expect("health");
    assert_eq!(health.status, "ok");

    let ready = client.ready().await.expect("ready");
    assert!(ready.ready);

    let info = client.info().await.expect("info");
    assert_eq!(info.name, "rpi-server");
    assert_eq!(info.protocol_version, "v1");

    let cfg = client.public_config().await.expect("public_config");
    assert_eq!(cfg.default_model_id.as_deref(), Some("model-a"));

    let models = client
        .list_models(PageQuery::new().with_limit(10))
        .await
        .expect("list_models");
    let model_ids: Vec<&str> = models.data.iter().map(|m| m.id.as_str()).collect();
    assert!(model_ids.contains(&"model-a"));
    assert!(model_ids.contains(&"model-b"));

    // 2. Multi-step + approval + SSE + Idempotency-Key + busy model switch rejection
    let session = client
        .create_session(CreateSessionRequest {
            cwd: Some(workspace.display().to_string()),
            title: Some("Equivalence Contract".into()),
            persistence: Some(SessionStorage::Persisted),
            permissions: Some(PermissionsConfigDto {
                mode: PermissionModeDto::Auto,
                rules: vec![PolicyRuleDto {
                    tool: vec!["bash".into()],
                    ..PolicyRuleDto::new("ask-bash", PermissionEffectDto::Ask)
                }],
            }),
            ..CreateSessionRequest::default()
        })
        .await
        .expect("create_session");
    assert!(session.loaded);
    assert_eq!(session.model.id, "model-a");

    let mut events = client
        .subscribe_session(&session.id, None)
        .await
        .expect("subscribe_session");
    let connected = next_event(&mut events).await;
    assert!(matches!(
        connected.payload,
        ServerEventPayload::StreamConnected { .. }
    ));

    let run_req = StartRunRequest {
        input: Input::text("Run bash check"),
        max_steps: Some(4),
        options: None,
    };
    let run = client
        .start_run(&session.id, run_req.clone(), Some("idem-contract-1"))
        .await
        .expect("start_run");

    // Idempotent replay with same key + same payload returns same run id.
    let replayed = client
        .start_run(&session.id, run_req, Some("idem-contract-1"))
        .await
        .expect("idempotent replay");
    assert_eq!(replayed.id, run.id);

    // Same key + different payload => 409 idempotency_conflict.
    let conflict_err = client
        .start_run(
            &session.id,
            StartRunRequest {
                input: Input::text("Different payload"),
                max_steps: Some(4),
                options: None,
            },
            Some("idem-contract-1"),
        )
        .await
        .expect_err("expected idempotency conflict");
    assert_eq!(
        conflict_err.known_code(),
        Some(ErrorCode::IdempotencyConflict)
    );

    // Wait for `approval.requested` on SSE stream.
    let approval_id = loop {
        let ev = next_event(&mut events).await;
        if let ServerEventPayload::ApprovalRequested { approval } = ev.payload {
            break approval.id;
        }
    };

    // Busy model switch must be rejected with `session_busy`.
    let busy_err = client
        .update_session(
            &session.id,
            UpdateSessionRequest {
                model_id: Some("model-b".into()),
                ..UpdateSessionRequest::default()
            },
        )
        .await
        .expect_err("expected session_busy while run active");
    assert!(busy_err.is_busy());
    assert_eq!(busy_err.api_code(), Some("session_busy"));

    // Verify flat approvals discovery & reply.
    let pending = client
        .list_approvals(ListApprovalsQuery::new().with_session_id(session.id.clone()))
        .await
        .expect("list_approvals");
    assert!(pending.data.iter().any(|a| a.id == approval_id));

    let fetched_approval = client
        .get_approval(&approval_id)
        .await
        .expect("get_approval");
    assert_eq!(fetched_approval.id, approval_id);

    client
        .reply_approval(
            &approval_id,
            ApprovalReply {
                decision: ApprovalDecision::AllowOnce,
                reason: Some("approved by contract test".into()),
            },
        )
        .await
        .expect("reply_approval");

    let mut saw_resolved = false;
    let mut saw_step_completed = false;
    let mut saw_run_completed = false;
    while !saw_run_completed {
        let ev = next_event(&mut events).await;
        match ev.payload {
            ServerEventPayload::ApprovalResolved { .. } => saw_resolved = true,
            ServerEventPayload::StepCompleted { .. } => saw_step_completed = true,
            ServerEventPayload::RunCompleted { .. } => saw_run_completed = true,
            _ => {}
        }
    }
    assert!(saw_resolved);
    assert!(saw_step_completed);

    let settled = client
        .wait_run(&session.id, &run.id, 5_000)
        .await
        .expect("wait_run");
    assert_eq!(settled.status, RunStatus::Completed);
    assert_eq!(settled.output_text.as_deref(), Some("All steps completed!"));

    let items_page = client
        .list_items(&session.id, ListItemsQuery::new())
        .await
        .expect("list_items");
    assert!(items_page.data.len() >= 3);

    let steps_page = client
        .list_steps(&session.id, &run.id, PageQuery::new())
        .await
        .expect("list_steps");
    assert_eq!(steps_page.data.len(), 2);

    let runs_page = client
        .list_runs(&session.id, ListRunsQuery::new())
        .await
        .expect("list_runs");
    assert_eq!(runs_page.data.len(), 1);
    assert_eq!(runs_page.data[0].id, run.id);

    // 3. Control-plane additions: expand_skill, idle model switch, fork, tree, checkout, compact
    let resources = client
        .session_resources(&session.id)
        .await
        .expect("session_resources");
    assert!(resources.skills.iter().any(|s| s.name == "review"));

    let expanded = client
        .expand_skill(
            &session.id,
            "review",
            ExpandSkillRequest {
                arguments: Some("src/lib.rs".into()),
            },
        )
        .await
        .expect("expand_skill");
    assert_eq!(expanded.name, "review");
    assert!(
        expanded
            .expanded_text
            .contains("Check invariants carefully.")
    );
    assert!(expanded.expanded_text.contains("src/lib.rs"));

    let missing_skill = client
        .expand_skill(
            &session.id,
            "nonexistent-skill",
            ExpandSkillRequest::default(),
        )
        .await
        .expect_err("expected skill_not_found");
    assert_eq!(missing_skill.api_code(), Some("skill_not_found"));
    assert_eq!(missing_skill.known_code(), Some(ErrorCode::SkillNotFound));
    assert!(missing_skill.is_not_found());

    // Idle model switch succeeds and updates session model.
    let updated = client
        .update_session(
            &session.id,
            UpdateSessionRequest {
                model_id: Some("model-b".into()),
                ..UpdateSessionRequest::default()
            },
        )
        .await
        .expect("idle model switch");
    assert_eq!(updated.model.id, "model-b");

    // Tree omit vs include items.
    let tree_omit = client
        .session_tree(&session.id, TreeItems::Omit)
        .await
        .expect("session_tree omit");
    assert!(!tree_omit.nodes.is_empty());
    assert!(tree_omit.nodes.iter().all(|n| n.items.is_empty()));

    let tree_include = client
        .session_tree(&session.id, TreeItems::Include)
        .await
        .expect("session_tree include");
    assert_eq!(tree_include.nodes.len(), tree_omit.nodes.len());
    assert!(
        tree_include.nodes.iter().all(|n| {
            n.node_kind == rpi_protocol::TreeNodeKind::ToolResult || !n.items.is_empty()
        })
    );
    assert!(tree_include.nodes.iter().any(|n| !n.items.is_empty()));

    // Fork session.
    let forked = client
        .fork_session(
            &session.id,
            ForkSessionRequest {
                from_item_id: None,
                title: Some("Forked Child".into()),
                metadata: Some(BTreeMap::from([("origin".into(), "contract".into())])),
            },
        )
        .await
        .expect("fork_session");
    assert_ne!(forked.id, session.id);
    assert!(!forked.loaded);

    let sessions = client
        .list_sessions(ListSessionsQuery::new())
        .await
        .expect("list_sessions");
    assert!(sessions.data.iter().any(|s| s.id == session.id));
    assert!(sessions.data.iter().any(|s| s.id == forked.id));

    // Prefix resolution, export, gc (dry-run), and repair equivalence.
    let unique_prefix = &session.id.as_str()[..session.id.as_str().len().saturating_sub(1)];
    let resolved = client
        .resolve_session_prefix(unique_prefix)
        .await
        .expect("resolve_session_prefix");
    assert_eq!(resolved.session_id, session.id);

    let ambig_err = client
        .resolve_session_prefix("ses_")
        .await
        .expect_err("common prefix must be ambiguous");
    assert_eq!(ambig_err.known_code(), Some(ErrorCode::AmbiguousPrefix));

    let exported = client
        .export_session(
            &session.id,
            ExportSessionQuery {
                format: ExportFormat::Markdown,
                redact: true,
            },
        )
        .await
        .expect("export_session");
    assert_eq!(exported.session_id, session.id);
    assert!(exported.content.contains("Equivalence Contract"));

    let gc_dry = client
        .gc_sessions(GcOptions {
            dry_run: true,
            ..GcOptions::default()
        })
        .await
        .expect("gc_sessions");
    assert!(gc_dry.dry_run);

    let repair_fork = client
        .repair_sessions(RepairTarget::One {
            session_id: forked.id.clone(),
        })
        .await
        .expect("repair_sessions");
    assert_eq!(repair_fork.scanned, 1);

    // Context observability (`get_session_context`) & cache-aware pruning (`prune_session` + `context.pruned` event)
    let ctx_before_prune = client
        .get_session_context(&session.id)
        .await
        .expect("get_session_context loaded");
    assert!(ctx_before_prune.loaded);
    assert_eq!(ctx_before_prune.session_id, session.id);
    assert_eq!(ctx_before_prune.model_id, "offline/model-b");
    assert!(
        ctx_before_prune
            .nodes
            .iter()
            .any(|n| n.tool_name.as_deref() == Some("bash") && n.status == ContextNodeStatus::Full)
    );

    let pruned = client
        .prune_session(
            &session.id,
            PruneSessionRequest {
                protect_recent_tokens: Some(0),
            },
        )
        .await
        .expect("prune_session");
    assert_eq!(pruned.pruned_count, 1);
    assert!(pruned.saved_tokens > 0);

    loop {
        let ev = next_event(&mut events).await;
        if let ServerEventPayload::ContextPruned {
            trigger,
            pruned_count,
            saved_tokens,
            ..
        } = ev.payload
        {
            assert_eq!(trigger, ContextTrigger::Manual);
            assert_eq!(pruned_count, 1);
            assert_eq!(saved_tokens, pruned.saved_tokens);
            break;
        }
    }

    let ctx_after_prune = client
        .get_session_context(&session.id)
        .await
        .expect("get_session_context after prune");
    assert!(
        ctx_after_prune
            .nodes
            .iter()
            .any(|n| n.tool_name.as_deref() == Some("bash")
                && n.status == ContextNodeStatus::Pruned
                && n.prune_reason == Some(PruneReason::Manual))
    );

    // Compact session.
    let first_item_id = items_page.data[0].id().clone();
    let last_item_id = items_page.data.last().expect("last item").id().clone();
    let compacted = client
        .compact_session(
            &session.id,
            CompactSessionRequest {
                summary: Some("Compacted summary".into()),
                retained_from_item_id: Some(last_item_id),
                instructions: None,
            },
        )
        .await
        .expect("compact_session");
    assert!(compacted.record_seq > Sequence::ZERO);

    // Checkout to an earlier item.
    let checkout = client
        .checkout_session(
            &session.id,
            CheckoutRequest {
                item_id: Some(first_item_id.clone()),
            },
        )
        .await
        .expect("checkout_session");
    assert_eq!(checkout.head_item_id, Some(first_item_id));

    // 4. Lifecycle & read-only isolation: close -> get_session (loaded: false) -> offline get_session_context -> open_session (loaded: true)
    let ctx_live_at_head = client
        .get_session_context(&session.id)
        .await
        .expect("get_session_context before close");
    assert!(ctx_live_at_head.loaded);

    drop(events);
    let closed = client
        .close_session(&session.id, CloseMode::Graceful)
        .await
        .expect("close_session");
    assert!(closed.closed);

    let unloaded = client
        .get_session(&session.id)
        .await
        .expect("get_session after close");
    assert!(!unloaded.loaded);

    // Offline `get_session_context` works lock-free without loading `SessionOwner` and matches live view.
    let ctx_offline = client
        .get_session_context(&session.id)
        .await
        .expect("offline get_session_context");
    assert!(!ctx_offline.loaded);
    assert_eq!(ctx_offline.record_seq, ctx_live_at_head.record_seq);
    assert_eq!(ctx_offline.model_id, ctx_live_at_head.model_id);
    assert_eq!(ctx_offline.prefix_hash, ctx_live_at_head.prefix_hash);
    assert_eq!(ctx_offline.budget, ctx_live_at_head.budget);
    assert_eq!(ctx_offline.breakdown, ctx_live_at_head.breakdown);
    assert_eq!(ctx_offline.nodes, ctx_live_at_head.nodes);

    let still_unloaded = client
        .get_session(&session.id)
        .await
        .expect("get_session after offline context");
    assert!(
        !still_unloaded.loaded,
        "offline get_session_context must not load the session"
    );

    // Offline metadata PATCH works on unloaded persisted sessions (rename + archive + unarchive).
    let renamed_offline = client
        .update_session(
            &session.id,
            UpdateSessionRequest {
                title: Some("Offline Renamed".into()),
                archived: Some(true),
                ..Default::default()
            },
        )
        .await
        .expect("offline update_session");
    assert!(!renamed_offline.loaded);
    assert_eq!(renamed_offline.title.as_deref(), Some("Offline Renamed"));
    assert!(renamed_offline.archived_at.is_some());

    let unarchived_offline = client
        .update_session(
            &session.id,
            UpdateSessionRequest {
                archived: Some(false),
                ..Default::default()
            },
        )
        .await
        .expect("offline unarchive");
    assert!(unarchived_offline.archived_at.is_none());

    let reopened = client
        .open_session(&session.id, OpenSessionRequest::default())
        .await
        .expect("open_session");
    assert!(reopened.session.loaded);
    assert_eq!(reopened.session.title.as_deref(), Some("Offline Renamed"));

    // Delete both unloaded (forked) and loaded (session) sessions.
    let deleted_fork = client
        .delete_session(&forked.id, CloseMode::Graceful)
        .await
        .expect("delete unloaded forked session");
    assert!(deleted_fork.deleted);
    assert_eq!(deleted_fork.id, forked.id);

    let deleted_live = client
        .delete_session(&session.id, CloseMode::Graceful)
        .await
        .expect("delete loaded session");
    assert!(deleted_live.deleted);
    assert_eq!(deleted_live.id, session.id);

    let err = client.get_session(&session.id).await.unwrap_err();
    assert_eq!(err.known_code(), Some(ErrorCode::SessionNotFound));
}

#[cfg(feature = "embedded")]
#[tokio::test]
async fn contract_equivalence_embedded_local_client() {
    let tmp = tempfile::tempdir().expect("tempdir");
    setup_workspace_with_skill(tmp.path());

    let cfg = ServerConfig::new(tmp.path(), tmp.path().join("sessions"));
    let core = Arc::new(ServerCore::new(cfg, build_contract_registry()).expect("server core"));
    let client = Client::local(Arc::clone(&core));

    run_contract_suite(client, tmp.path(), true).await;
    core.shutdown().await.expect("shutdown core");
}

#[tokio::test]
async fn contract_equivalence_tcp_http_client() {
    let tmp = tempfile::tempdir().expect("tempdir");
    setup_workspace_with_skill(tmp.path());

    let mut cfg = ServerConfig::new(tmp.path(), tmp.path().join("sessions"));
    cfg.listen = ListenAddr::Tcp(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0));
    cfg.auth = AuthConfig {
        token: Some(AuthToken::new(TEST_TOKEN)),
        ..AuthConfig::default()
    };

    let server = RunningServer::start(cfg, build_contract_registry()).await;
    let client =
        Client::http(server.endpoint.clone(), Some(TEST_TOKEN.into())).expect("tcp client");

    run_contract_suite(client, tmp.path(), false).await;
    server.stop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn contract_equivalence_unix_socket_http_client() {
    let tmp = tempfile::tempdir().expect("tempdir");
    setup_workspace_with_skill(tmp.path());

    let sock_path = tmp.path().join("rpi-contract.sock");
    let mut cfg = ServerConfig::new(tmp.path(), tmp.path().join("sessions"));
    cfg.listen = ListenAddr::Unix(sock_path);
    cfg.auth = AuthConfig {
        token: Some(AuthToken::new(TEST_TOKEN)),
        ..AuthConfig::default()
    };

    let server = RunningServer::start(cfg, build_contract_registry()).await;
    let client =
        Client::http(server.endpoint.clone(), Some(TEST_TOKEN.into())).expect("unix client");

    run_contract_suite(client, tmp.path(), false).await;
    server.stop().await;
}

#[tokio::test]
async fn http_auth_rejects_missing_and_invalid_tokens() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let mut cfg = ServerConfig::new(tmp.path(), tmp.path().join("sessions"));
    cfg.listen = ListenAddr::Tcp(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0));
    cfg.auth = AuthConfig {
        token: Some(AuthToken::new(TEST_TOKEN)),
        ..AuthConfig::default()
    };

    let server = RunningServer::start(cfg, build_contract_registry()).await;

    let wrong = Client::http(server.endpoint.clone(), Some("wrong-token".into())).expect("client");
    let err = wrong.info().await.expect_err("expected 401 invalid_token");
    assert_eq!(err.known_code(), Some(ErrorCode::InvalidToken));
    assert_eq!(err.api_code(), Some("invalid_token"));
    assert!(err.is_unauthenticated());

    let missing = Client::http(server.endpoint.clone(), None).expect("client");
    let err = missing
        .info()
        .await
        .expect_err("expected 401 unauthenticated");
    assert_eq!(err.known_code(), Some(ErrorCode::Unauthenticated));
    assert!(err.is_unauthenticated());

    server.stop().await;
}

#[tokio::test]
async fn http_sse_reconnects_with_last_event_id_and_passes_through_resync_required() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let session_id = SessionId::from_suffix("sse_reconnect").expect("valid id");
    let sid_server = session_id.clone();

    let server_task = tokio::spawn(async move {
        // Connection 1: send one frame with `id: evt_1` and drop TCP stream abruptly.
        let (mut sock1, _) = listener.accept().await.expect("accept 1");
        let mut req1 = vec![0u8; 2048];
        let n1 = sock1.read(&mut req1).await.expect("read req 1");
        let req1_str = String::from_utf8_lossy(&req1[..n1]);
        assert!(req1_str.contains("GET /v1/sessions/ses_sse_reconnect/events"));

        let ev1 = ServerEvent {
            event_id: "evt_1".into(),
            timestamp: Timestamp::now_utc(),
            session_id: sid_server.clone(),
            event_seq: Sequence::new(1),
            record_seq: Sequence::new(1),
            payload: ServerEventPayload::StreamResyncRequired {
                reason: ResyncReason::Lagged,
                current_event_seq: Sequence::new(1),
                current_record_seq: Sequence::new(1),
            },
        };
        let ev1_json = serde_json::to_string(&ev1).expect("serialize ev1");
        let resp1 = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n\
             : keepalive\r\nevent: stream.resync_required\r\nid: evt_1\r\ndata: {ev1_json}\r\n\r\n"
        );
        sock1.write_all(resp1.as_bytes()).await.expect("write 1");
        drop(sock1);

        // Connection 2: assert `Last-Event-ID: evt_1` header is sent, then emit resync + session.closed.
        let (mut sock2, _) = listener.accept().await.expect("accept 2");
        let mut req2 = vec![0u8; 2048];
        let n2 = sock2.read(&mut req2).await.expect("read req 2");
        let req2_str = String::from_utf8_lossy(&req2[..n2]).to_ascii_lowercase();
        assert!(
            req2_str.contains("last-event-id: evt_1"),
            "expected Last-Event-ID header on reconnect, got:\n{req2_str}"
        );

        let ev2 = ServerEvent {
            event_id: "evt_2".into(),
            timestamp: Timestamp::now_utc(),
            session_id: sid_server.clone(),
            event_seq: Sequence::new(2),
            record_seq: Sequence::new(2),
            payload: ServerEventPayload::StreamResyncRequired {
                reason: ResyncReason::CursorExpired,
                current_event_seq: Sequence::new(2),
                current_record_seq: Sequence::new(2),
            },
        };
        let ev3 = ServerEvent {
            event_id: "evt_3".into(),
            timestamp: Timestamp::now_utc(),
            session_id: sid_server,
            event_seq: Sequence::new(3),
            record_seq: Sequence::new(3),
            payload: ServerEventPayload::SessionClosed {
                reason: rpi_protocol::SessionCloseReason::ClientClosed,
            },
        };
        let ev2_json = serde_json::to_string(&ev2).expect("serialize ev2");
        let ev3_json = serde_json::to_string(&ev3).expect("serialize ev3");
        let resp2 = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n\
             event: stream.resync_required\r\nid: evt_2\r\ndata: {ev2_json}\r\n\r\n\
             event: session.closed\r\nid: evt_3\r\ndata: {ev3_json}\r\n\r\n"
        );
        sock2.write_all(resp2.as_bytes()).await.expect("write 2");
        drop(sock2);
    });

    let http = HttpClient::connect(format!("http://{addr}"), None).expect("http client");
    let mut stream = http
        .subscribe_session(&session_id, None)
        .await
        .expect("subscribe");

    let first = next_event(&mut stream).await;
    assert_eq!(first.event_id, "evt_1");
    assert!(matches!(
        first.payload,
        ServerEventPayload::StreamResyncRequired {
            reason: ResyncReason::Lagged,
            ..
        }
    ));

    let second = next_event(&mut stream).await;
    assert_eq!(second.event_id, "evt_2");
    assert!(matches!(
        second.payload,
        ServerEventPayload::StreamResyncRequired {
            reason: ResyncReason::CursorExpired,
            ..
        }
    ));

    let third = next_event(&mut stream).await;
    assert_eq!(third.event_id, "evt_3");
    assert!(matches!(
        third.payload,
        ServerEventPayload::SessionClosed { .. }
    ));

    // After `session.closed`, stream terminates cleanly without reconnecting.
    let end = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .expect("stream termination timeout");
    assert!(end.is_none());

    server_task.await.expect("mock server task");
}

#[tokio::test]
async fn http_sse_stale_last_event_id_receives_resync_required_from_real_server() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let mut cfg = ServerConfig::new(tmp.path(), tmp.path().join("sessions"));
    cfg.listen = ListenAddr::Tcp(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0));
    let server = RunningServer::start(cfg, build_contract_registry()).await;

    let client = Client::http(server.endpoint.clone(), None).expect("client");
    let session = client
        .create_session(CreateSessionRequest::default())
        .await
        .expect("create_session");

    let mut stream = client
        .subscribe_session(&session.id, Some("evt_srv_expired_999"))
        .await
        .expect("subscribe_session");

    let connected = next_event(&mut stream).await;
    assert!(matches!(
        connected.payload,
        ServerEventPayload::StreamConnected { .. }
    ));

    let resync = next_event(&mut stream).await;
    assert!(matches!(
        resync.payload,
        ServerEventPayload::StreamResyncRequired {
            reason: ResyncReason::CursorExpired,
            ..
        }
    ));

    drop(stream);
    let _ = server.core.shutdown().await;
    server.stop().await;
}

#[test]
fn invalid_endpoint_returns_structured_error() {
    assert!(matches!(
        Client::connect("not-a-valid-endpoint", None),
        Err(ClientError::InvalidEndpoint(_))
    ));
}
