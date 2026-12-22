//! M4 & M5 end-to-end HTTP REST, SSE, Unix Domain Socket, security, and OpenAPI 3.1 contract tests.
//!
//! Uses local in-process `ScriptedAdapter` fixtures with zero external network calls or real API keys.

use futures::StreamExt;
use rpi_ai::{
    ApiKind, Auth, BlockKind, Client, ContentDelta, Model, ProviderOptions, Secret, StopReason,
    Usage as AiUsage,
    api::scripted::{ScriptStep, ScriptedAdapter},
    stream::AdapterEvent,
};
use rpi_policy::{PolicyDecision, RuleConfig, StringOrVec};
use rpi_protocol::{
    ApiErrorEnvelope, ApprovalDecision, ApprovalReply, ApprovalRequest, ApprovalStatus,
    CloseSessionRequest, CloseSessionResponse, CreateSessionRequest, EnqueueInputRequest,
    ForkSessionRequest, HealthResponse, Input, InputDelivery, Item, ItemDelta, ItemStatus,
    ListPage, ModelInfo, OpenSessionRequest, OpenSessionResponse, PermissionEffectDto,
    PermissionModeDto, PermissionsConfigDto, PolicyRuleDto, PublicConfig, ResyncReason, Run,
    RunStatus, ServerEvent, ServerEventPayload, ServerInfo, Session, SessionStatus,
    SessionTreeView, StartRunRequest, StepSummary,
};
use rpi_server::{
    AuthConfig, AuthToken, BoundAddr, HttpServer, IdleUnloadConfig, ListenAddr, ModelProfile,
    ModelRegistry, PolicyCeiling, ServerConfig, ServerCore, StartupError,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::Path,
    sync::Arc,
    time::Duration,
};
use tokio::sync::{Notify, oneshot};

// =============================================================================
// Shared Test Harness Helpers
// =============================================================================

struct RunningServer {
    base_url: String,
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
        let base_url = match server.local_addr() {
            BoundAddr::Tcp(addr) => format!("http://{addr}"),
            BoundAddr::Unix(path) => format!("unix://{}", path.display()),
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
            base_url,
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

fn scripted_registry(scripts: Vec<Vec<ScriptStep>>) -> ModelRegistry {
    let adapter = ScriptedAdapter::new(ApiKind::OpenAiChat, scripts);
    let mut model = Model::new("offline", "test-model", ApiKind::OpenAiChat);
    model.capabilities.tool_calling = true;
    model.capabilities.reasoning = true;
    model.capabilities.image_input = true;
    model.context_window = Some(64_000);
    model.max_output_tokens = Some(4_096);
    let client = Client::builder()
        .provider(ProviderOptions::new(
            "offline",
            "http://localhost/v1",
            Auth::Bearer(Secret::new("super-secret-model-api-key-never-leak")),
        ))
        .model(model.clone())
        .adapter(adapter)
        .build()
        .expect("valid scripted client");
    ModelRegistry::new().with_profile(ModelProfile::new(model, client).as_default())
}

fn loopback_config(cwd: &Path, session_dir: &Path) -> ServerConfig {
    let mut cfg = ServerConfig::new(cwd, session_dir);
    cfg.listen = ListenAddr::Tcp(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0));
    cfg
}

fn usage_step(input: u64, output: u64, reasoning: Option<u64>) -> ScriptStep {
    ScriptStep::Event(AdapterEvent::Usage(AiUsage {
        input_tokens: Some(input),
        output_tokens: Some(output),
        cache_read_tokens: None,
        cache_write_tokens: None,
        reasoning_tokens: reasoning,
    }))
}

fn text_only_script(chunks: &[&str], in_tok: u64, out_tok: u64) -> Vec<ScriptStep> {
    let mut steps = vec![ScriptStep::Event(AdapterEvent::BlockStart {
        index: 0,
        kind: BlockKind::Text,
    })];
    for chunk in chunks {
        steps.push(ScriptStep::Event(AdapterEvent::BlockDelta {
            index: 0,
            delta: ContentDelta::Text((*chunk).into()),
        }));
    }
    steps.push(ScriptStep::Event(AdapterEvent::BlockEnd {
        index: 0,
        replay: None,
    }));
    steps.push(usage_step(in_tok, out_tok, None));
    steps.push(ScriptStep::Event(AdapterEvent::Done {
        reason: StopReason::Stop,
    }));
    steps
}

struct SseFrame {
    event: String,
    id: String,
    data: ServerEvent,
}

struct SseReader {
    stream:
        std::pin::Pin<Box<dyn futures::Stream<Item = Result<bytes::Bytes, reqwest::Error>> + Send>>,
    buf: String,
}

impl SseReader {
    fn new(resp: reqwest::Response) -> Self {
        Self {
            stream: Box::pin(resp.bytes_stream()),
            buf: String::new(),
        }
    }

    async fn next_frame(&mut self) -> Option<SseFrame> {
        loop {
            while let Some(pos) = self.buf.find("\n\n") {
                let raw_block = self.buf[..pos].replace('\r', "");
                self.buf.drain(..pos + 2);
                if raw_block.trim().is_empty() {
                    continue;
                }
                let mut event_name = String::new();
                let mut event_id = String::new();
                let mut data_lines = Vec::new();
                for line in raw_block.lines() {
                    if line.starts_with(':') {
                        continue;
                    }
                    if let Some(rest) = line.strip_prefix("event:") {
                        event_name = rest.trim().to_owned();
                    } else if let Some(rest) = line.strip_prefix("id:") {
                        event_id = rest.trim().to_owned();
                    } else if let Some(rest) = line.strip_prefix("data:") {
                        data_lines.push(rest.trim_start().to_owned());
                    }
                }
                if data_lines.is_empty() {
                    continue;
                }
                let joined = data_lines.join("\n");
                let parsed: ServerEvent = serde_json::from_str(&joined)
                    .unwrap_or_else(|e| panic!("invalid SSE ServerEvent JSON: {e}: {joined}"));
                return Some(SseFrame {
                    event: event_name,
                    id: event_id,
                    data: parsed,
                });
            }
            let chunk = self.stream.next().await?.ok()?;
            self.buf.push_str(&String::from_utf8_lossy(&chunk));
        }
    }

    async fn next_frame_timeout(&mut self, timeout: Duration) -> SseFrame {
        tokio::time::timeout(timeout, self.next_frame())
            .await
            .expect("timed out waiting for SSE frame")
            .expect("SSE stream ended unexpectedly")
    }
}

// =============================================================================
// Scenario 1: Complete Multi-Step + Reasoning + Approval Loop over HTTP + SSE
// =============================================================================

#[tokio::test]
async fn scenario_1_multistep_reasoning_and_approval_loop_over_http_and_sse() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().join("ws");
    let sessions = tmp.path().join("sessions");
    std::fs::create_dir_all(&workspace).unwrap();

    // Step 1: reasoning + commentary + write tool call (requires approval under default Ask mode)
    let step1 = vec![
        ScriptStep::Event(AdapterEvent::BlockStart {
            index: 0,
            kind: BlockKind::Thinking,
        }),
        ScriptStep::Event(AdapterEvent::BlockDelta {
            index: 0,
            delta: ContentDelta::Thinking("Planning file creation...".into()),
        }),
        ScriptStep::Event(AdapterEvent::BlockEnd {
            index: 0,
            replay: None,
        }),
        ScriptStep::Event(AdapterEvent::BlockStart {
            index: 1,
            kind: BlockKind::Text,
        }),
        ScriptStep::Event(AdapterEvent::BlockDelta {
            index: 1,
            delta: ContentDelta::Text("I will create hello.txt.".into()),
        }),
        ScriptStep::Event(AdapterEvent::BlockEnd {
            index: 1,
            replay: None,
        }),
        ScriptStep::Event(AdapterEvent::BlockStart {
            index: 2,
            kind: BlockKind::ToolCall,
        }),
        ScriptStep::Event(AdapterEvent::BlockDelta {
            index: 2,
            delta: ContentDelta::ToolCall {
                id: "call_write_1".into(),
                name: "write".into(),
                arguments: json!({ "path": "hello.txt", "content": "hello from rpi-server" })
                    .to_string(),
            },
        }),
        ScriptStep::Event(AdapterEvent::BlockEnd {
            index: 2,
            replay: None,
        }),
        usage_step(100, 40, Some(15)),
        ScriptStep::Event(AdapterEvent::Done {
            reason: StopReason::ToolUse,
        }),
    ];
    // Step 2: final answer after tool succeeds
    let step2 = text_only_script(&["Created ", "hello.txt!"], 120, 25);

    let server = RunningServer::start(
        loopback_config(&workspace, &sessions),
        scripted_registry(vec![step1, step2]),
    )
    .await;
    let http = reqwest::Client::new();

    // 1. POST /v1/sessions
    let create_resp = http
        .post(format!("{}/v1/sessions", server.base_url))
        .json(&CreateSessionRequest {
            title: Some("Multi-step test".into()),
            permissions: Some(PermissionsConfigDto {
                mode: PermissionModeDto::Auto,
                rules: vec![PolicyRuleDto {
                    tool: vec!["write".into()],
                    ..PolicyRuleDto::new("ask-write", PermissionEffectDto::Ask)
                }],
            }),
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(create_resp.status(), 201);
    assert!(create_resp.headers().contains_key("x-request-id"));
    let session: Session = create_resp.json().await.unwrap();
    assert!(session.loaded);
    assert_eq!(session.status, SessionStatus::Idle);
    let sid = session.id.clone();

    // 2. Open SSE stream and verify first frame is stream.connected
    let sse_resp = http
        .get(format!("{}/v1/sessions/{sid}/events", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), 200);
    let mut sse = SseReader::new(sse_resp);
    let first = sse.next_frame_timeout(Duration::from_secs(3)).await;
    assert_eq!(first.event, "stream.connected");
    assert!(!first.id.is_empty());
    match first.data.payload {
        ServerEventPayload::StreamConnected {
            session: snap,
            pending_approvals,
            ..
        } => {
            assert_eq!(snap.id, sid);
            assert!(pending_approvals.is_empty());
        }
        other => panic!("expected stream.connected, got {other:?}"),
    }

    // 3. POST /v1/sessions/{sid}/runs
    let run_resp = http
        .post(format!("{}/v1/sessions/{sid}/runs", server.base_url))
        .json(&StartRunRequest {
            input: Input::text("Create hello.txt"),
            max_steps: Some(8),
            options: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(run_resp.status(), 201);
    let started_run: Run = run_resp.json().await.unwrap();
    let run_id = started_run.id.clone();

    // 4. Consume SSE events until approval.requested
    let mut saw_step1_started = false;
    let mut saw_reasoning_delta = false;
    let mut saw_text_delta = false;
    let mut saw_requires_action = false;
    let mut approval_id = None;

    for _ in 0..40 {
        let frame = sse.next_frame_timeout(Duration::from_secs(5)).await;
        assert_eq!(frame.event, frame.data.event_type());
        assert_eq!(frame.id, frame.data.event_id);
        match frame.data.payload {
            ServerEventPayload::StepStarted { step_index: 1, .. } => saw_step1_started = true,
            ServerEventPayload::ItemDelta {
                delta: ItemDelta::ReasoningDelta { text },
                ..
            } if text.contains("Planning") => saw_reasoning_delta = true,
            ServerEventPayload::ItemDelta {
                delta: ItemDelta::TextDelta { text },
                ..
            } if text.contains("hello.txt") => saw_text_delta = true,
            ServerEventPayload::RunRequiresAction { run } => {
                assert_eq!(run.status, RunStatus::RequiresAction);
                saw_requires_action = true;
            }
            ServerEventPayload::ApprovalRequested { approval } => {
                assert_eq!(approval.tool_name, "write");
                assert_eq!(approval.status, ApprovalStatus::Pending);
                approval_id = Some(approval.id);
                break;
            }
            _ => {}
        }
    }
    assert!(saw_step1_started, "missing step.started(1)");
    assert!(saw_reasoning_delta, "missing reasoning_delta");
    assert!(saw_text_delta, "missing text_delta");
    assert!(saw_requires_action, "missing run.requires_action");
    let apr_id = approval_id.expect("missing approval.requested");

    // 5. Verify flat GET /v1/approvals and GET /v1/approvals/{id}
    let list_apr: ListPage<ApprovalRequest> = http
        .get(format!("{}/v1/approvals?sessionId={sid}", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list_apr.data.len(), 1);
    assert_eq!(list_apr.data[0].id, apr_id);

    let fetched_apr: ApprovalRequest = http
        .get(format!("{}/v1/approvals/{apr_id}", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(fetched_apr.id, apr_id);

    // 6. Reply allow_once via flat POST /v1/approvals/{id}/reply
    let reply_resp = http
        .post(format!("{}/v1/approvals/{apr_id}/reply", server.base_url))
        .json(&ApprovalReply {
            decision: ApprovalDecision::AllowOnce,
            reason: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(reply_resp.status(), 200);
    let resolved_apr: ApprovalRequest = reply_resp.json().await.unwrap();
    assert_eq!(resolved_apr.status, ApprovalStatus::Allowed);

    // 7. Consume remaining SSE events until run.completed
    let mut saw_approval_resolved = false;
    let mut saw_step1_completed = false;
    let mut saw_step2_started = false;
    let mut completed_run = None;

    for _ in 0..50 {
        let frame = sse.next_frame_timeout(Duration::from_secs(5)).await;
        match frame.data.payload {
            ServerEventPayload::ApprovalResolved { approval } if approval.id == apr_id => {
                assert_eq!(approval.status, ApprovalStatus::Allowed);
                saw_approval_resolved = true;
            }
            ServerEventPayload::StepCompleted { step } if step.step_index == 1 => {
                assert_eq!(step.usage.input_tokens, Some(100));
                assert_eq!(step.usage.output_tokens, Some(40));
                saw_step1_completed = true;
            }
            ServerEventPayload::StepStarted { step_index: 2, .. } => saw_step2_started = true,
            ServerEventPayload::RunCompleted { run } if run.id == run_id => {
                completed_run = Some(*run);
                break;
            }
            _ => {}
        }
    }
    assert!(saw_approval_resolved, "missing approval.resolved");
    assert!(saw_step1_completed, "missing step.completed(1)");
    assert!(saw_step2_started, "missing step.started(2)");
    let final_run = completed_run.expect("missing run.completed");
    assert_eq!(final_run.status, RunStatus::Completed);
    assert_eq!(final_run.step_count, 2);
    assert_eq!(final_run.output_text.as_deref(), Some("Created hello.txt!"));
    assert_eq!(final_run.usage.input_tokens, Some(220));
    assert_eq!(final_run.usage.output_tokens, Some(65));

    // Verify tool actually wrote the workspace file.
    assert_eq!(
        std::fs::read_to_string(workspace.join("hello.txt")).unwrap(),
        "hello from rpi-server"
    );

    // 8. Verify GET /steps pagination (session-level & runId-filtered)
    let steps_p1: ListPage<StepSummary> = http
        .get(format!(
            "{}/v1/sessions/{sid}/steps?runId={run_id}&limit=1",
            server.base_url
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(steps_p1.data.len(), 1);
    assert_eq!(steps_p1.data[0].step_index, 1);
    assert!(steps_p1.has_more);
    let cursor = steps_p1.next_cursor.expect("expected nextCursor for steps");

    let steps_p2: ListPage<StepSummary> = http
        .get(format!(
            "{}/v1/sessions/{sid}/steps?runId={run_id}&limit=1&cursor={cursor}",
            server.base_url
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(steps_p2.data.len(), 1);
    assert_eq!(steps_p2.data[0].step_index, 2);
    assert!(!steps_p2.has_more);

    // 9. Verify GET /items pagination covers user, reasoning, commentary, tool_call, and final
    let mut all_items = Vec::new();
    let mut item_cursor: Option<String> = None;
    loop {
        let url = match &item_cursor {
            Some(c) => format!(
                "{}/v1/sessions/{sid}/items?limit=2&cursor={c}",
                server.base_url
            ),
            None => format!("{}/v1/sessions/{sid}/items?limit=2", server.base_url),
        };
        let page: ListPage<Item> = http.get(url).send().await.unwrap().json().await.unwrap();
        assert!(page.meta.as_ref().and_then(|m| m.record_seq).is_some());
        all_items.extend(page.data);
        if !page.has_more {
            break;
        }
        item_cursor = page.next_cursor;
    }
    assert!(
        all_items
            .iter()
            .any(|i| matches!(i, Item::UserMessage { .. }))
    );
    assert!(
        all_items
            .iter()
            .any(|i| matches!(i, Item::Reasoning { .. }))
    );
    assert!(all_items.iter().any(|i| matches!(
        i,
        Item::ToolCall {
            tool_name,
            status: ItemStatus::Completed,
            ..
        } if tool_name == "write"
    )));
    assert!(
        all_items
            .iter()
            .any(|i| matches!(i, Item::AssistantMessage { .. }))
    );

    server.stop().await;
}

// =============================================================================
// Scenario 2: Headless SDK Flow Without SSE + Idempotency + /wait Timeout
// =============================================================================

#[tokio::test]
async fn scenario_2_headless_sdk_idempotency_and_wait_timeout() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().join("ws");
    let sessions = tmp.path().join("sessions");
    std::fs::create_dir_all(&workspace).unwrap();

    let gate = Arc::new(Notify::new());
    let mut script = vec![ScriptStep::Barrier(Arc::clone(&gate))];
    script.extend(text_only_script(&["Headless answer"], 50, 10));

    let mut cfg = loopback_config(&workspace, &sessions);
    cfg.policy_ceiling.allow_full_access = true;

    let server = RunningServer::start(cfg, scripted_registry(vec![script])).await;
    let http = reqwest::Client::new();

    let session: Session = http
        .post(format!("{}/v1/sessions", server.base_url))
        .json(&CreateSessionRequest {
            permissions: Some(PermissionsConfigDto {
                mode: PermissionModeDto::FullAccess,
                rules: Vec::new(),
            }),
            ..Default::default()
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sid = session.id;

    let req_body = StartRunRequest {
        input: Input::text("Run headless"),
        max_steps: None,
        options: None,
    };

    // First submit with Idempotency-Key
    let r1_resp = http
        .post(format!("{}/v1/sessions/{sid}/runs", server.base_url))
        .header("Idempotency-Key", "idem-key-1")
        .json(&req_body)
        .send()
        .await
        .unwrap();
    assert_eq!(r1_resp.status(), 201);
    let r1: Run = r1_resp.json().await.unwrap();

    // Repeat identical payload + key -> returns same RunId without starting a second run
    let r2_resp = http
        .post(format!("{}/v1/sessions/{sid}/runs", server.base_url))
        .header("Idempotency-Key", "idem-key-1")
        .json(&req_body)
        .send()
        .await
        .unwrap();
    assert_eq!(r2_resp.status(), 201);
    let r2: Run = r2_resp.json().await.unwrap();
    assert_eq!(r1.id, r2.id);

    // Same key with DIFFERENT payload -> 409 idempotency_conflict
    let conflict_resp = http
        .post(format!("{}/v1/sessions/{sid}/runs", server.base_url))
        .header("Idempotency-Key", "idem-key-1")
        .json(&StartRunRequest {
            input: Input::text("Different payload"),
            max_steps: None,
            options: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(conflict_resp.status(), 409);
    let req_id_hdr = conflict_resp
        .headers()
        .get("x-request-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let err_env: ApiErrorEnvelope = conflict_resp.json().await.unwrap();
    assert_eq!(err_env.error.code, "idempotency_conflict");
    assert_eq!(
        err_env.error.request_id.as_deref(),
        Some(req_id_hdr.as_str())
    );

    // Short /wait timeout returns 408 wait_timeout (retryable) WITHOUT cancelling the run
    let wait_timeout_resp = http
        .get(format!(
            "{}/v1/sessions/{sid}/runs/{}/wait?timeoutMs=40",
            server.base_url, r1.id
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(wait_timeout_resp.status(), 408);
    let timeout_err: ApiErrorEnvelope = wait_timeout_resp.json().await.unwrap();
    assert_eq!(timeout_err.error.code, "wait_timeout");
    assert!(timeout_err.error.retryable);

    // Release gate and call /wait again -> 200 terminal Run
    gate.notify_waiters();
    let wait_ok_resp = http
        .get(format!(
            "{}/v1/sessions/{sid}/runs/{}/wait?timeoutMs=5000",
            server.base_url, r1.id
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(wait_ok_resp.status(), 200);
    let done: Run = wait_ok_resp.json().await.unwrap();
    assert_eq!(done.id, r1.id);
    assert_eq!(done.status, RunStatus::Completed);
    assert_eq!(done.output_text.as_deref(), Some("Headless answer"));

    server.stop().await;
}

// =============================================================================
// Scenario 3: Races & Constraints (session_busy, stale_run, approval conflict, mandatory ask)
// =============================================================================

#[tokio::test]
async fn scenario_3_races_busy_stale_run_approval_conflict_and_mandatory_ask() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().join("ws");
    let sessions = tmp.path().join("sessions");
    std::fs::create_dir_all(&workspace).unwrap();

    // Run 1: write tool call (will hit mandatory Ask rule), then finish
    let step1 = vec![
        ScriptStep::Event(AdapterEvent::BlockStart {
            index: 0,
            kind: BlockKind::ToolCall,
        }),
        ScriptStep::Event(AdapterEvent::BlockDelta {
            index: 0,
            delta: ContentDelta::ToolCall {
                id: "call_mand_1".into(),
                name: "write".into(),
                arguments: json!({ "path": "guarded.txt", "content": "secret" }).to_string(),
            },
        }),
        ScriptStep::Event(AdapterEvent::BlockEnd {
            index: 0,
            replay: None,
        }),
        usage_step(30, 15, None),
        ScriptStep::Event(AdapterEvent::Done {
            reason: StopReason::ToolUse,
        }),
    ];
    let step2 = text_only_script(&["Denied gracefully."], 40, 10);

    let mut cfg = loopback_config(&workspace, &sessions);
    cfg.policy_ceiling = PolicyCeiling {
        permissions: rpi_harness::PermissionOptions {
            mode: rpi_harness::ApprovalMode::Auto,
            rules: vec![RuleConfig {
                id: "server-mandatory-write-ask".into(),
                effect: PolicyDecision::Ask,
                priority: 0,
                tool: Some(StringOrVec::Single("write".into())),
                path_glob: None,
                command_prefix: Vec::new(),
                command_regex: None,
                external_directory: None,
                host_glob: None,
                mcp_server: None,
                mcp_tool: None,
                modes: Vec::new(),
                reason: None,
            }],
        },
        allow_full_access: true,
    };

    let server = RunningServer::start(cfg, scripted_registry(vec![step1, step2])).await;
    let http = reqwest::Client::new();

    // Even if client tries to pass an Allow rule for `write`, server's mandatory Ask rule wins!
    let session: Session = http
        .post(format!("{}/v1/sessions", server.base_url))
        .json(&CreateSessionRequest {
            permissions: Some(PermissionsConfigDto {
                mode: PermissionModeDto::FullAccess,
                rules: vec![PolicyRuleDto {
                    tool: vec!["write".into()],
                    ..PolicyRuleDto::new("client-try-allow-write", PermissionEffectDto::Allow)
                }],
            }),
            ..Default::default()
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sid = session.id;

    let run1: Run = http
        .post(format!("{}/v1/sessions/{sid}/runs", server.base_url))
        .json(&StartRunRequest {
            input: Input::text("Write guarded.txt"),
            max_steps: None,
            options: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // Wait for pending approval to appear via GET /v1/approvals
    let pending_apr = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let page: ListPage<ApprovalRequest> = http
                .get(format!("{}/v1/approvals?sessionId={sid}", server.base_url))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if let Some(apr) = page.data.into_iter().next() {
                return apr;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("expected mandatory ask approval");

    // 1. Busy session rejects new POST /runs with 409 session_busy + activeRunId in details
    let busy_resp = http
        .post(format!("{}/v1/sessions/{sid}/runs", server.base_url))
        .json(&StartRunRequest {
            input: Input::text("Second concurrent prompt"),
            max_steps: None,
            options: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(busy_resp.status(), 409);
    let busy_err: ApiErrorEnvelope = busy_resp.json().await.unwrap();
    assert_eq!(busy_err.error.code, "session_busy");
    assert_eq!(
        busy_err
            .error
            .details
            .as_ref()
            .and_then(|d| d.get("activeRunId"))
            .and_then(Value::as_str),
        Some(run1.id.as_str())
    );

    // 2. Mandatory Ask omits `allow_session` and rejects `allow_session` with 422
    assert!(pending_apr.session_scope.is_none());
    assert!(
        !pending_apr
            .allowed_decisions
            .contains(&ApprovalDecision::AllowSession),
        "mandatory ask must not allow allow_session: {:?}",
        pending_apr.allowed_decisions
    );
    let bad_decision_resp = http
        .post(format!(
            "{}/v1/approvals/{}/reply",
            server.base_url, pending_apr.id
        ))
        .json(&ApprovalReply {
            decision: ApprovalDecision::AllowSession,
            reason: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(bad_decision_resp.status(), 422);
    let bad_err: ApiErrorEnvelope = bad_decision_resp.json().await.unwrap();
    assert_eq!(bad_err.error.code, "invalid_approval_decision");

    // 3. Reply `deny` -> 200; repeating `deny` -> 200 idempotent; conflicting `allow_once` -> 409 approval_conflict
    let deny1 = http
        .post(format!(
            "{}/v1/approvals/{}/reply",
            server.base_url, pending_apr.id
        ))
        .json(&ApprovalReply {
            decision: ApprovalDecision::Deny,
            reason: Some("blocked in test".into()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(deny1.status(), 200);
    let denied: ApprovalRequest = deny1.json().await.unwrap();
    assert_eq!(denied.status, ApprovalStatus::Denied);

    let deny2 = http
        .post(format!(
            "{}/v1/approvals/{}/reply",
            server.base_url, pending_apr.id
        ))
        .json(&ApprovalReply {
            decision: ApprovalDecision::Deny,
            reason: Some("same decision repeat".into()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(deny2.status(), 200);

    let conflict_reply = http
        .post(format!(
            "{}/v1/approvals/{}/reply",
            server.base_url, pending_apr.id
        ))
        .json(&ApprovalReply {
            decision: ApprovalDecision::AllowOnce,
            reason: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(conflict_reply.status(), 409);
    let conflict_err: ApiErrorEnvelope = conflict_reply.json().await.unwrap();
    assert_eq!(conflict_err.error.code, "approval_conflict");

    // Wait for run1 to settle
    let done: Run = http
        .get(format!(
            "{}/v1/sessions/{sid}/runs/{}/wait?timeoutMs=5000",
            server.base_url, run1.id
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(done.status, RunStatus::Completed);

    // 4. Stale run input injection returns 409 stale_run
    let stale_resp = http
        .post(format!(
            "{}/v1/sessions/{sid}/runs/{}/inputs",
            server.base_url, run1.id
        ))
        .json(&EnqueueInputRequest {
            delivery: InputDelivery::Steer,
            input: Input::text("Too late"),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(stale_resp.status(), 409);
    let stale_err: ApiErrorEnvelope = stale_resp.json().await.unwrap();
    assert_eq!(stale_err.error.code, "stale_run");

    server.stop().await;
}

// =============================================================================
// Scenario 4: Read-Only Unloaded Isolation, Fork, Idle Auto-Unload & Open Recovery
// =============================================================================

#[tokio::test]
async fn scenario_4_readonly_isolation_fork_idle_unload_and_reopen() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().join("ws");
    let sessions = tmp.path().join("sessions");
    std::fs::create_dir_all(&workspace).unwrap();

    let mut cfg = loopback_config(&workspace, &sessions);
    cfg.idle_unload = IdleUnloadConfig {
        idle_timeout: Some(Duration::from_millis(120)),
        sweep_interval: Duration::from_millis(30),
    };

    let server = RunningServer::start(
        cfg,
        scripted_registry(vec![
            text_only_script(&["First reply"], 20, 5),
            text_only_script(&["After reopen"], 25, 6),
        ]),
    )
    .await;
    let http = reqwest::Client::new();

    // Create persisted JSONL session and finish a run
    let session: Session = http
        .post(format!("{}/v1/sessions", server.base_url))
        .json(&CreateSessionRequest {
            title: Some("Persisted session".into()),
            ..Default::default()
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sid = session.id;

    let run: Run = http
        .post(format!("{}/v1/sessions/{sid}/runs", server.base_url))
        .json(&StartRunRequest {
            input: Input::text("Hello persisted"),
            max_steps: None,
            options: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let settled: Run = http
        .get(format!(
            "{}/v1/sessions/{sid}/runs/{}/wait?timeoutMs=5000",
            server.base_url, run.id
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(settled.status, RunStatus::Completed);

    // Keep an SSE subscriber open longer than idle_timeout -> session MUST NOT unload!
    let sse_resp = http
        .get(format!("{}/v1/sessions/{sid}/events", server.base_url))
        .send()
        .await
        .unwrap();
    let mut sse = SseReader::new(sse_resp);
    let _connected = sse.next_frame_timeout(Duration::from_secs(3)).await;

    tokio::time::sleep(Duration::from_millis(200)).await;
    let still_loaded: Session = http
        .get(format!("{}/v1/sessions/{sid}", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        still_loaded.loaded,
        "session with active SSE subscriber must not be idle-unloaded"
    );

    // Drop SSE subscriber -> idle unloader automatically closes and unloads session
    drop(sse);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let s: Session = http
                .get(format!("{}/v1/sessions/{sid}", server.base_url))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if !s.loaded {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("idle session should have been unloaded after subscriber disconnected");

    // Read-only GET endpoints on unloaded session MUST return loaded: false without loading it
    let list_page: ListPage<Session> = http
        .get(format!("{}/v1/sessions?scope=all", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let listed = list_page.data.iter().find(|s| s.id == sid).unwrap();
    assert!(!listed.loaded);

    let items_page: ListPage<Item> = http
        .get(format!("{}/v1/sessions/{sid}/items", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(items_page.data.len(), 2);

    let tree: SessionTreeView = http
        .get(format!("{}/v1/sessions/{sid}/tree", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tree.nodes.len(), 2);

    let info_unloaded: ServerInfo = http
        .get(format!("{}/v1/info", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        info_unloaded.loaded_sessions, 0,
        "read-only GETs must not load unloaded sessions"
    );

    // Fork unloaded session -> creates independent child with parentSessionId
    let fork_resp = http
        .post(format!("{}/v1/sessions/{sid}/fork", server.base_url))
        .json(&ForkSessionRequest {
            from_item_id: None,
            title: Some("Forked child".into()),
            metadata: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(fork_resp.status(), 201);
    let forked: Session = fork_resp.json().await.unwrap();
    assert_ne!(forked.id, sid);
    assert_eq!(forked.origin.parent_session_id(), Some(&sid));
    assert!(!forked.loaded);

    // Open original session -> recovers cleanly and can run a second prompt
    let open_resp: OpenSessionResponse = http
        .post(format!("{}/v1/sessions/{sid}/open", server.base_url))
        .json(&OpenSessionRequest::default())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(open_resp.session.loaded);

    let run2: Run = http
        .post(format!("{}/v1/sessions/{sid}/runs", server.base_url))
        .json(&StartRunRequest {
            input: Input::text("Second prompt after reopen"),
            max_steps: None,
            options: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let done2: Run = http
        .get(format!(
            "{}/v1/sessions/{sid}/runs/{}/wait?timeoutMs=5000",
            server.base_url, run2.id
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(done2.output_text.as_deref(), Some("After reopen"));

    // Explicit close releases write lock cleanly
    let closed: CloseSessionResponse = http
        .post(format!("{}/v1/sessions/{sid}/close", server.base_url))
        .json(&CloseSessionRequest { force: false })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(closed.closed);
    assert_eq!(closed.id, sid);

    server.stop().await;
}

// =============================================================================
// Scenario 5: Reconnect (Last-Event-ID Hit & CursorExpired) + Slow Consumer Lag
// =============================================================================

#[tokio::test]
async fn scenario_5_last_event_id_replay_cursor_expired_and_slow_consumer_lag() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().join("ws");
    let sessions = tmp.path().join("sessions");
    std::fs::create_dir_all(&workspace).unwrap();

    // Small replay & channel capacities to deterministically test replay hit, cursor_expired, and lagged
    let mut cfg = loopback_config(&workspace, &sessions);
    cfg.event_replay_capacity = 6;
    cfg.event_channel_capacity = 4;

    let chunks: Vec<&str> = (0..12).map(|_| "x").collect();
    let server = RunningServer::start(
        cfg,
        scripted_registry(vec![
            text_only_script(&chunks, 30, 12),
            text_only_script(&chunks, 30, 12),
        ]),
    )
    .await;
    let http = reqwest::Client::new();

    let session: Session = http
        .post(format!("{}/v1/sessions", server.base_url))
        .json(&CreateSessionRequest::default())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sid = session.id;

    // Subscribe fast reader + global reader before run 1
    let mut fast_sse = SseReader::new(
        http.get(format!("{}/v1/sessions/{sid}/events", server.base_url))
            .send()
            .await
            .unwrap(),
    );
    let _ = fast_sse.next_frame_timeout(Duration::from_secs(3)).await;

    let mut global_sse = SseReader::new(
        http.get(format!("{}/v1/events?sessionId={sid}", server.base_url))
            .send()
            .await
            .unwrap(),
    );
    let global_first = global_sse.next_frame_timeout(Duration::from_secs(3)).await;
    assert_eq!(global_first.event, "stream.connected");

    // Start run 1 and collect all emitted events on fast_sse
    let run1: Run = http
        .post(format!("{}/v1/sessions/{sid}/runs", server.base_url))
        .json(&StartRunRequest {
            input: Input::text("Emit many deltas"),
            max_steps: None,
            options: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let mut recorded = Vec::new();
    loop {
        let frame = fast_sse.next_frame_timeout(Duration::from_secs(5)).await;
        let is_done = matches!(frame.data.payload, ServerEventPayload::RunCompleted { .. });
        recorded.push(frame.data);
        if is_done {
            break;
        }
    }
    assert!(
        recorded.len() > 10,
        "expected > 10 events to overflow replay ring buffer of size 6, got {}",
        recorded.len()
    );

    // Confirm global SSE also received events for this session
    let mut saw_global_completed = false;
    for _ in 0..40 {
        let f = global_sse.next_frame_timeout(Duration::from_secs(5)).await;
        assert_eq!(f.data.session_id, sid);
        if matches!(f.data.payload, ServerEventPayload::RunCompleted { .. }) {
            saw_global_completed = true;
            break;
        }
    }
    assert!(
        saw_global_completed,
        "global SSE should observe run.completed"
    );
    drop(global_sse);
    drop(fast_sse);

    // 1. Last-Event-ID INSIDE replay ring buffer (3rd from end) -> replays exact missed tail
    let anchor_idx = recorded.len() - 3;
    let anchor_id = recorded[anchor_idx].event_id.clone();
    let expected_replayed_ids: Vec<String> = recorded[anchor_idx + 1..]
        .iter()
        .map(|e| e.event_id.clone())
        .collect();
    assert_eq!(expected_replayed_ids.len(), 2);

    let mut replay_sse = SseReader::new(
        http.get(format!("{}/v1/sessions/{sid}/events", server.base_url))
            .header("Last-Event-ID", &anchor_id)
            .send()
            .await
            .unwrap(),
    );
    let f0 = replay_sse.next_frame_timeout(Duration::from_secs(3)).await;
    assert_eq!(f0.event, "stream.connected");
    let f1 = replay_sse.next_frame_timeout(Duration::from_secs(3)).await;
    let f2 = replay_sse.next_frame_timeout(Duration::from_secs(3)).await;
    assert_eq!(vec![f1.id, f2.id], expected_replayed_ids);
    drop(replay_sse);

    // 2. Last-Event-ID EVICTED from ring buffer (very first event) -> emits stream.resync_required(cursor_expired)
    let evicted_id = recorded[0].event_id.clone();
    let mut expired_sse = SseReader::new(
        http.get(format!("{}/v1/sessions/{sid}/events", server.base_url))
            .header("Last-Event-ID", &evicted_id)
            .send()
            .await
            .unwrap(),
    );
    let e0 = expired_sse.next_frame_timeout(Duration::from_secs(3)).await;
    assert_eq!(e0.event, "stream.connected");
    let e1 = expired_sse.next_frame_timeout(Duration::from_secs(3)).await;
    assert_eq!(e1.event, "stream.resync_required");
    match e1.data.payload {
        ServerEventPayload::StreamResyncRequired { reason, .. } => {
            assert_eq!(reason, ResyncReason::CursorExpired);
        }
        other => panic!("expected cursor_expired resync, got {other:?}"),
    }
    drop(expired_sse);

    // 3. Slow consumer lag: subscribe directly via ServerCore (no TCP buffering hiding lag)
    // and attach a fast HTTP SSE subscriber; trigger run 2 -> fast subscriber & run complete,
    // while slow subscriber receives stream.resync_required(lagged)!
    let mut slow_stream = server
        .core
        .subscribe_session(&sid, None)
        .await
        .expect("subscribe slow");
    let slow_first = slow_stream.next().await.expect("slow stream.connected");
    assert_eq!(slow_first.event_type(), "stream.connected");

    let mut fast_sse2 = SseReader::new(
        http.get(format!("{}/v1/sessions/{sid}/events", server.base_url))
            .send()
            .await
            .unwrap(),
    );
    let _ = fast_sse2.next_frame_timeout(Duration::from_secs(3)).await;

    let run2: Run = http
        .post(format!("{}/v1/sessions/{sid}/runs", server.base_url))
        .json(&StartRunRequest {
            input: Input::text("Overflow slow subscriber"),
            max_steps: None,
            options: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_ne!(run2.id, run1.id);

    // Run 2 and fast_sse2 complete quickly without being blocked by slow_stream
    let done2: Run = http
        .get(format!(
            "{}/v1/sessions/{sid}/runs/{}/wait?timeoutMs=5000",
            server.base_url, run2.id
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(done2.status, RunStatus::Completed);

    let mut fast_saw_done = false;
    for _ in 0..40 {
        let f = fast_sse2.next_frame_timeout(Duration::from_secs(5)).await;
        if matches!(f.data.payload, ServerEventPayload::RunCompleted { .. }) {
            fast_saw_done = true;
            break;
        }
    }
    assert!(fast_saw_done);
    drop(fast_sse2);

    // Now poll slow_stream -> must report Lagged resync!
    let mut saw_lagged = false;
    for _ in 0..10 {
        let ev = tokio::time::timeout(Duration::from_secs(2), slow_stream.next())
            .await
            .expect("slow stream item")
            .expect("slow stream open");
        if matches!(
            ev.payload,
            ServerEventPayload::StreamResyncRequired {
                reason: ResyncReason::Lagged,
                ..
            }
        ) {
            saw_lagged = true;
            break;
        }
    }
    assert!(
        saw_lagged,
        "slow subscriber must receive stream.resync_required(lagged)"
    );

    server.stop().await;
}

// =============================================================================
// Scenario 6: Security, Origin, Auth, Unix Socket (0600), and OpenAPI 3.1 Validation
// =============================================================================

#[tokio::test]
async fn scenario_6_security_auth_origin_policy_ceiling_unix_socket_and_openapi() {
    let tmp = tempfile::tempdir().unwrap();
    let allowed_root = tmp.path().join("allowed");
    let outside_root = tmp.path().join("outside");
    let sessions = tmp.path().join("sessions");
    std::fs::create_dir_all(&allowed_root).unwrap();
    std::fs::create_dir_all(&outside_root).unwrap();

    // 1. Non-loopback TCP without token MUST fail startup
    let mut bad_cfg = ServerConfig::new(&allowed_root, &sessions);
    bad_cfg.listen = ListenAddr::Tcp(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0));
    let err = ServerCore::new(bad_cfg, scripted_registry(vec![])).unwrap_err();
    assert!(
        matches!(err, StartupError::AuthRequiredForNonLoopback(_)),
        "expected AuthRequiredForNonLoopback, got {err:?}"
    );

    // 2. Start authenticated server with allowed_roots, allowed_origins, and allow_full_access = false
    let mut cfg = loopback_config(&allowed_root, &sessions);
    cfg.auth = AuthConfig {
        token: Some(AuthToken::new("top-secret-bearer-token")),
        allowed_origins: vec!["https://app.trusted.local".into()],
    };
    cfg.allowed_roots = vec![allowed_root.clone()];
    cfg.policy_ceiling = PolicyCeiling {
        permissions: rpi_harness::PermissionOptions::default(),
        allow_full_access: false,
    };

    let server = RunningServer::start(cfg, scripted_registry(vec![])).await;
    let http = reqwest::Client::new();

    // /healthz and /readyz stay open without auth
    let health: HealthResponse = http
        .get(format!("{}/healthz", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health.status, "ok");
    let ready_resp = http
        .get(format!("{}/readyz", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(ready_resp.status(), 200);

    // Missing Bearer token -> 401 unauthenticated
    let unauth = http
        .get(format!("{}/v1/info", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), 401);
    let unauth_err: ApiErrorEnvelope = unauth.json().await.unwrap();
    assert_eq!(unauth_err.error.code, "unauthenticated");

    // Wrong Bearer token -> 401 invalid_token
    let wrong_tok = http
        .get(format!("{}/v1/info", server.base_url))
        .bearer_auth("wrong-token")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_tok.status(), 401);
    let wrong_err: ApiErrorEnvelope = wrong_tok.json().await.unwrap();
    assert_eq!(wrong_err.error.code, "invalid_token");

    // Disallowed browser Origin -> 403 forbidden
    let evil_origin = http
        .get(format!("{}/v1/info", server.base_url))
        .bearer_auth("top-secret-bearer-token")
        .header("Origin", "https://evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(evil_origin.status(), 403);
    let evil_err: ApiErrorEnvelope = evil_origin.json().await.unwrap();
    assert_eq!(evil_err.error.code, "forbidden");

    // Allowed browser Origin -> 200 with CORS headers
    let ok_origin = http
        .get(format!("{}/v1/info", server.base_url))
        .bearer_auth("top-secret-bearer-token")
        .header("Origin", "https://app.trusted.local")
        .send()
        .await
        .unwrap();
    assert_eq!(ok_origin.status(), 200);
    assert_eq!(
        ok_origin
            .headers()
            .get("access-control-allow-origin")
            .unwrap()
            .to_str()
            .unwrap(),
        "https://app.trusted.local"
    );

    // Out-of-root cwd -> 403 workspace_not_allowed
    let out_of_root = http
        .post(format!("{}/v1/sessions", server.base_url))
        .bearer_auth("top-secret-bearer-token")
        .json(&CreateSessionRequest {
            cwd: Some(outside_root.display().to_string()),
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(out_of_root.status(), 403);
    let root_err: ApiErrorEnvelope = out_of_root.json().await.unwrap();
    assert_eq!(root_err.error.code, "workspace_not_allowed");

    // Policy ceiling rejection: requesting full_access when disallowed -> 403 policy_ceiling_exceeded
    let ceil_resp = http
        .post(format!("{}/v1/sessions", server.base_url))
        .bearer_auth("top-secret-bearer-token")
        .json(&CreateSessionRequest {
            permissions: Some(PermissionsConfigDto {
                mode: PermissionModeDto::FullAccess,
                rules: Vec::new(),
            }),
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(ceil_resp.status(), 403);
    let ceil_err: ApiErrorEnvelope = ceil_resp.json().await.unwrap();
    assert_eq!(ceil_err.error.code, "policy_ceiling_exceeded");

    // Credential isolation: /v1/config and /v1/models NEVER expose secrets
    let config_raw = http
        .get(format!("{}/v1/config", server.base_url))
        .bearer_auth("top-secret-bearer-token")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!config_raw.contains("top-secret-bearer-token"));
    assert!(!config_raw.contains("super-secret-model-api-key"));
    let pub_cfg: PublicConfig = serde_json::from_str(&config_raw).unwrap();
    assert!(!pub_cfg.allow_full_access);

    let models_raw = http
        .get(format!("{}/v1/models", server.base_url))
        .bearer_auth("top-secret-bearer-token")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!models_raw.contains("super-secret-model-api-key"));
    let models_page: ListPage<ModelInfo> = serde_json::from_str(&models_raw).unwrap();
    assert_eq!(models_page.data.len(), 1);
    assert!(models_page.data[0].is_default);

    // OpenAPI 3.1 strict structural verification via GET /openapi.json
    let openapi_resp = http
        .get(format!("{}/openapi.json", server.base_url))
        .bearer_auth("top-secret-bearer-token")
        .send()
        .await
        .unwrap();
    assert_eq!(openapi_resp.status(), 200);
    let openapi_val: Value = openapi_resp.json().await.unwrap();
    validate_openapi_3_1_document(&openapi_val);

    server.stop().await;

    // 3. Unix Domain Socket (0600 permissions + real HTTP/1.1 request + active collision check + cleanup)
    #[cfg(unix)]
    {
        use http_body_util::BodyExt;
        use hyper_util::rt::TokioIo;
        use std::os::unix::fs::PermissionsExt;

        let sock_path = tmp.path().join("rpi-server.sock");
        // Write a stale file first to verify stale socket cleanup works.
        std::fs::write(&sock_path, b"stale").unwrap();

        let mut unix_cfg = ServerConfig::new(&allowed_root, &sessions);
        unix_cfg.listen = ListenAddr::Unix(sock_path.clone());
        let unix_core = Arc::new(ServerCore::new(unix_cfg, scripted_registry(vec![])).unwrap());
        let unix_server = HttpServer::bind(Arc::clone(&unix_core)).await.unwrap();

        let mode = std::fs::metadata(&sock_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "Unix socket permissions must be 0600");

        let (tx, rx) = oneshot::channel();
        let unix_join = tokio::spawn(async move {
            unix_server
                .serve_with_shutdown(async move {
                    let _ = rx.await;
                })
                .await
        });

        // Binding a second server on the SAME active socket MUST fail with UnixSocketInUse
        let mut dup_cfg = ServerConfig::new(&allowed_root, &sessions);
        dup_cfg.listen = ListenAddr::Unix(sock_path.clone());
        let dup_core = Arc::new(ServerCore::new(dup_cfg, scripted_registry(vec![])).unwrap());
        let dup_err = HttpServer::bind(dup_core).await.unwrap_err();
        assert!(
            matches!(dup_err, StartupError::UnixSocketInUse(_)),
            "expected UnixSocketInUse, got {dup_err:?}"
        );

        // Send a real HTTP/1.1 GET /v1/info request over the Unix socket
        let stream = tokio::net::UnixStream::connect(&sock_path).await.unwrap();
        let io = TokioIo::new(stream);
        let (mut sender, conn) = hyper::client::conn::http1::handshake(io).await.unwrap();
        tokio::spawn(async move {
            let _ = conn.await;
        });
        let req = hyper::Request::builder()
            .uri("http://localhost/v1/info")
            .header("host", "localhost")
            .body(http_body_util::Empty::<bytes::Bytes>::new())
            .unwrap();
        let resp = sender.send_request(req).await.unwrap();
        assert_eq!(resp.status(), 200);
        assert!(resp.headers().contains_key("x-request-id"));
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let info: ServerInfo = serde_json::from_slice(&body).unwrap();
        assert_eq!(info.name, "rpi-server");
        assert_eq!(info.protocol_version, "v1");

        // Graceful shutdown removes the Unix socket file
        let _ = tx.send(());
        unix_join.await.unwrap().unwrap();
        assert!(
            !sock_path.exists(),
            "Unix socket file must be removed on shutdown"
        );
    }
}

fn collect_refs(value: &Value, refs: &mut BTreeSet<String>) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(r)) = map.get("$ref") {
                refs.insert(r.clone());
            }
            for v in map.values() {
                collect_refs(v, refs);
            }
        }
        Value::Array(arr) => {
            for v in arr {
                collect_refs(v, refs);
            }
        }
        _ => {}
    }
}

fn validate_openapi_3_1_document(doc: &Value) {
    assert_eq!(doc["openapi"], "3.1.0");
    assert_eq!(doc["info"]["title"], "rpi-server API");

    let paths = doc["paths"].as_object().expect("openapi.paths object");
    let required_paths = [
        "/healthz",
        "/readyz",
        "/openapi.json",
        "/v1/info",
        "/v1/config",
        "/v1/models",
        "/v1/sessions",
        "/v1/sessions/resolve",
        "/v1/sessions/gc",
        "/v1/sessions/repair",
        "/v1/sessions/{sessionId}",
        "/v1/sessions/{sessionId}/open",
        "/v1/sessions/{sessionId}/close",
        "/v1/sessions/{sessionId}/fork",
        "/v1/sessions/{sessionId}/export",
        "/v1/sessions/{sessionId}/artifacts/{artifactId}",
        "/v1/sessions/{sessionId}/artifacts/{artifactId}/lines",
        "/v1/sessions/{sessionId}/resources",
        "/v1/sessions/{sessionId}/skills/{name}/expand",
        "/v1/sessions/{sessionId}/items",
        "/v1/sessions/{sessionId}/compact",
        "/v1/sessions/{sessionId}/tree",
        "/v1/sessions/{sessionId}/checkout",
        "/v1/sessions/{sessionId}/runs",
        "/v1/sessions/{sessionId}/runs/{runId}",
        "/v1/sessions/{sessionId}/runs/{runId}/wait",
        "/v1/sessions/{sessionId}/steps",
        "/v1/sessions/{sessionId}/nodes/{nodeId}",
        "/v1/sessions/{sessionId}/runs/{runId}/inputs",
        "/v1/sessions/{sessionId}/runs/{runId}/cancel",
        "/v1/approvals",
        "/v1/approvals/{approvalId}",
        "/v1/approvals/{approvalId}/reply",
        "/v1/sessions/{sessionId}/events",
        "/v1/events",
    ];
    for p in required_paths {
        assert!(paths.contains_key(p), "missing OpenAPI path `{p}`");
    }

    let schemas = doc["components"]["schemas"]
        .as_object()
        .expect("components.schemas object");

    // Verify every $ref in the entire OpenAPI document resolves cleanly.
    let mut refs = BTreeSet::new();
    collect_refs(doc, &mut refs);
    assert!(!refs.is_empty(), "expected $ref links in OpenAPI doc");
    for reference in &refs {
        let name = reference
            .strip_prefix("#/components/schemas/")
            .unwrap_or_else(|| panic!("unexpected $ref target `{reference}`"));
        assert!(
            schemas.contains_key(name),
            "dangling OpenAPI $ref `{reference}` not found in components.schemas"
        );
    }

    // Verify key discriminated unions and domain models are present.
    for required_schema in [
        "Session",
        "Run",
        "StepSummary",
        "Item",
        "ItemDelta",
        "ContentPart",
        "Input",
        "ApprovalRequest",
        "ApprovalScope",
        "ToolOrigin",
        "ServerEvent",
        "ServerEventPayload",
        "ApiErrorEnvelope",
        "ApiErrorBody",
        "PublicConfig",
        "ModelInfo",
        "ExpandSkillRequest",
        "ExpandSkillResponse",
        "ResolveSessionPrefixResponse",
        "ArtifactLinesPage",
        "ExportedSession",
        "GcOptions",
        "GcReport",
        "RepairTarget",
        "RepairReport",
        "SessionStorage",
        "SessionOrigin",
        "WorkspaceIdentity",
    ] {
        assert!(
            schemas.contains_key(required_schema),
            "missing required schema `{required_schema}`"
        );
    }

    let raw_openapi = serde_json::to_string(doc).unwrap();
    assert!(
        !raw_openapi.contains("promptTemplates"),
        "OpenAPI document must not contain removed promptTemplates field"
    );

    // Verify bearer security scheme is declared.
    assert!(
        doc["components"]["securitySchemes"]["bearerAuth"].is_object(),
        "missing bearerAuth security scheme"
    );
}

// =============================================================================
// Scenario 7: Metadata Patch, Resources, Compaction, Checkout, Inputs, Cancel & Error Envelopes
// =============================================================================

#[tokio::test]
async fn scenario_7_patch_resources_compaction_checkout_cancel_and_error_envelopes() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().join("ws");
    let sessions = tmp.path().join("sessions");
    std::fs::create_dir_all(&workspace).unwrap();

    let gate = Arc::new(Notify::new());
    let mut blocking_script = vec![ScriptStep::Barrier(Arc::clone(&gate))];
    blocking_script.extend(text_only_script(&["Should be cancelled"], 20, 5));

    let server = RunningServer::start(
        loopback_config(&workspace, &sessions),
        scripted_registry(vec![
            text_only_script(&["Turn 1 answer"], 20, 5),
            text_only_script(&["Turn 2 answer"], 25, 6),
            blocking_script,
        ]),
    )
    .await;
    let http = reqwest::Client::new();

    // 1. Malformed JSON returns 400 malformed_json with X-Request-Id stamped into ApiErrorEnvelope
    let bad_json = http
        .post(format!("{}/v1/sessions", server.base_url))
        .header("content-type", "application/json")
        .header("x-request-id", "req_custom_42")
        .body("{not valid json")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_json.status(), 400);
    assert_eq!(
        bad_json
            .headers()
            .get("x-request-id")
            .unwrap()
            .to_str()
            .unwrap(),
        "req_custom_42"
    );
    let bad_env: ApiErrorEnvelope = bad_json.json().await.unwrap();
    assert_eq!(bad_env.error.code, "malformed_json");
    assert_eq!(bad_env.error.request_id.as_deref(), Some("req_custom_42"));

    // 2. Unknown route returns 404 ApiErrorEnvelope
    let not_found = http
        .get(format!("{}/v1/does-not-exist", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(not_found.status(), 404);
    let nf_env: ApiErrorEnvelope = not_found.json().await.unwrap();
    assert_eq!(nf_env.error.code, "not_found");

    // 3. Create session, inspect resources, patch title/metadata/archived
    let session: Session = http
        .post(format!("{}/v1/sessions", server.base_url))
        .json(&CreateSessionRequest::default())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sid = session.id;

    let resources: rpi_protocol::SessionResources = http
        .get(format!("{}/v1/sessions/{sid}/resources", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!resources.tools.is_empty());

    let mut meta = std::collections::BTreeMap::new();
    meta.insert("env".into(), "test".into());
    let patched: Session = http
        .patch(format!("{}/v1/sessions/{sid}", server.base_url))
        .json(&rpi_protocol::UpdateSessionRequest {
            title: Some("Updated Title".into()),
            metadata: Some(meta),
            archived: Some(false),
            model_id: None,
            options: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(patched.title.as_deref(), Some("Updated Title"));
    assert_eq!(
        patched.metadata.get("env").map(String::as_str),
        Some("test")
    );

    // 4. Complete two runs, compact with caller summary, and checkout an earlier item
    for prompt in ["Prompt 1", "Prompt 2"] {
        let r: Run = http
            .post(format!("{}/v1/sessions/{sid}/runs", server.base_url))
            .json(&StartRunRequest {
                input: Input::text(prompt),
                max_steps: None,
                options: None,
            })
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let _: Run = http
            .get(format!(
                "{}/v1/sessions/{sid}/runs/{}/wait?timeoutMs=5000",
                server.base_url, r.id
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
    }

    let items: ListPage<Item> = http
        .get(format!("{}/v1/sessions/{sid}/items", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(items.data.len(), 4);
    let first_assistant_id = items.data[1].id().clone();

    let compact_resp: rpi_protocol::CompactSessionResponse = http
        .post(format!("{}/v1/sessions/{sid}/compact", server.base_url))
        .json(&rpi_protocol::CompactSessionRequest {
            summary: Some("Compacted turn 1".into()),
            retained_from_item_id: None,
            instructions: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(matches!(
        compact_resp.compaction_item,
        Item::Compaction { .. }
    ));

    let checkout_resp: rpi_protocol::CheckoutResponse = http
        .post(format!("{}/v1/sessions/{sid}/checkout", server.base_url))
        .json(&rpi_protocol::CheckoutRequest {
            item_id: Some(first_assistant_id.clone()),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(checkout_resp.head_item_id, Some(first_assistant_id));

    // 5. Start a blocking run -> enqueue input (202), clear inputs (200), cancel (202), wait (cancelled)
    let r3: Run = http
        .post(format!("{}/v1/sessions/{sid}/runs", server.base_url))
        .json(&StartRunRequest {
            input: Input::text("Will be cancelled"),
            max_steps: None,
            options: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let enq_resp = http
        .post(format!(
            "{}/v1/sessions/{sid}/runs/{}/inputs",
            server.base_url, r3.id
        ))
        .json(&EnqueueInputRequest {
            delivery: InputDelivery::FollowUp,
            input: Input::text("Queued follow up"),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(enq_resp.status(), 202);
    let enq: rpi_protocol::EnqueueInputResponse = enq_resp.json().await.unwrap();
    assert!(enq.accepted);

    let clear_resp = http
        .delete(format!(
            "{}/v1/sessions/{sid}/runs/{}/inputs",
            server.base_url, r3.id
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(clear_resp.status(), 200);
    let cleared: rpi_protocol::ClearInputsResponse = clear_resp.json().await.unwrap();
    assert!(cleared.cleared);

    let cancel_resp = http
        .post(format!(
            "{}/v1/sessions/{sid}/runs/{}/cancel",
            server.base_url, r3.id
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(cancel_resp.status(), 202);

    let cancelled_run: Run = http
        .get(format!(
            "{}/v1/sessions/{sid}/runs/{}/wait?timeoutMs=5000",
            server.base_url, r3.id
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cancelled_run.status, RunStatus::Cancelled);

    // 6. Verify core.shutdown() causes GET /readyz to return 503 server_shutting_down
    server.core.shutdown().await.unwrap();
    let ready_down = http
        .get(format!("{}/readyz", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(ready_down.status(), 503);
    let down_env: ApiErrorEnvelope = ready_down.json().await.unwrap();
    assert_eq!(down_env.error.code, "server_shutting_down");

    server.stop().await;
}

// =============================================================================
// Scenario 8: Skill Expansion (Loaded & Unloaded) and Idle Atomic Model Switching
// =============================================================================

#[tokio::test]
async fn scenario_8_skill_expand_and_idle_atomic_model_switching() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().join("ws");
    let sessions = tmp.path().join("sessions");
    let skill_dir = workspace.join(".agents/skills/review");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\ndescription: Code review checklist\n---\n\nCheck invariants carefully.\n",
    )
    .unwrap();

    // Build two distinct models backed by separate scripted adapters
    let adapter_a = ScriptedAdapter::new(
        ApiKind::OpenAiChat,
        vec![text_only_script(&["from model A"], 10, 5)],
    );
    let mut model_a = Model::new("provider-a", "model-a", ApiKind::OpenAiChat);
    model_a.capabilities.tool_calling = true;
    let client_a = Client::builder()
        .provider(ProviderOptions::new(
            "provider-a",
            "http://localhost/v1",
            Auth::None,
        ))
        .model(model_a.clone())
        .adapter(adapter_a.clone())
        .build()
        .unwrap();

    let gate = Arc::new(Notify::new());
    let mut blocking_script = vec![ScriptStep::Barrier(Arc::clone(&gate))];
    blocking_script.extend(text_only_script(&["unblocked B"], 10, 5));
    let adapter_b = ScriptedAdapter::new(
        ApiKind::OpenAiChat,
        vec![text_only_script(&["from model B"], 15, 7), blocking_script],
    );
    let mut model_b = Model::new("provider-b", "model-b", ApiKind::OpenAiChat);
    model_b.capabilities.tool_calling = true;
    let client_b = Client::builder()
        .provider(ProviderOptions::new(
            "provider-b",
            "http://localhost/v1",
            Auth::None,
        ))
        .model(model_b.clone())
        .adapter(adapter_b.clone())
        .build()
        .unwrap();

    let mut registry = ModelRegistry::new();
    registry.register(ModelProfile::new(model_a, client_a).as_default());
    registry.register(ModelProfile::new(model_b, client_b));

    let server = RunningServer::start(loopback_config(&workspace, &sessions), registry).await;
    let http = reqwest::Client::new();

    // Create a persisted session on default model-a
    let session: Session = http
        .post(format!("{}/v1/sessions", server.base_url))
        .json(&CreateSessionRequest::default())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sid = session.id.clone();
    assert_eq!(session.model.id, "model-a");

    // 1. Expand skill while loaded (with arguments and without body)
    let expand_resp: rpi_protocol::ExpandSkillResponse = http
        .post(format!(
            "{}/v1/sessions/{sid}/skills/review/expand",
            server.base_url
        ))
        .json(&rpi_protocol::ExpandSkillRequest {
            arguments: Some("src/main.rs".into()),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(expand_resp.name, "review");
    assert!(expand_resp.path.ends_with("SKILL.md"));
    assert!(
        expand_resp
            .expanded_text
            .contains("Check invariants carefully.")
    );
    assert!(expand_resp.expanded_text.ends_with("\n\nsrc/main.rs"));

    let expand_no_body = http
        .post(format!(
            "{}/v1/sessions/{sid}/skills/review/expand",
            server.base_url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(expand_no_body.status(), 200);
    let expand_empty: rpi_protocol::ExpandSkillResponse = expand_no_body.json().await.unwrap();
    assert!(
        expand_empty
            .expanded_text
            .contains("Check invariants carefully.")
    );
    assert!(!expand_empty.expanded_text.contains("src/main.rs"));

    // Unknown skill -> 404 skill_not_found
    let missing_skill = http
        .post(format!(
            "{}/v1/sessions/{sid}/skills/does-not-exist/expand",
            server.base_url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_skill.status(), 404);
    let missing_env: ApiErrorEnvelope = missing_skill.json().await.unwrap();
    assert_eq!(missing_env.error.code, "skill_not_found");

    // 2. Subscribe to session events and atomically switch model while idle
    let mut stream = server.core.subscribe_session(&sid, None).await.unwrap();
    let _connected = stream.next().await.unwrap();

    // Unknown model -> 404 model_not_found
    let bad_model = http
        .patch(format!("{}/v1/sessions/{sid}", server.base_url))
        .json(&rpi_protocol::UpdateSessionRequest {
            model_id: Some("unknown-model".into()),
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(bad_model.status(), 404);
    let bad_model_env: ApiErrorEnvelope = bad_model.json().await.unwrap();
    assert_eq!(bad_model_env.error.code, "model_not_found");

    // Valid switch to model-b while idle -> 200 + session.updated event
    let switched: Session = http
        .patch(format!("{}/v1/sessions/{sid}", server.base_url))
        .json(&rpi_protocol::UpdateSessionRequest {
            model_id: Some("model-b".into()),
            ..Default::default()
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(switched.model.id, "model-b");
    assert_eq!(switched.model.provider.as_deref(), Some("provider-b"));

    let updated_evt = tokio::time::timeout(Duration::from_secs(3), stream.next())
        .await
        .unwrap()
        .unwrap();
    match updated_evt.payload {
        ServerEventPayload::SessionUpdated { session } => {
            assert_eq!(session.model.id, "model-b");
        }
        other => panic!("expected session.updated, got {other:?}"),
    }

    // Next run routes to model-b
    let run1: Run = http
        .post(format!("{}/v1/sessions/{sid}/runs", server.base_url))
        .json(&StartRunRequest {
            input: Input::text("hello B"),
            max_steps: None,
            options: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let done1: Run = http
        .get(format!(
            "{}/v1/sessions/{sid}/runs/{}/wait?timeoutMs=5000",
            server.base_url, run1.id
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(done1.status, RunStatus::Completed);
    assert_eq!(done1.output_text.as_deref(), Some("from model B"));
    assert_eq!(adapter_a.calls(), 0);
    assert_eq!(adapter_b.calls(), 1);

    // 3. While busy, PATCH { modelId } returns 409 session_busy
    let run2: Run = http
        .post(format!("{}/v1/sessions/{sid}/runs", server.base_url))
        .json(&StartRunRequest {
            input: Input::text("block B"),
            max_steps: None,
            options: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while adapter_b.calls() < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();

    let busy_resp = http
        .patch(format!("{}/v1/sessions/{sid}", server.base_url))
        .json(&rpi_protocol::UpdateSessionRequest {
            model_id: Some("model-a".into()),
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(busy_resp.status(), 409);
    let busy_env: ApiErrorEnvelope = busy_resp.json().await.unwrap();
    assert_eq!(busy_env.error.code, "session_busy");

    // Cancel blocking run and close session
    let _ = http
        .post(format!(
            "{}/v1/sessions/{sid}/runs/{}/cancel",
            server.base_url, run2.id
        ))
        .send()
        .await
        .unwrap();
    let _ = http
        .get(format!(
            "{}/v1/sessions/{sid}/runs/{}/wait?timeoutMs=5000",
            server.base_url, run2.id
        ))
        .send()
        .await
        .unwrap();
    drop(stream);

    let close_resp = http
        .post(format!("{}/v1/sessions/{sid}/close", server.base_url))
        .json(&CloseSessionRequest { force: true })
        .send()
        .await
        .unwrap();
    assert_eq!(close_resp.status(), 200);

    // 4. Expand skill on UNLOADED session must succeed without loading the session
    let unloaded_expand: rpi_protocol::ExpandSkillResponse = http
        .post(format!(
            "{}/v1/sessions/{sid}/skills/review/expand",
            server.base_url
        ))
        .json(&rpi_protocol::ExpandSkillRequest {
            arguments: Some("unloaded-arg".into()),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(unloaded_expand.name, "review");
    assert!(unloaded_expand.expanded_text.ends_with("\n\nunloaded-arg"));

    let snapshot_after: Session = http
        .get(format!("{}/v1/sessions/{sid}", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        !snapshot_after.loaded,
        "expand_skill on unloaded session must not load the session"
    );
    assert_eq!(
        snapshot_after.model.id, "model-b",
        "persisted session must retain switched model"
    );

    server.stop().await;
}

// =============================================================================
// Scenario 9: Session Management — Draft Lazy Materialization, TTL, LRU Eviction,
// Open Overrides, Prefix Resolution, Artifacts, Export, GC, and Repair
// =============================================================================

#[tokio::test]
async fn scenario_9_session_management_draft_lru_artifacts_export_gc_repair() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().join("ws");
    let sessions = tmp.path().join("sessions");
    std::fs::create_dir_all(&workspace).unwrap();

    // Two-model registry for testing open_session re-entrancy model override.
    let adapter_a = ScriptedAdapter::new(
        ApiKind::OpenAiChat,
        vec![
            text_only_script(&["Answer one with sk-secret1234567890abcdef"], 10, 5),
            text_only_script(&["Answer two"], 10, 5),
            text_only_script(&["Answer three"], 10, 5),
        ],
    );
    let mut model_a = Model::new("offline", "model-a", ApiKind::OpenAiChat);
    model_a.capabilities.tool_calling = true;
    let client_a = Client::builder()
        .provider(ProviderOptions::new(
            "offline",
            "http://localhost/v1",
            Auth::None,
        ))
        .model(model_a.clone())
        .adapter(adapter_a)
        .build()
        .unwrap();

    let adapter_b = ScriptedAdapter::new(
        ApiKind::OpenAiChat,
        vec![text_only_script(&["From model B"], 10, 5)],
    );
    let mut model_b = Model::new("offline", "model-b", ApiKind::OpenAiChat);
    model_b.capabilities.tool_calling = true;
    let client_b = Client::builder()
        .provider(ProviderOptions::new(
            "offline",
            "http://localhost/v1",
            Auth::None,
        ))
        .model(model_b.clone())
        .adapter(adapter_b)
        .build()
        .unwrap();

    let mut registry = ModelRegistry::new();
    registry.register(ModelProfile::new(model_a, client_a).as_default());
    registry.register(ModelProfile::new(model_b, client_b));

    let mut cfg = loopback_config(&workspace, &sessions);
    cfg.sessions.lazy_materialize = true;
    cfg.sessions.max_loaded_sessions = 2;
    cfg.sessions.draft_ttl = Some(Duration::from_millis(120));
    cfg.idle_unload.sweep_interval = Duration::from_millis(30);

    let server = RunningServer::start(cfg, registry).await;
    let http = reqwest::Client::new();

    // 1. Draft creation writes zero directory on disk and is hidden from default list_sessions.
    let draft: Session = http
        .post(format!("{}/v1/sessions", server.base_url))
        .json(&CreateSessionRequest {
            title: Some("Ephemeral Draft".into()),
            ..Default::default()
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(draft.storage, rpi_protocol::SessionStorage::Draft);
    assert!(
        !sessions.join(draft.id.as_str()).exists(),
        "draft session must not touch disk before first run"
    );

    let default_list: ListPage<Session> = http
        .get(format!("{}/v1/sessions", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        !default_list.data.iter().any(|s| s.id == draft.id),
        "empty draft must be omitted unless includeEmpty=true"
    );
    let with_empty: ListPage<Session> = http
        .get(format!("{}/v1/sessions?includeEmpty=true", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(with_empty.data.iter().any(|s| s.id == draft.id));

    // Wait for Draft TTL sweep to automatically close & discard unmaterialized draft.
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let resp = http
                .get(format!("{}/v1/sessions/{}", server.base_url, draft.id))
                .send()
                .await
                .unwrap();
            if resp.status() == 404 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("unsubscribed empty draft should be swept after draft_ttl");

    // 2. Draft materializes on first run; create 3 materialized sessions to trigger LRU eviction (max_loaded_sessions=2).
    let mut sids = Vec::new();
    for idx in 1..=3 {
        let s: Session = http
            .post(format!("{}/v1/sessions", server.base_url))
            .json(&CreateSessionRequest {
                title: Some(format!("Session {idx}")),
                ..Default::default()
            })
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let run: Run = http
            .post(format!("{}/v1/sessions/{}/runs", server.base_url, s.id))
            .json(&StartRunRequest {
                input: Input::text(format!("hello {idx}")),
                max_steps: None,
                options: None,
            })
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let done: Run = http
            .get(format!(
                "{}/v1/sessions/{}/runs/{}/wait?timeoutMs=5000",
                server.base_url, s.id, run.id
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(done.status, RunStatus::Completed);
        assert!(
            sessions.join(s.id.as_str()).join("events.jsonl").exists(),
            "session must materialize on disk after first run"
        );
        sids.push(s.id);
    }

    // Because max_loaded_sessions == 2, sids[0] was LRU-evicted while sids[1] and sids[2] remain loaded.
    let info: ServerInfo = http
        .get(format!("{}/v1/info", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(info.loaded_sessions, 2);
    let evicted_snap: Session = http
        .get(format!("{}/v1/sessions/{}", server.base_url, sids[0]))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        !evicted_snap.loaded,
        "oldest idle session must be LRU-evicted"
    );

    // 3. Re-entrant open_session on an already-loaded Idle session applies modelId override.
    let reopen: OpenSessionResponse = http
        .post(format!("{}/v1/sessions/{}/open", server.base_url, sids[2]))
        .json(&OpenSessionRequest {
            model_id: Some("model-b".into()),
            ..Default::default()
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reopen.session.model.id, "model-b");

    // 4. Prefix resolution: unique prefix succeeds; common prefix `ses_` returns 409 ambiguous_prefix.
    let prefix = &sids[0].as_str()[..sids[0].as_str().len().saturating_sub(1)];
    let resolved: rpi_protocol::ResolveSessionPrefixResponse = http
        .get(format!(
            "{}/v1/sessions/resolve?prefix={prefix}",
            server.base_url
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resolved.session_id, sids[0]);

    let ambig = http
        .get(format!(
            "{}/v1/sessions/resolve?prefix=ses_",
            server.base_url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(ambig.status(), 409);
    let ambig_env: ApiErrorEnvelope = ambig.json().await.unwrap();
    assert_eq!(ambig_env.error.code, "ambiguous_prefix");

    // 5. Search query `q=` filters by title/cwd.
    let q_list: ListPage<Session> = http
        .get(format!("{}/v1/sessions?q=Session+2", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(q_list.data.len(), 1);
    assert_eq!(q_list.data[0].id, sids[1]);

    // 6. Export Markdown with secret redaction masks `sk-...`.
    let exported: rpi_protocol::ExportedSession = http
        .get(format!(
            "{}/v1/sessions/{}/export?format=markdown&redact=true",
            server.base_url, sids[0]
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(exported.content.contains("Session 1"));
    assert!(!exported.content.contains("sk-secret1234567890abcdef"));
    assert!(exported.content.contains("[REDACTED]"));

    // 7. Artifact raw & lines endpoints (text + 422 non_text_artifact for PNG).
    let art_dir = sessions.join(sids[0].as_str()).join("artifacts");
    std::fs::create_dir_all(&art_dir).unwrap();
    let text_art_id: rpi_protocol::ArtifactId = "art_testtext01".parse().unwrap();
    let img_art_id: rpi_protocol::ArtifactId = "art_testpng001".parse().unwrap();
    std::fs::write(
        art_dir.join(format!("{text_art_id}.txt")),
        b"line1\nline2\nline3\n",
    )
    .unwrap();
    std::fs::write(
        art_dir.join(format!("{img_art_id}.png")),
        b"\x89PNG\r\n\x1a\nfake",
    )
    .unwrap();

    let raw_resp = http
        .get(format!(
            "{}/v1/sessions/{}/artifacts/{}",
            server.base_url, sids[0], text_art_id
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(raw_resp.status(), 200);
    assert_eq!(raw_resp.text().await.unwrap(), "line1\nline2\nline3\n");

    let lines_page: rpi_protocol::ArtifactLinesPage = http
        .get(format!(
            "{}/v1/sessions/{}/artifacts/{}/lines?offset=2&limit=1",
            server.base_url, sids[0], text_art_id
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(lines_page.lines, vec!["line2"]);
    assert_eq!(lines_page.total_lines, 3);
    assert!(lines_page.has_more);

    let img_lines = http
        .get(format!(
            "{}/v1/sessions/{}/artifacts/{}/lines",
            server.base_url, sids[0], img_art_id
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(img_lines.status(), 422);
    let img_err: ApiErrorEnvelope = img_lines.json().await.unwrap();
    assert_eq!(img_err.error.code, "non_text_artifact");

    // 8. Repair & GC endpoints.
    let repair: rpi_protocol::RepairReport = http
        .post(format!("{}/v1/sessions/repair", server.base_url))
        .json(&rpi_protocol::RepairTarget::One {
            session_id: sids[0].clone(),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(repair.scanned, 1);

    let gc: rpi_protocol::GcReport = http
        .post(format!("{}/v1/sessions/gc", server.base_url))
        .json(&rpi_protocol::GcOptions {
            dry_run: true,
            ..Default::default()
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(gc.dry_run);

    server.stop().await;
}

// =============================================================================
// Scenario 10: Context Observability (Online & Unloaded Lock-Free Equivalence),
// Cache-Aware Pruning + `context.pruned` SSE, OpenAPI Schemas, and HTTP 422 `context_overflow`
// =============================================================================

#[tokio::test]
async fn scenario_10_context_observability_online_offline_prune_sse_and_422_context_overflow() {
    use rpi_ai::{StreamErrorKind, error::GenerationError};
    use rpi_protocol::{
        BudgetSource, CompactSessionRequest, ContextNodeStatus, ContextTrigger, ErrorType,
        PruneReason, PruneSessionRequest, PruneSessionResponse, SessionContextView, SessionStorage,
    };

    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().join("ws");
    let sessions = tmp.path().join("sessions");
    std::fs::create_dir_all(&workspace).unwrap();

    // Create a >500-byte file so tool output is eligible for manual cache-aware pruning.
    let big_content = "alpha-beta-gamma-delta-context-line\n".repeat(30);
    assert!(big_content.len() > 900);
    std::fs::write(workspace.join("notes.txt"), &big_content).unwrap();

    let scripts = vec![
        // Run 1, Step 1: invoke `bash` (`cat notes.txt`) so a non-file-read tool output >500B is produced.
        vec![
            ScriptStep::Event(AdapterEvent::BlockStart {
                index: 0,
                kind: BlockKind::ToolCall,
            }),
            ScriptStep::Event(AdapterEvent::BlockDelta {
                index: 0,
                delta: ContentDelta::ToolCall {
                    id: "call_cat_notes".into(),
                    name: "bash".into(),
                    arguments: r#"{"command":"cat notes.txt"}"#.into(),
                },
            }),
            ScriptStep::Event(AdapterEvent::BlockEnd {
                index: 0,
                replay: None,
            }),
            ScriptStep::Event(AdapterEvent::Usage(AiUsage {
                input_tokens: Some(420),
                output_tokens: Some(25),
                cache_read_tokens: Some(300),
                cache_write_tokens: Some(50),
                reasoning_tokens: None,
            })),
            ScriptStep::Event(AdapterEvent::Done {
                reason: StopReason::ToolUse,
            }),
        ],
        // Run 1, Step 2: final reply with provider-anchored usage + cache stats.
        vec![
            ScriptStep::Event(AdapterEvent::BlockStart {
                index: 0,
                kind: BlockKind::Text,
            }),
            ScriptStep::Event(AdapterEvent::BlockDelta {
                index: 0,
                delta: ContentDelta::Text("Read notes successfully.".into()),
            }),
            ScriptStep::Event(AdapterEvent::BlockEnd {
                index: 0,
                replay: None,
            }),
            ScriptStep::Event(AdapterEvent::Usage(AiUsage {
                input_tokens: Some(780),
                output_tokens: Some(18),
                cache_read_tokens: Some(400),
                cache_write_tokens: Some(0),
                reasoning_tokens: None,
            })),
            ScriptStep::Event(AdapterEvent::Done {
                reason: StopReason::Stop,
            }),
        ],
        // Run 2, Step 1: second turn so manual `/compact` has >=2 complete turns to compact.
        text_only_script(&["Second turn complete."], 830, 12),
        // Manual compaction fast-path -> ContextOverflow (triggers fallback to slow-path).
        vec![ScriptStep::Error(GenerationError::new(
            StreamErrorKind::ContextOverflow,
        ))],
        // Manual compaction slow-path -> ContextOverflow (surfaces HTTP 422 `context_overflow`).
        vec![ScriptStep::Error(GenerationError::new(
            StreamErrorKind::ContextOverflow,
        ))],
    ];

    let mut cfg = loopback_config(&workspace, &sessions);
    cfg.policy_ceiling.allow_full_access = true;
    let server = RunningServer::start(cfg, scripted_registry(scripts)).await;
    let http = reqwest::Client::new();

    // 1. Verify OpenAPI 3.1 document exposes `/context`, `/prune`, and all Phase 4 schemas.
    let openapi: Value = http
        .get(format!("{}/openapi.json", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        openapi["paths"]["/v1/sessions/{sessionId}/context"]["get"].is_object(),
        "GET /v1/sessions/{{sessionId}}/context must be registered in OpenAPI"
    );
    assert!(
        openapi["paths"]["/v1/sessions/{sessionId}/prune"]["post"].is_object(),
        "POST /v1/sessions/{{sessionId}}/prune must be registered in OpenAPI"
    );
    for schema_name in [
        "SessionContextView",
        "ContextBudgetView",
        "ContextBreakdownView",
        "ContextNodeView",
        "PruneSessionRequest",
        "PruneSessionResponse",
        "BudgetSource",
        "PruneReason",
        "ToolOriginKind",
    ] {
        assert!(
            openapi["components"]["schemas"][schema_name].is_object(),
            "missing OpenAPI schema `{schema_name}`"
        );
    }

    // 2. Create persisted session with full_access (so bash runs without manual approval pause).
    let created: Session = http
        .post(format!("{}/v1/sessions", server.base_url))
        .json(&CreateSessionRequest {
            cwd: Some(workspace.display().to_string()),
            persistence: Some(SessionStorage::Persisted),
            permissions: Some(PermissionsConfigDto {
                mode: PermissionModeDto::FullAccess,
                rules: Vec::new(),
            }),
            ..Default::default()
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sid = created.id;

    let sse_resp = http
        .get(format!("{}/v1/sessions/{sid}/events", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), 200);
    let mut sse = SseReader::new(sse_resp);
    let first_frame = sse.next_frame_timeout(Duration::from_secs(5)).await;
    assert_eq!(first_frame.event, "stream.connected");

    // Execute Run 1 (tool call + final answer) and Run 2.
    for prompt in ["Inspect notes.txt", "Follow-up turn"] {
        let run: Run = http
            .post(format!("{}/v1/sessions/{sid}/runs", server.base_url))
            .json(&StartRunRequest {
                input: Input::text(prompt),
                max_steps: Some(4),
                options: None,
            })
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let settled: Run = http
            .get(format!(
                "{}/v1/sessions/{sid}/runs/{}/wait?timeoutMs=5000",
                server.base_url, run.id
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(settled.status, RunStatus::Completed);
    }

    // 3. Inspect loaded `GET /v1/sessions/{sid}/context`.
    let ctx_before_prune: SessionContextView = http
        .get(format!("{}/v1/sessions/{sid}/context", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(ctx_before_prune.loaded);
    assert_eq!(ctx_before_prune.session_id, sid);
    assert_eq!(
        ctx_before_prune.budget.source,
        BudgetSource::ProviderAnchored
    );
    assert_eq!(ctx_before_prune.budget.context_window, Some(64_000));
    assert!(ctx_before_prune.prefix_hash.starts_with("sha256:"));
    assert!(ctx_before_prune.tools.total_count > 0);
    assert!(
        ctx_before_prune
            .nodes
            .iter()
            .any(|n| n.tool_name.as_deref() == Some("bash") && n.status == ContextNodeStatus::Full)
    );

    // 4. Manual prune (`protectRecentTokens: 0`) folds the >900B bash output, externalizes artifact,
    // and broadcasts `context.pruned` over SSE.
    let prune_resp: PruneSessionResponse = http
        .post(format!("{}/v1/sessions/{sid}/prune", server.base_url))
        .json(&PruneSessionRequest {
            protect_recent_tokens: Some(0),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(prune_resp.pruned_count, 1);
    assert!(prune_resp.saved_tokens > 0);

    let mut saw_pruned_sse = false;
    while !saw_pruned_sse {
        let frame = sse.next_frame_timeout(Duration::from_secs(5)).await;
        if let ServerEventPayload::ContextPruned {
            trigger,
            pruned_count,
            saved_tokens,
            ..
        } = frame.data.payload
        {
            assert_eq!(frame.event, "context.pruned");
            assert_eq!(trigger, ContextTrigger::Manual);
            assert_eq!(pruned_count, 1);
            assert_eq!(saved_tokens, prune_resp.saved_tokens);
            saw_pruned_sse = true;
        }
    }

    let ctx_live: SessionContextView = http
        .get(format!("{}/v1/sessions/{sid}/context", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(ctx_live.loaded);
    assert_eq!(ctx_live.budget.source, BudgetSource::Estimated);
    assert!(
        ctx_live.breakdown.tool_results < ctx_before_prune.breakdown.tool_results,
        "pruning must reduce tool_results token bucket"
    );
    let pruned_node = ctx_live
        .nodes
        .iter()
        .find(|n| n.tool_name.as_deref() == Some("bash"))
        .expect("bash tool_result node");
    assert_eq!(pruned_node.status, ContextNodeStatus::Pruned);
    assert_eq!(pruned_node.prune_reason, Some(PruneReason::Manual));
    assert!(
        pruned_node.artifact_id.is_some(),
        "non-read pruned tool output must externalize an artifact"
    );

    // 5. HTTP 422 `context_overflow` envelope when automatic compaction hits upstream window overflow.
    let overflow_resp = http
        .post(format!("{}/v1/sessions/{sid}/compact", server.base_url))
        .json(&CompactSessionRequest {
            summary: None,
            retained_from_item_id: None,
            instructions: Some("Focus on key notes".into()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(overflow_resp.status(), 422);
    let overflow_env: ApiErrorEnvelope = overflow_resp.json().await.unwrap();
    assert_eq!(overflow_env.error.code, "context_overflow");
    assert_eq!(
        overflow_env.error.error_type,
        ErrorType::InvalidRequestError
    );
    assert!(!overflow_env.error.retryable);

    // 6. Close session and verify lock-free offline `GET /v1/sessions/{sid}/context` equivalence
    // without spawning a `SessionOwner`.
    drop(sse);
    let close_res: CloseSessionResponse = http
        .post(format!("{}/v1/sessions/{sid}/close", server.base_url))
        .json(&CloseSessionRequest::default())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(close_res.closed);

    let ctx_offline: SessionContextView = http
        .get(format!("{}/v1/sessions/{sid}/context", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!ctx_offline.loaded);
    assert_eq!(ctx_offline.session_id, ctx_live.session_id);
    assert_eq!(ctx_offline.record_seq, ctx_live.record_seq);
    assert_eq!(ctx_offline.model_id, ctx_live.model_id);
    assert_eq!(ctx_offline.prefix_hash, ctx_live.prefix_hash);
    assert_eq!(ctx_offline.budget, ctx_live.budget);
    assert_eq!(ctx_offline.breakdown, ctx_live.breakdown);
    assert_eq!(ctx_offline.tools, ctx_live.tools);
    assert_eq!(ctx_offline.nodes, ctx_live.nodes);

    let after_offline_inspect: Session = http
        .get(format!("{}/v1/sessions/{sid}", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        !after_offline_inspect.loaded,
        "offline GET /context must remain strictly lock-free and never load SessionOwner"
    );

    server.stop().await;
}
