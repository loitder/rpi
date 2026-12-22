//! Phase 3 end-to-end acceptance tests for the four-layer context governance engine:
//! 1. Layer 1 Stage A (`32 KB / 400 lines` head & head+tail truncation, binary offloading,
//!    workspace `read` non-duplication, `read("artifact://art_*")` pagination & fail-closed guards).
//! 2. Layer 1 Stage B (`after_tool_batch` `96 KB` descending-size folding).
//! 3. Subdirectory `AGENTS.md` first-touch freezing into `ArtifactStore`, `<nested_instructions>`
//!    injection, same-window deduplication, and offline resilience after file deletion.
//! 4. Layer 2 Path A (`AnthropicContextEditing` hints) & Path B (`Superseded` + `Aged` batch Prune
//!    to 50% hysteresis stop line, `*/SKILL.md` & error protection, `context.pruned`, `checkout`
//!    invalidation).
//! 5. Layer 3 Cache-Safe fast path (with tool-call fallback to slow path), `Split-Run` 5-section
//!    compaction, `WorkingSet`, 4-block post-compaction rehydration (`4,096`-token nested cap),
//!    `inspect_offline` equivalence, and non-blocking manual `compact()`.
//! 6. Layer 4 unknown-window 2-level `ContextOverflow` recovery (independent of `model_retries`
//!    and `max_steps`) and hard circuit breaker with structured `ErrorCode::ContextOverflow` details.

mod common;

use rpi_agent::{AgentToolResult, DynamicTool, RegisteredTool};
use rpi_ai::{
    ApiKind, Auth, BlockKind, Client, ContentDelta, Message, Model, ProviderOptions, StopReason,
    StreamErrorKind, Usage as AiUsage, UserContent,
    api::scripted::{ScriptStep, ScriptedAdapter},
    error::GenerationError,
    stream::AdapterEvent,
};
use rpi_harness::{
    ApprovalChannel, ApprovalMode, ApprovalOptions, Extension, Runtime, SessionError,
    SessionOptions, SessionPersistence, StoreError, WorkspaceOptions, context::inspect_offline,
};
use rpi_protocol::{
    BudgetSource, ContextNodeStatus, ContextTrigger, ErrorCode, Input, Item, ItemStatus,
    PruneReason, PruneSessionRequest, RunStatus, ServerEventPayload, SessionId, TreeNodeKind,
};
use rpi_session::SessionStore;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::sync::Notify;

fn tool_calls_step(calls: &[(&str, &str, Value)], in_tok: Option<u64>) -> Vec<ScriptStep> {
    let mut events = Vec::new();
    for (index, (id, name, arguments)) in calls.iter().enumerate() {
        events.extend([
            ScriptStep::Event(AdapterEvent::BlockStart {
                index,
                kind: BlockKind::ToolCall,
            }),
            ScriptStep::Event(AdapterEvent::BlockDelta {
                index,
                delta: ContentDelta::ToolCall {
                    id: (*id).into(),
                    name: (*name).into(),
                    arguments: arguments.to_string(),
                },
            }),
            ScriptStep::Event(AdapterEvent::BlockEnd {
                index,
                replay: None,
            }),
        ]);
    }
    if let Some(input_tokens) = in_tok {
        events.push(ScriptStep::Event(AdapterEvent::Usage(AiUsage {
            input_tokens: Some(input_tokens),
            output_tokens: Some(32),
            cache_read_tokens: None,
            cache_write_tokens: None,
            reasoning_tokens: None,
        })));
    }
    events.push(ScriptStep::Event(AdapterEvent::Done {
        reason: StopReason::ToolUse,
    }));
    events
}

fn text_step(reply: &str, in_tok: Option<u64>) -> Vec<ScriptStep> {
    let mut events = vec![
        ScriptStep::Event(AdapterEvent::BlockStart {
            index: 0,
            kind: BlockKind::Text,
        }),
        ScriptStep::Event(AdapterEvent::BlockDelta {
            index: 0,
            delta: ContentDelta::Text(reply.into()),
        }),
        ScriptStep::Event(AdapterEvent::BlockEnd {
            index: 0,
            replay: None,
        }),
    ];
    if let Some(input_tokens) = in_tok {
        events.push(ScriptStep::Event(AdapterEvent::Usage(AiUsage {
            input_tokens: Some(input_tokens),
            output_tokens: Some(24),
            cache_read_tokens: None,
            cache_write_tokens: None,
            reasoning_tokens: None,
        })));
    }
    events.push(ScriptStep::Event(AdapterEvent::Done {
        reason: StopReason::Stop,
    }));
    events
}

fn overflow_step() -> Vec<ScriptStep> {
    let mut err = GenerationError::new(StreamErrorKind::ContextOverflow);
    err.status = Some(400);
    err.diagnostic = Some("prompt is too long: maximum context length exceeded".into());
    vec![ScriptStep::Error(err)]
}

fn build_client(
    api: ApiKind,
    model_id: &str,
    context_window: Option<u64>,
    max_output_tokens: Option<u64>,
    scripts: Vec<Vec<ScriptStep>>,
) -> (Client, Model, ScriptedAdapter) {
    let adapter = ScriptedAdapter::new(api, scripts);
    let mut model = Model::new("offline", model_id, api);
    model.capabilities.tool_calling = true;
    model.capabilities.reasoning = true;
    model.capabilities.image_input = true;
    model.context_window = context_window;
    model.max_output_tokens = max_output_tokens;
    let client = Client::builder()
        .provider(ProviderOptions::new(
            "offline",
            "http://localhost/v1",
            Auth::None,
        ))
        .model(model.clone())
        .adapter(adapter.clone())
        .build()
        .unwrap();
    (client, model, adapter)
}

fn extract_user_texts(messages: &[Message]) -> String {
    let mut buf = String::new();
    for msg in messages {
        if let Message::User(u) = msg {
            for part in &u.content {
                if let UserContent::Text(t) = part {
                    buf.push_str(t);
                    buf.push('\n');
                }
            }
        }
    }
    buf
}

// =============================================================================
// Scenario 1: Layer 1 Stage A (`32 KB / 400 lines` head & head+tail truncation)
//             + `read("artifact://art_*")` pagination + fail-closed security
// =============================================================================

#[tokio::test]
async fn layer1_stage_a_truncation_closed_loop_artifact_pagination_and_fail_closed_security() {
    let root = tempfile::tempdir().unwrap();
    let store_root = root.path().join("sessions");

    // 600 numbered lines (~54 KB > 32 KB and > 400 lines).
    let mut file_lines = String::new();
    for idx in 1..=600 {
        file_lines.push_str(&format!(
            "LINE_{idx:04}: workspace source payload padding for deterministic Stage A bounds check\n"
        ));
    }
    std::fs::write(root.path().join("large.rs"), &file_lines).unwrap();

    // Extension tool returning a binary PNG media payload to verify binary offloading & NonText notice.
    let png_bytes: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3, 4];
    let png_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, png_bytes);
    let binary_tool: RegisteredTool = DynamicTool::new(
        rpi_ai::Tool {
            name: "capture_screenshot".into(),
            description: "Returns a binary PNG screenshot".into(),
            parameters: json!({"type": "object", "properties": {}}),
        },
        move |_, _| {
            let data = png_b64.clone();
            Box::pin(async move {
                Ok(AgentToolResult {
                    content: String::new(),
                    details: Some(json!({
                        "content": [
                            { "type": "image", "mimeType": "image/png", "data": data }
                        ]
                    })),
                    ..Default::default()
                })
            })
        },
    )
    .into();
    let mut ext = Extension::new("media-ext");
    ext.tools.push(binary_tool);

    // Run 1: read large.rs (head-keep, zero artifact), bash cat large.rs + trailing error stack
    //        (head 40% + tail 60% + dynamic art_*), and capture_screenshot (binary offloaded to dynamic art_*).
    let (client, model, adapter) = build_client(
        ApiKind::OpenAiChat,
        "stage-a-model",
        Some(200_000),
        Some(8_192),
        vec![
            tool_calls_step(
                &[
                    ("c_read", "read", json!({"path": "large.rs"})),
                    (
                        "c_bash",
                        "bash",
                        json!({"command": "cat large.rs; echo 'FATAL_STACK_TRACE: E0502 at owner.rs:412'"}),
                    ),
                    ("c_bin", "capture_screenshot", json!({})),
                ],
                None,
            ),
            text_step("Run 1 done.", None),
        ],
    );

    let mut ws = WorkspaceOptions::new(root.path());
    ws.permissions.mode = ApprovalMode::Auto;
    ws.extensions.push(ext.clone());
    // Allow our benign `cat large.rs` & extension tool in headless Auto mode while keeping
    // standard path/artifact guards active!
    ws.permissions.rules.push(rpi_policy::RuleConfig {
        id: "allow-benign-bash-and-ext".into(),
        effect: rpi_policy::PolicyDecision::Allow,
        priority: 0,
        tool: Some(rpi_policy::StringOrVec::Many(vec![
            "shell_exec".into(),
            "capture_screenshot".into(),
        ])),
        path_glob: None,
        command_prefix: Vec::new(),
        command_regex: None,
        external_directory: None,
        host_glob: None,
        mcp_server: None,
        mcp_tool: None,
        modes: Vec::new(),
        reason: None,
    });

    let runtime = Runtime::new();
    let sid = SessionId::try_new("ses_stagea01").unwrap();
    let handle = runtime
        .create_session(SessionOptions {
            session_id: Some(sid.clone()),
            persistence: SessionPersistence::Persisted {
                store_root: store_root.clone(),
            },
            workspace: ws.clone(),
            approval: ApprovalOptions {
                channel: ApprovalChannel::Disabled,
                timeout: None,
            },
            ..SessionOptions::new(client, model)
        })
        .await
        .unwrap();

    let run1 = handle.submit(Input::from("run stage a")).await.unwrap();
    let completed1 = handle.wait(&run1.id).await.unwrap();
    assert_eq!(completed1.status, RunStatus::Completed);
    assert_eq!(adapter.calls(), 2);

    let items1 = handle.snapshot().items;
    let find_tool1 = |cid: &str| -> &Item {
        items1
            .iter()
            .find(|item| matches!(item, Item::ToolCall { call_id, .. } if call_id == cid))
            .unwrap_or_else(|| panic!("missing tool call {cid}"))
    };

    // 1. Workspace `read` is head-truncated, has NO redundant artifact, and omits line 600.
    match find_tool1("c_read") {
        Item::ToolCall {
            status: ItemStatus::Completed,
            artifact_id,
            output: Some(parts),
            ..
        } => {
            assert!(
                artifact_id.is_none(),
                "workspace read must never duplicate workspace files into ArtifactStore"
            );
            let text = format!("{parts:?}");
            assert!(text.contains("LINE_0001:"));
            assert!(text.contains("[truncated:"));
            assert!(!text.contains("LINE_0600:"));
        }
        other => panic!("unexpected c_read item: {other:?}"),
    }

    // 2. `bash` output is head-40% + tail-60% truncated, preserves BOTH LINE_0001 AND trailing
    //    FATAL_STACK_TRACE, and stores full text in a session `art_*` artifact.
    let bash_art_id = match find_tool1("c_bash") {
        Item::ToolCall {
            status: ItemStatus::Completed,
            artifact_id: Some(art_id),
            output: Some(parts),
            ..
        } => {
            let text = format!("{parts:?}");
            assert!(text.contains("LINE_0001:"), "must keep head 40%");
            assert!(
                text.contains("FATAL_STACK_TRACE: E0502 at owner.rs:412"),
                "must keep tail 60% error stack: {text}"
            );
            assert!(text.contains(&format!("artifact://{art_id}")));
            art_id.clone()
        }
        other => panic!("unexpected c_bash item: {other:?}"),
    };

    // 3. Binary tool payload was offloaded to a binary media `art_*` artifact.
    let bin_art_id = match find_tool1("c_bin") {
        Item::ToolCall {
            status: ItemStatus::Completed,
            artifact_id: Some(art_id),
            ..
        } => {
            let blob = handle.read_artifact_bytes(art_id).await.unwrap();
            assert_eq!(blob.bytes, png_bytes);
            art_id.clone()
        }
        other => panic!("unexpected c_bin item: {other:?}"),
    };

    // Reopen session for Run 2 to exercise closed-loop `read(path="artifact://<bash_art_id>", offset, limit)`,
    // non-text notice on `artifact://<bin_art_id>`, and fail-closed red-team attempts!
    handle.close().await.unwrap();
    let (client2, model2, _) = build_client(
        ApiKind::OpenAiChat,
        "stage-a-model",
        Some(200_000),
        Some(8_192),
        vec![
            tool_calls_step(
                &[
                    (
                        "c_page",
                        "read",
                        json!({"path": format!("artifact://{bash_art_id}"), "offset": 250, "limit": 10}),
                    ),
                    (
                        "c_non_text",
                        "read",
                        json!({"path": format!("artifact://{bin_art_id}"), "offset": 1, "limit": 10}),
                    ),
                    (
                        "c_write_art",
                        "write",
                        json!({"path": format!("artifact://{bash_art_id}"), "content": "overwrite"}),
                    ),
                    (
                        "c_grep_art",
                        "grep",
                        json!({"pattern": "LINE", "path": format!("artifact://{bash_art_id}")}),
                    ),
                    (
                        "c_bad_art",
                        "read",
                        json!({"path": "artifact://art_../etc/passwd"}),
                    ),
                ],
                None,
            ),
            text_step("Stage A verified.", None),
        ],
    );

    let handle2 = runtime
        .open_session(
            SessionOptions {
                workspace: ws,
                approval: ApprovalOptions {
                    channel: ApprovalChannel::Disabled,
                    timeout: None,
                },
                ..SessionOptions::new(client2, model2)
            },
            store_root.join(sid.as_str()),
        )
        .await
        .unwrap();

    let run2 = handle2
        .submit(Input::from("paginate artifact"))
        .await
        .unwrap();
    assert_eq!(
        handle2.wait(&run2.id).await.unwrap().status,
        RunStatus::Completed
    );

    let items2 = handle2.snapshot().items;
    let find_tool = |cid: &str| -> &Item {
        items2
            .iter()
            .find(|item| matches!(item, Item::ToolCall { call_id, .. } if call_id == cid))
            .unwrap_or_else(|| panic!("missing tool call {cid}"))
    };

    // 4. `read(path="artifact://<bash_art_id>", offset=250, limit=10)` succeeded in headless Auto mode
    //    and returned exact 10 lines (250..=259, offset by bash's 2-line `exit_code`/`stdout:` header) + pagination footer!
    match find_tool("c_page") {
        Item::ToolCall {
            status: ItemStatus::Completed,
            is_error: Some(false),
            output: Some(parts),
            ..
        } => {
            let text = format!("{parts:?}");
            assert!(text.contains("LINE_0248:"), "unexpected page: {text}");
            assert!(text.contains("LINE_0257:"), "unexpected page: {text}");
            assert!(!text.contains("LINE_0258:"), "unexpected page: {text}");
            assert!(
                text.contains("showing lines 250-259 of ")
                    && text.contains("; continue with offset 260"),
                "unexpected pagination footer: {text}"
            );
        }
        other => panic!("unexpected c_page item: {other:?}"),
    }

    // 5. `read(path="artifact://<bin_art_id>")` returns a clean non-text binary media notice.
    match find_tool("c_non_text") {
        Item::ToolCall {
            status: ItemStatus::Completed,
            is_error: Some(false),
            output: Some(parts),
            ..
        } => {
            let text = format!("{parts:?}");
            assert!(text.contains("non-text binary media artifact"));
        }
        other => panic!("unexpected c_non_text item: {other:?}"),
    }

    // 6. Non-`read` tools and malformed `artifact://` URIs strictly Fail-Closed (Denied in headless Auto)!
    for blocked_id in ["c_write_art", "c_grep_art", "c_bad_art"] {
        match find_tool(blocked_id) {
            Item::ToolCall {
                status, is_error, ..
            } => {
                assert!(
                    *status == ItemStatus::Denied || *is_error == Some(true),
                    "{blocked_id} must fail closed, got status={status:?} is_error={is_error:?}"
                );
            }
            other => panic!("unexpected {blocked_id}: {other:?}"),
        }
    }

    runtime.shutdown().await.unwrap();
}

// =============================================================================
// Scenario 2: Layer 1 Stage B (`after_tool_batch` `96 KB` descending-size folding)
// =============================================================================

#[tokio::test]
async fn layer1_stage_b_five_tool_batch_folds_largest_first_under_96kb() {
    let root = tempfile::tempdir().unwrap();

    // 5 files/outputs, each individually <= 32 KB (under Stage A 32 KB & <= 400 lines),
    // totaling 18 KB + 31 KB + 24 KB + 30 KB + 28 KB = 131 KB (> 96 KB = 98,304 B).
    let make_payload = |tag: &str, target_bytes: usize| -> String {
        let mut s = String::with_capacity(target_bytes + 128);
        let mut line_no = 1;
        while s.len() + 100 <= target_bytes {
            s.push_str(&format!("{tag}_LINE_{line_no:03}: {:x<76}\n", ""));
            line_no += 1;
        }
        if s.len() < target_bytes {
            let rem = target_bytes - s.len() - 1;
            s.push_str(&"z".repeat(rem));
            s.push('\n');
        }
        assert!(
            s.lines().count() < 380,
            "must stay under Stage A 400-line cap"
        );
        assert!(s.len() <= 32 * 1024, "must stay under Stage A 32 KB cap");
        s
    };

    let payloads = [
        ("b1.log", make_payload("B1", 18_000)),
        ("b2.log", make_payload("B2", 31_000)), // Largest -> folded 1st
        ("b3.log", make_payload("B3", 24_000)),
        ("b4.log", make_payload("B4", 30_000)), // 2nd largest -> folded 2nd
        ("b5.log", make_payload("B5", 28_000)), // Remaining total ~74 KB <= 96 KB -> untouched!
    ];
    for (name, body) in &payloads {
        std::fs::write(root.path().join(name), body).unwrap();
    }

    let (client, model, adapter) = build_client(
        ApiKind::OpenAiChat,
        "stage-b-model",
        Some(200_000),
        Some(8_192),
        vec![
            tool_calls_step(
                &[
                    ("t1", "bash", json!({"command": "cat b1.log"})),
                    ("t2", "bash", json!({"command": "cat b2.log"})),
                    ("t3", "bash", json!({"command": "cat b3.log"})),
                    ("t4", "bash", json!({"command": "cat b4.log"})),
                    ("t5", "bash", json!({"command": "cat b5.log"})),
                ],
                None,
            ),
            text_step("Batch folded cleanly.", None),
        ],
    );

    let mut ws = WorkspaceOptions::new(root.path());
    ws.permissions.mode = ApprovalMode::FullAccess;

    let runtime = Runtime::new();
    let handle = runtime
        .create_session(SessionOptions {
            workspace: ws,
            ..SessionOptions::new(client, model)
        })
        .await
        .unwrap();

    let run = handle.submit(Input::from("inspect 5 logs")).await.unwrap();
    assert_eq!(
        handle.wait(&run.id).await.unwrap().status,
        RunStatus::Completed
    );

    // Inspect the exact 5 ToolResult messages sent to the model in Step 2.
    let step2_reqs = adapter.requests();
    let tool_msgs: Vec<&rpi_ai::ToolResultMessage> = step2_reqs[1]
        .context
        .messages
        .iter()
        .filter_map(|m| match m {
            Message::ToolResult(tr) => Some(tr),
            _ => None,
        })
        .collect();
    assert_eq!(tool_msgs.len(), 5);

    let total_step_bytes: usize = tool_msgs.iter().map(|m| m.content.len()).sum();
    assert!(
        total_step_bytes <= 96 * 1024,
        "total batch tool bytes ({total_step_bytes}) must be capped <= 98,304"
    );

    // t2 (31 KB) and t4 (30 KB) MUST be folded to ~2 KB preview + artifact:// pointer.
    assert!(
        tool_msgs[1].content.contains("[step-budget folded:")
            && tool_msgs[1].content.contains("artifact://art_")
            && tool_msgs[1].content.len() < 3_000,
        "largest output t2 must be folded: len={}",
        tool_msgs[1].content.len()
    );
    assert!(
        tool_msgs[3].content.contains("[step-budget folded:")
            && tool_msgs[3].content.contains("artifact://art_")
            && tool_msgs[3].content.len() < 3_000,
        "2nd largest output t4 must be folded: len={}",
        tool_msgs[3].content.len()
    );

    // t1 (18 KB), t3 (24 KB), and t5 (28 KB) MUST remain 100% untouched!
    for (msg_idx, payload_idx) in [(0, 0), (2, 2), (4, 4)] {
        assert!(
            tool_msgs[msg_idx]
                .content
                .contains(&payloads[payload_idx].1)
                && !tool_msgs[msg_idx].content.contains("[step-budget folded:"),
            "smaller output t{} must remain unfolded",
            msg_idx + 1
        );
    }

    let ctx_view = handle.context_view().await.unwrap();
    let tr_nodes: Vec<_> = ctx_view
        .nodes
        .iter()
        .filter(|n| n.node_kind == TreeNodeKind::ToolResult)
        .collect();
    assert_eq!(tr_nodes.len(), 5);
    assert_eq!(tr_nodes[0].status, ContextNodeStatus::Full);
    assert_eq!(tr_nodes[1].status, ContextNodeStatus::Truncated);
    assert!(tr_nodes[1].artifact_id.is_some());
    assert_eq!(tr_nodes[2].status, ContextNodeStatus::Full);
    assert_eq!(tr_nodes[3].status, ContextNodeStatus::Truncated);
    assert!(tr_nodes[3].artifact_id.is_some());
    assert_eq!(tr_nodes[4].status, ContextNodeStatus::Full);

    runtime.shutdown().await.unwrap();
}

// =============================================================================
// Scenario 3: Subdirectory `AGENTS.md` first-touch freeze, `<nested_instructions>`
//             deduplication, and offline resilience after workspace file deletion
// =============================================================================

#[tokio::test]
async fn nested_agents_md_first_touch_freezes_artifact_deduplicates_and_survives_deletion() {
    let root = tempfile::tempdir().unwrap();
    let store_root = root.path().join("sessions");
    let ws_dir = root.path().join("repo");
    let sub_dir = ws_dir.join("crates/sub");
    std::fs::create_dir_all(&sub_dir).unwrap();
    std::fs::write(ws_dir.join("AGENTS.md"), "Root project rule.").unwrap();
    std::fs::write(
        sub_dir.join("AGENTS.md"),
        "Subcrate invariant: always sync_data before emitting events.",
    )
    .unwrap();
    std::fs::write(sub_dir.join("lib.rs"), "pub fn run() -> u32 { 1 }\n").unwrap();

    let (client, model, adapter) = build_client(
        ApiKind::OpenAiChat,
        "nested-agents-model",
        Some(128_000),
        Some(4_096),
        vec![
            // Step 1: touch crates/sub/lib.rs for the first time -> freezes crates/sub/AGENTS.md.
            tool_calls_step(
                &[("r1", "read", json!({"path": "crates/sub/lib.rs"}))],
                None,
            ),
            // Step 2: touch crates/sub/lib.rs a second time -> must NOT re-inject duplicate tag.
            tool_calls_step(
                &[(
                    "e1",
                    "edit",
                    json!({"path": "crates/sub/lib.rs", "old_text": "1", "new_text": "2"}),
                )],
                None,
            ),
            text_step("Updated subcrate cleanly.", None),
        ],
    );

    let mut ws = WorkspaceOptions::new(&ws_dir);
    ws.permissions.mode = ApprovalMode::FullAccess;
    let sid = SessionId::try_new("ses_nested01").unwrap();

    let runtime = Runtime::new();
    let handle = runtime
        .create_session(SessionOptions {
            session_id: Some(sid.clone()),
            persistence: SessionPersistence::Persisted {
                store_root: store_root.clone(),
            },
            workspace: ws,
            ..SessionOptions::new(client.clone(), model.clone())
        })
        .await
        .unwrap();

    let run = handle.submit(Input::from("update subcrate")).await.unwrap();
    assert_eq!(
        handle.wait(&run.id).await.unwrap().status,
        RunStatus::Completed
    );

    let reqs = adapter.requests();
    // Step 1 request: before touching `crates/sub/lib.rs`, subcrate AGENTS.md is NOT in system or messages.
    let step1_sys: String = reqs[0]
        .context
        .system
        .iter()
        .map(|b| b.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(step1_sys.contains("Root project rule."));
    assert!(!step1_sys.contains("Subcrate invariant"));
    assert!(!extract_user_texts(&reqs[0].context.messages).contains("<nested_instructions"));

    // Step 2 & Step 3 requests: `<nested_instructions path="crates/sub/AGENTS.md" ...>` injected EXACTLY ONCE!
    let step3_users = extract_user_texts(&reqs[2].context.messages);
    let occurrences = step3_users
        .matches("<nested_instructions path=\"crates/sub/AGENTS.md\"")
        .count();
    assert_eq!(
        occurrences, 1,
        "subdirectory AGENTS.md must be injected once and deduplicated across subsequent touches: {step3_users}"
    );
    assert!(step3_users.contains("Subcrate invariant: always sync_data before emitting events."));

    // Delete `crates/sub/AGENTS.md` from disk; both online `context_view()` and lock-free
    // `inspect_offline()` must still read the frozen copy from `ArtifactStore`!
    std::fs::remove_file(sub_dir.join("AGENTS.md")).unwrap();
    let online_view = handle.context_view().await.unwrap();
    handle.close().await.unwrap();

    let store = SessionStore::new(&store_root);
    let state = store.read_state(&sid).unwrap();
    let artifacts = store.artifacts(&sid);
    let offline_view = inspect_offline(
        &state,
        &artifacts,
        &rpi_harness::ContextOptions::default(),
        Some(&model),
    )
    .unwrap();

    assert_eq!(offline_view.prefix_hash, online_view.prefix_hash);
    assert_eq!(offline_view.breakdown, online_view.breakdown);

    runtime.shutdown().await.unwrap();
}

// =============================================================================
// Scenario 4: Layer 2 Path B (`Superseded` + `Aged` batch Prune to 50% target,
//             `SKILL.md` & error protection, `context.pruned`, `checkout` rewind)
//             and Path A (`AnthropicContextEditing` hints)
// =============================================================================

#[tokio::test]
async fn layer2_batch_prune_tiers_protections_checkout_invalidation_and_anthropic_path_a() {
    let root = tempfile::tempdir().unwrap();
    let ws_dir = root.path().join("ws");
    let skill_dir = ws_dir.join(".agents/skills/demo");
    std::fs::create_dir_all(&skill_dir).unwrap();

    // Skill file (`*/SKILL.md` -> protected by Rule 5).
    let skill_body = format!(
        "---\nname: demo\ndescription: Demo skill\n---\n{}",
        "Skill guidance line for protection rule check.\n".repeat(60)
    );
    std::fs::write(skill_dir.join("SKILL.md"), &skill_body).unwrap();

    // Source file read in Step 1 and edited in Step 2 -> Step 1 read becomes Tier 1 `Superseded` (~2,200 tok)!
    let mut src_body = String::from("pub fn header() -> usize { 1 }\n");
    src_body.push_str(&"// source code padding line for superseded prune tier\n".repeat(145));
    std::fs::write(ws_dir.join("target.rs"), &src_body).unwrap();

    // Two aged dynamic logs: `build1.log` (~2,500 tok, pruned in Tier 2) and `build2.log` (~2,500 tok,
    // left `Full` because pruning `target.rs` + `build1.log` crosses below the 50% hysteresis stop line!).
    let aged_log_1 = "AGED_BUILD_ONE: compiling dependency crate with diagnostics...\n".repeat(140);
    let aged_log_2 = "AGED_BUILD_TWO: linking test binary with symbols...\n".repeat(165);
    std::fs::write(ws_dir.join("build1.log"), &aged_log_1).unwrap();
    std::fs::write(ws_dir.join("build2.log"), &aged_log_2).unwrap();

    // Error output in Step 3 (`exit 1`, > 600 bytes) -> protected by Rule 2 (within last 5 steps)!
    let err_log = "RECENT_COMPILER_ERROR: unresolved import `foo::bar`\n".repeat(20);
    std::fs::write(ws_dir.join("err.log"), &err_log).unwrap();

    // Recent tail activity in Step 4 & Step 5 (protected by thermal window & last 2 steps).
    let tail_log = "RECENT_TAIL_ACTIVITY: running verification...\n".repeat(45);
    std::fs::write(ws_dir.join("tail.log"), &tail_log).unwrap();

    // Window: context_window = 22,000, max_output = 2,000 -> safety = 4,000 -> usable = 16,000.
    // prune_at (65%) = 10,400, prune_target (50%) = 8,000.
    // Pre-Step-6 total is ~12,200 (>= 10,400):
    // - Tier 1 `target.rs` saves ~2,200 -> ~10,000 (> 8,000, continues to Tier 2!)
    // - Tier 2 `build1.log` saves ~2,500 -> ~7,500 (<= 8,000, hits 50% stop line and STOPS, leaving `build2.log` Full!).
    let (client, model, _) = build_client(
        ApiKind::OpenAiChat,
        "prune-model",
        Some(22_000),
        Some(2_000),
        vec![
            // Step 1: read SKILL.md + read target.rs
            tool_calls_step(
                &[
                    (
                        "s_skill",
                        "read",
                        json!({"path": ".agents/skills/demo/SKILL.md"}),
                    ),
                    ("s_read_old", "read", json!({"path": "target.rs"})),
                ],
                None,
            ),
            // Step 2: edit target.rs (supersedes s_read_old!) + bash cat build1.log + bash cat build2.log
            tool_calls_step(
                &[
                    (
                        "s_edit",
                        "edit",
                        json!({
                            "path": "target.rs",
                            "old_text": "pub fn header() -> usize { 1 }",
                            "new_text": "pub fn header() -> usize { 2 }"
                        }),
                    ),
                    ("s_aged_1", "bash", json!({"command": "cat build1.log"})),
                    ("s_aged_2", "bash", json!({"command": "cat build2.log"})),
                ],
                None,
            ),
            // Step 3: failing bash command (`is_error = true`, protected within last 5 steps!)
            tool_calls_step(
                &[(
                    "s_recent_err",
                    "bash",
                    json!({"command": "cat err.log >&2; exit 1"}),
                )],
                None,
            ),
            // Step 4: recent step 1 before head
            tool_calls_step(
                &[("s_tail1", "bash", json!({"command": "cat tail.log"}))],
                None,
            ),
            // Step 5: recent step 2 -> after Step 5 settles, Step 6's `PrepareStep` crosses 65% and prunes!
            tool_calls_step(
                &[("s_tail2", "bash", json!({"command": "cat tail.log"}))],
                None,
            ),
            text_step("Pruned and completed.", None),
        ],
    );

    let mut ws = WorkspaceOptions::new(&ws_dir);
    ws.permissions.mode = ApprovalMode::FullAccess;
    ws.context.prune_protect_recent_tokens = Some(1_500);
    ws.context.prune_min_reclaim_tokens = Some(1_000);
    ws.context.auto_compact = false;

    let runtime = Runtime::new();
    let handle = runtime
        .create_session(SessionOptions {
            workspace: ws,
            ..SessionOptions::new(client, model)
        })
        .await
        .unwrap();

    let mut events = handle.subscribe();
    let run = handle
        .submit(Input::from("drive layer 2 prune"))
        .await
        .unwrap();
    assert_eq!(
        handle.wait(&run.id).await.unwrap().status,
        RunStatus::Completed
    );

    // Verify `ServerEventPayload::ContextPruned` was emitted with `ContextTrigger::Auto`.
    let mut prune_events = Vec::new();
    while let Ok(ev) = events.try_recv() {
        if let ServerEventPayload::ContextPruned {
            anchor_item_id,
            trigger,
            pruned_count,
            saved_tokens,
        } = ev.payload
        {
            prune_events.push((anchor_item_id, trigger, pruned_count, saved_tokens));
        }
    }
    assert!(
        !prune_events.is_empty(),
        "crossing 65% soft watermark must emit context.pruned"
    );
    let (anchor_id, trigger, pruned_count, saved_tokens) = &prune_events[0];
    assert_eq!(*trigger, ContextTrigger::Auto);
    assert_eq!(
        *pruned_count, 2,
        "must prune Tier 1 Superseded + first Tier 2 Aged and stop at 50% hysteresis target line"
    );
    assert!(*saved_tokens >= 3_500);

    let view = handle.context_view().await.unwrap();
    let tr_nodes: Vec<_> = view
        .nodes
        .iter()
        .filter(|n| n.node_kind == TreeNodeKind::ToolResult)
        .collect();
    // 1. SKILL.md read MUST remain `Full` (Rule 5 protection).
    let skill_node = tr_nodes[0];
    assert_eq!(
        skill_node.status,
        ContextNodeStatus::Full,
        "*/SKILL.md read must never be pruned"
    );

    // 2. Old `read("target.rs")` MUST be `Pruned` with `PruneReason::Superseded` and `artifact_id == None`.
    let superseded_node = tr_nodes[1];
    assert_eq!(superseded_node.status, ContextNodeStatus::Pruned);
    assert_eq!(superseded_node.prune_reason, Some(PruneReason::Superseded));
    assert!(
        superseded_node.artifact_id.is_none(),
        "Superseded workspace read must not write redundant artifact"
    );

    // 3. First aged `bash("cat build1.log")` MUST be `Pruned` with `PruneReason::Aged` and `artifact_id.is_some()`,
    //    while second aged `bash("cat build2.log")` MUST remain `Full` (stopped at 50% hysteresis target line!).
    let aged_node_1 = tr_nodes[3];
    assert_eq!(aged_node_1.status, ContextNodeStatus::Pruned);
    assert_eq!(aged_node_1.prune_reason, Some(PruneReason::Aged));
    let aged_art = aged_node_1
        .artifact_id
        .as_ref()
        .expect("Aged bash output must be persisted into ArtifactStore before pruning");
    let aged_bytes = handle.read_artifact_bytes(aged_art).await.unwrap().bytes;
    assert!(String::from_utf8(aged_bytes).unwrap().contains(&aged_log_1));

    let aged_node_2 = tr_nodes[4];
    assert_eq!(
        aged_node_2.status,
        ContextNodeStatus::Full,
        "50% hysteresis stop line must avoid over-pruning newer aged output"
    );

    // 4. Recent failing `bash` (`s_recent_err`) MUST remain `Full` (Rule 2 error protection)!
    let err_node = tr_nodes[5];
    assert_eq!(
        err_node.status,
        ContextNodeStatus::Full,
        "recent error tool result within 5 steps must remain protected"
    );

    // 5. Rewinding (`checkout`) before `anchor_id` automatically invalidates the prune record!
    let pre_anchor_id = tr_nodes[4].item_id.clone();
    assert_ne!(&pre_anchor_id, anchor_id);
    handle.checkout(Some(pre_anchor_id)).await.unwrap();
    let rewound_view = handle.context_view().await.unwrap();
    assert!(
        rewound_view
            .nodes
            .iter()
            .all(|n| n.status != ContextNodeStatus::Pruned),
        "checkout before prune anchor must automatically restore unpruned nodes"
    );

    // 6. Path A: AnthropicMessages + `provider_context_editing = true` attaches server-side
    //    `AnthropicContextEditing` hints and does NOT run client-side auto-prune!
    let (anth_client, anth_model, anth_adapter) = build_client(
        ApiKind::AnthropicMessages,
        "claude-sonnet-4-5",
        Some(200_000),
        Some(8_192),
        vec![text_step("Anthropic ok.", None)],
    );
    let mut anth_ws = WorkspaceOptions::new(&ws_dir);
    anth_ws.context.provider_context_editing = true;
    let anth_handle = runtime
        .create_session(SessionOptions {
            workspace: anth_ws,
            ..SessionOptions::new(anth_client, anth_model)
        })
        .await
        .unwrap();
    let ar = anth_handle
        .submit(Input::from("hello claude"))
        .await
        .unwrap();
    anth_handle.wait(&ar.id).await.unwrap();
    let editing_hint = anth_adapter.requests()[0]
        .context
        .cache
        .anthropic_context_editing
        .expect("Path A must populate AnthropicContextEditing cache hint");
    assert_eq!(editing_hint.trigger_input_tokens, 111_675);
    assert_eq!(editing_hint.keep_tool_uses, 6);
    assert_eq!(editing_hint.clear_at_least_tokens, 20_000);
    assert_eq!(editing_hint.keep_thinking_turns, 2);

    runtime.shutdown().await.unwrap();
}

// =============================================================================
// Scenario 5: Layer 3 Fast-Path (with tool-call fallback to Slow-Path),
//             `Split-Run` 5-section summary, `WorkingSet`, 4-block rehydration
//             (`4,096`-token nested cap), `inspect_offline` equivalence, and
//             non-blocking manual `compact()`
// =============================================================================

#[tokio::test]
async fn layer3_split_run_fast_to_slow_fallback_four_block_rehydration_and_nonblocking_manual_compact()
 {
    let root = tempfile::tempdir().unwrap();
    let store_root = root.path().join("sessions");
    let ws_dir = root.path().join("proj");
    let sub_a = ws_dir.join("pkg_a");
    let sub_b = ws_dir.join("pkg_b");
    std::fs::create_dir_all(&sub_a).unwrap();
    std::fs::create_dir_all(&sub_b).unwrap();

    // `pkg_a/AGENTS.md` fits easily under 4,096 tokens; `pkg_b/AGENTS.md` exceeds 4,096 tokens
    // (~18 KB -> ~5,150 tokens) to verify Rehydration Block 3's 4,096-token budget cap (`omitted="budget_exceeded"`).
    std::fs::write(sub_a.join("AGENTS.md"), "pkg_a rule: keep handlers pure.").unwrap();
    std::fs::write(
        sub_b.join("AGENTS.md"),
        "pkg_b huge specification line for budget cap test.\n".repeat(360),
    )
    .unwrap();
    std::fs::write(sub_a.join("a.rs"), "pub fn a() -> u8 { 1 }\n").unwrap();
    std::fs::write(sub_b.join("b.rs"), "pub fn b() -> u8 { 1 }\n").unwrap();
    std::fs::write(
        ws_dir.join("chunk.txt"),
        "conversation history payload line for triggering 85% auto-compaction watermark.\n"
            .repeat(180),
    )
    .unwrap();

    let five_section_summary = "\
### 1. Goal & User Constraints
- Update `pkg_a/a.rs` and `pkg_b/b.rs` and verify post-compaction continuation.

### 2. Completed Work & Key Decisions
- Updated `pkg_a/a.rs` to return `2` and inspected `pkg_b/b.rs`.

### 3. Files & Symbols
- `pkg_a/a.rs` (`a`), `pkg_b/b.rs` (`b`)

### 4. Verified Results & Open Errors
- Initial edits applied cleanly.

### 5. Current Task & Next Steps
- **Current Active User Request (Split-Run)**: \"Refactor both packages in one multi-step run\"
- **Run Prefix Progress**: Completed `pkg_a` and `pkg_b` reads/edits.
- **Next**: Deliver final verification summary.";

    // Window: context_window = 24,000, max_output = 2,000 -> usable = 19,600, compact_at (85%) = 16,660.
    // Within a SINGLE Run ("Refactor both packages in one multi-step run"), Steps 1..=3 accumulate
    // > 16,660 tokens while `compact_keep_tokens = Some(3_000)` forces cutting INSIDE the active run
    // (`is_split_run == true`)!
    // When Layer 3 triggers before Step 4:
    // - Call #4 (Fast-Path summary attempt, `tools` non-empty): model mistakenly emits a `ToolCall`!
    // - Call #5 (Automatic fallback to Pre-Shrunk Slow Path, `tools` empty!): returns `five_section_summary`!
    // - Call #6 (Actual Step 4 inference on the 4-block rehydrated context!): returns final answer!
    let manual_barrier = Arc::new(Notify::new());
    let mut manual_summary_step = text_step(
        "### 1. Goal & User Constraints\n- Manual compact.\n### 2. Completed Work & Key Decisions\n- Done.\n### 3. Files & Symbols\n- `pkg_a/a.rs`\n### 4. Verified Results & Open Errors\n- All green.\n### 5. Current Task & Next Steps\n- Idle.",
        None,
    );
    manual_summary_step.insert(0, ScriptStep::Barrier(manual_barrier.clone()));

    let (client, model, adapter) = build_client(
        ApiKind::OpenAiChat,
        "compact-model",
        Some(24_000),
        Some(2_000),
        vec![
            tool_calls_step(
                &[
                    ("c1", "read", json!({"path": "pkg_a/a.rs"})),
                    (
                        "c2",
                        "edit",
                        json!({"path": "pkg_a/a.rs", "old_text": "1", "new_text": "2"}),
                    ),
                    ("c3", "bash", json!({"command": "cat chunk.txt"})),
                ],
                None,
            ),
            tool_calls_step(
                &[
                    ("c4", "read", json!({"path": "pkg_b/b.rs"})),
                    ("c5", "bash", json!({"command": "cat chunk.txt"})),
                ],
                None,
            ),
            tool_calls_step(&[("c6", "bash", json!({"command": "cat chunk.txt"}))], None),
            tool_calls_step(&[("bad_call", "ls", json!({}))], None),
            text_step(five_section_summary, None),
            text_step("Split-run compaction succeeded!", None),
            manual_summary_step,
        ],
    );

    let mut ws = WorkspaceOptions::new(&ws_dir);
    ws.permissions.mode = ApprovalMode::FullAccess;
    ws.context.auto_prune = false;
    ws.context.auto_compact = true;
    ws.context.compact_keep_recent_tokens = Some(2_500);

    let sid = SessionId::try_new("ses_compact01").unwrap();
    let runtime = Runtime::new();
    let handle = runtime
        .create_session(SessionOptions {
            session_id: Some(sid.clone()),
            persistence: SessionPersistence::Persisted {
                store_root: store_root.clone(),
            },
            workspace: ws.clone(),
            ..SessionOptions::new(client.clone(), model.clone())
        })
        .await
        .unwrap();

    let run = handle
        .submit(Input::from("Refactor both packages in one multi-step run"))
        .await
        .unwrap();
    let settled = handle.wait(&run.id).await.unwrap();
    assert_eq!(settled.status, RunStatus::Completed);
    assert_eq!(
        settled.output_text.as_deref(),
        Some("Split-run compaction succeeded!")
    );

    let reqs = adapter.requests();
    assert_eq!(reqs.len(), 6);
    // Request #3 (0-based) was Cache-Safe Fast-Path (`!tools.is_empty()`, same `system` prefix!).
    assert!(!reqs[3].context.tools.is_empty());
    assert_eq!(reqs[3].context.system, reqs[0].context.system);
    // Request #4 (0-based) was automatic fallback to Pre-Shrunk Slow Path (`tools.is_empty()`)
    // and carried the `Split-Run` dual-segment prompt!
    assert!(reqs[4].context.tools.is_empty());
    let slow_prompt = extract_user_texts(&reqs[4].context.messages);
    assert!(slow_prompt.contains("Split-Run"));
    assert!(slow_prompt.contains("Refactor both packages in one multi-step run"));

    // Request #5 (0-based, Step 4 post-compaction inference) MUST start with the 4-block rehydrated User message:
    // 1. `<compaction_checkpoint ... split_run="true">` + `## Working State (Auto-Tracked)`
    // 2. `<environment_context>`
    // 3. `<nested_instructions path="pkg_a/AGENTS.md" ...>` (full) AND
    //    `<nested_instructions path="pkg_b/AGENTS.md" ... omitted="budget_exceeded">` (> 4,096 tok cap!)
    let rehydrated = extract_user_texts(&reqs[5].context.messages);
    assert!(rehydrated.contains("<compaction_checkpoint"));
    assert!(rehydrated.contains("split_run=\"true\""));
    assert!(rehydrated.contains("## Working State (Auto-Tracked)"));
    assert!(rehydrated.contains("Modified files: pkg_a/a.rs"));
    assert!(rehydrated.contains("pkg_b/b.rs"));
    assert!(rehydrated.contains("<environment_context>"));
    assert!(rehydrated.contains("pkg_a rule: keep handlers pure."));
    assert!(
        rehydrated.contains("path=\"pkg_b/AGENTS.md\"")
            && rehydrated.contains("omitted=\"budget_exceeded\""),
        "nested instructions exceeding 4,096 tokens must degrade to omitted=\"budget_exceeded\" pointer: {rehydrated}"
    );

    // Verify `Item::Compaction` was committed and earlier nodes are marked `Compacted` (`tokens == 0`).
    let online_view = handle.context_view().await.unwrap();
    assert!(
        online_view
            .nodes
            .iter()
            .any(|n| n.status == ContextNodeStatus::Compacted && n.tokens == 0)
    );
    assert!(online_view.breakdown.compaction_summary > 0);

    // Test non-blocking manual `compact()` (`summary: None`):
    // While the 7th model call is paused at `manual_barrier`, read-only `context_view()` responds
    // immediately while mutating `submit()` returns `StoreError::Busy` (`409 session_busy`)!
    let compact_handle = handle.clone();
    let compact_task = tokio::spawn(async move {
        compact_handle
            .compact(Some("Keep package summary concise".into()), None, None)
            .await
    });

    tokio::time::timeout(Duration::from_secs(3), async {
        while adapter.calls() < 7 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("manual compaction should start model request without blocking owner");

    // Read-only `context_view()` succeeds immediately while manual compaction is in flight!
    let mid_compact_view = tokio::time::timeout(Duration::from_secs(1), handle.context_view())
        .await
        .expect("context_view must never block on manual compaction LLM call")
        .unwrap();
    assert_eq!(mid_compact_view.session_id, sid);

    // Concurrent `submit()` is strictly rejected with `Busy`!
    assert!(matches!(
        handle.submit(Input::from("concurrent work")).await,
        Err(SessionError::Store(StoreError::Busy { .. }))
    ));

    manual_barrier.notify_one();
    let (manual_item, _) = compact_task.await.unwrap().unwrap();
    assert!(matches!(manual_item, Item::Compaction { .. }));

    // Verify `inspect_offline` produces identical `prefix_hash`, `budget`, and `breakdown` to online `context_view()`!
    let final_online = handle.context_view().await.unwrap();
    handle.close().await.unwrap();

    let store = SessionStore::new(&store_root);
    let state = store.read_state(&sid).unwrap();
    let artifacts = store.artifacts(&sid);
    let offline = inspect_offline(&state, &artifacts, &ws.context, Some(&model)).unwrap();

    assert_eq!(offline.prefix_hash, final_online.prefix_hash);
    assert_eq!(offline.breakdown, final_online.breakdown);
    assert_eq!(
        offline.budget.current_input_tokens,
        final_online.budget.current_input_tokens
    );
    assert_eq!(offline.nodes.len(), final_online.nodes.len());

    runtime.shutdown().await.unwrap();
}

// =============================================================================
// Scenario 6: Layer 4 Unknown-Window (`context_window: None`) 2-Level
//             `ContextOverflow` Recovery (independent of `max_steps` &
//             `model_retries`) and Hard Circuit Breaker (`ErrorCode::ContextOverflow`)
// =============================================================================

#[tokio::test]
async fn layer4_unknown_window_overflow_recovery_and_hard_circuit_breaker() {
    let root = tempfile::tempdir().unwrap();

    // -------------------------------------------------------------------------
    // Part A: Unknown-window (`context_window: None`) hits `ContextOverflow`:
    //   - Run 1 seeds ~22,000 tokens of user/assistant conversation (zero tool results, so Level 1
    //     Prune reclaims 0 < 8,000 tokens -> escalates directly to Level 2 Forced Slow-Path Compact!).
    //   - Run 2 has `max_steps = 1` and `model_retries = 0`:
    //     1. Initial Step 1 request -> `StreamErrorKind::ContextOverflow`
    //     2. Level 1 Prune insufficient -> escalates in-place to Level 2 Forced Slow-Path Compact
    //        (reclaiming > 15,000 tokens >= 8,000 and after <= before * 90%)
    //     3. In-step retry of Step 1 succeeds with `"Recovered within step 1!"`
    //     4. `run.status == Completed` and `run.step_count == 1`!
    // -------------------------------------------------------------------------
    let large_user_turn =
        "Detailed architectural specification paragraph for unknown-window overflow recovery test. "
            .repeat(480); // ~43 KB -> ~12,300 tokens per turn
    let (client_ok, model_ok, adapter_ok) = build_client(
        ApiKind::OpenAiChat,
        "unknown-local-llm",
        None, // Unknown context window!
        None,
        vec![
            // Run 1: two turns seeding ~25,000 tokens of pure conversation history.
            text_step(&"Ack turn 1. ".repeat(200), None),
            text_step(&"Ack turn 2. ".repeat(200), None),
            // Run 2 (`max_steps = 1, model_retries = 0`):
            // 1. Step 1 attempt 1 -> ContextOverflow!
            overflow_step(),
            // 2. Level 2 Forced Slow-Path Compact summary call (`tools` empty):
            text_step(
                "### 1. Goal & User Constraints\n- Answer query.\n### 2. Completed Work & Key Decisions\n- Seeded specs.\n### 3. Files & Symbols\n- None.\n### 4. Verified Results & Open Errors\n- Recovered.\n### 5. Current Task & Next Steps\n- Complete step 1.",
                None,
            ),
            // 3. Step 1 retry after Level 2 compaction -> succeeds!
            text_step("Recovered within step 1!", None),
        ],
    );

    let mut ws_ok = WorkspaceOptions::new(root.path());
    ws_ok.permissions.mode = ApprovalMode::FullAccess;
    ws_ok.max_steps = 1;
    ws_ok.model_retries = 0;
    ws_ok.context.compact_keep_recent_tokens = Some(2_000);

    let runtime = Runtime::new();
    let handle_ok = runtime
        .create_session(SessionOptions {
            workspace: ws_ok,
            ..SessionOptions::new(client_ok, model_ok)
        })
        .await
        .unwrap();

    assert!(
        handle_ok
            .context_view()
            .await
            .unwrap()
            .budget
            .context_window
            .is_none()
    );

    let r1 = handle_ok
        .submit(Input::from(large_user_turn.clone()))
        .await
        .unwrap();
    handle_ok.wait(&r1.id).await.unwrap();
    let r2 = handle_ok
        .submit(Input::from(large_user_turn))
        .await
        .unwrap();
    handle_ok.wait(&r2.id).await.unwrap();

    let r3 = handle_ok
        .submit(Input::from("Now answer after overflow recovery"))
        .await
        .unwrap();
    let settled_r3 = handle_ok.wait(&r3.id).await.unwrap();
    assert_eq!(
        settled_r3.status,
        RunStatus::Completed,
        "Layer 4 Level 2 recovery must succeed even when max_steps=1 and model_retries=0: {settled_r3:?}"
    );
    assert_eq!(settled_r3.step_count, 1);
    assert_eq!(
        settled_r3.output_text.as_deref(),
        Some("Recovered within step 1!")
    );
    // Calls: 2 (seed turns) + 1 (overflow) + 1 (slow-path compact) + 1 (recovered step 1) = 5.
    assert_eq!(adapter_ok.calls(), 5);
    assert!(
        adapter_ok.requests()[3].context.tools.is_empty(),
        "Level 2 overflow compaction must use forced pre-shrunk slow path without tools"
    );

    // -------------------------------------------------------------------------
    // Part B: Hard Circuit Breaker when static Tool schemas alone dominate the
    //         prompt (> 50% ratio) and neither Level 1 nor Level 2 can reclaim
    //         >= 8,000 tokens -> aborts with `ErrorCode::ContextOverflow` and
    //         structured diagnostic `details` + actionable `hint`.
    // -------------------------------------------------------------------------
    let mut bloated_ext = Extension::new("bloated-mcp");
    for idx in 0..8 {
        let huge_desc = format!(
            "MCP enterprise schema #{idx}: {}",
            "field documentation ".repeat(300)
        );
        let tool: RegisteredTool = DynamicTool::new(
            rpi_ai::Tool {
                name: format!("bloated_tool_{idx}"),
                description: huge_desc,
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "query parameter ".repeat(120) }
                    }
                }),
            },
            |_, _| Box::pin(async { Ok(AgentToolResult::text("ok")) }),
        )
        .into();
        bloated_ext.tools.push(tool);
    }

    let (client_cb, model_cb, adapter_cb) = build_client(
        ApiKind::OpenAiChat,
        "custom-local",
        None,
        None,
        vec![overflow_step(), text_step("must never be called", None)],
    );

    let mut ws_cb = WorkspaceOptions::new(root.path());
    ws_cb.permissions.mode = ApprovalMode::FullAccess;
    ws_cb.model_retries = 3; // Even with model_retries=3, circuit breaker must abort immediately!
    ws_cb.extensions.push(bloated_ext);

    let handle_cb = runtime
        .create_session(SessionOptions {
            workspace: ws_cb,
            ..SessionOptions::new(client_cb, model_cb)
        })
        .await
        .unwrap();

    let run_cb = handle_cb.submit(Input::from("short prompt")).await.unwrap();
    let failed_cb = handle_cb.wait(&run_cb.id).await.unwrap();
    assert_eq!(failed_cb.status, RunStatus::Failed);
    assert_eq!(
        adapter_cb.calls(),
        1,
        "circuit breaker must abort without sending doomed retry requests"
    );

    let api_err = failed_cb
        .error
        .as_ref()
        .expect("failed overflow run must carry structured ApiErrorBody");
    assert_eq!(api_err.code, ErrorCode::ContextOverflow.as_str());
    assert!(!api_err.retryable);

    let details = api_err
        .details
        .as_ref()
        .expect("context_overflow error must include structured details map");
    assert_eq!(details["modelId"], "offline/custom-local");
    assert_eq!(details["overflowAttempts"], 2);
    assert_eq!(details["circuitOpen"], true);
    assert!(details["tokensBefore"].as_u64().unwrap() > 10_000);
    let tools_ratio = details["breakdown"]["tools"]["ratio"].as_f64().unwrap();
    assert!(
        tools_ratio >= 0.50,
        "expected tools breakdown ratio >= 0.50, got {details:?}"
    );
    let hint = details["hint"].as_str().unwrap();
    assert!(
        hint.contains("Tool declarations alone consume"),
        "expected tool-heavy diagnostic hint, got {hint:?}"
    );

    runtime.shutdown().await.unwrap();
}

// =============================================================================
// Scenario 7: Dual-Source `ProviderAnchored` Budgeting, Pre-Step `head_before`
//             Freezing, `<environment_delta>` Mid-Session Injection, and Manual
//             `SessionHandle::prune`
// =============================================================================

#[tokio::test]
async fn provider_anchored_budget_pre_step_head_before_manual_prune_and_env_delta() {
    let root = tempfile::tempdir().unwrap();
    let store_root = root.path().join("sessions");
    std::fs::write(
        root.path().join("output.log"),
        "manual prune target line payload for zero-LLM cleanup verification.\n".repeat(40),
    )
    .unwrap();

    let (client, model, adapter) = build_client(
        ApiKind::OpenAiChat,
        "anchored-model",
        Some(128_000),
        Some(4_096),
        vec![
            tool_calls_step(
                &[("m1", "bash", json!({"command": "cat output.log"}))],
                Some(4_200),
            ),
            text_step("First run complete.", Some(5_100)),
            text_step("Second run saw env delta.", Some(5_250)),
        ],
    );

    let mut ws = WorkspaceOptions::new(root.path());
    ws.permissions.mode = ApprovalMode::FullAccess;
    let sid = SessionId::try_new("ses_anchored01").unwrap();

    let runtime = Runtime::new();
    let handle = runtime
        .create_session(SessionOptions {
            session_id: Some(sid.clone()),
            persistence: SessionPersistence::Persisted {
                store_root: store_root.clone(),
            },
            workspace: ws,
            ..SessionOptions::new(client, model)
        })
        .await
        .unwrap();

    // Before first run, budget source is `Estimated`.
    assert_eq!(
        handle.context_view().await.unwrap().budget.source,
        BudgetSource::Estimated
    );

    let r1 = handle.submit(Input::from("inspect log")).await.unwrap();
    handle.wait(&r1.id).await.unwrap();

    // After Step 2 reported `input_tokens: Some(5_100)`, `context_view()` anchors on `ProviderAnchored`
    // (`5_100 + assistant_reply_delta_tokens`).
    let anchored_view = handle.context_view().await.unwrap();
    assert_eq!(anchored_view.budget.source, BudgetSource::ProviderAnchored);
    assert!(anchored_view.budget.current_input_tokens >= 5_100);

    // Switch permission mode mid-session (`FullAccess` -> `ReadOnly`) and verify `<environment_delta>`
    // is injected on the next `UserNode` WITHOUT mutating the static system prompt (`prefix_hash` stays identical
    // across read-only mode switch when tool set is unchanged, or reflects the current environment cleanly).
    handle
        .set_permission_mode(ApprovalMode::ReadOnly)
        .await
        .unwrap();
    let r2 = handle
        .submit(Input::from("review in read-only mode"))
        .await
        .unwrap();
    handle.wait(&r2.id).await.unwrap();

    let run2_msgs = extract_user_texts(&adapter.requests()[2].context.messages);
    assert!(
        run2_msgs.contains("<environment_delta>")
            && run2_msgs.contains("permission_mode: full_access -> read_only"),
        "switching permission mode mid-session must inject <environment_delta>: {run2_msgs}"
    );

    // Manual `handle.prune(...)` with `protect_recent_tokens: Some(0)` prunes `m1` (`PruneReason::Manual`)
    // and invalidates `ProviderAnchored` back to `Estimated` until the next measured step!
    let prune_resp = handle
        .prune(PruneSessionRequest {
            protect_recent_tokens: Some(0),
        })
        .await
        .unwrap();
    assert_eq!(prune_resp.pruned_count, 1);
    assert!(prune_resp.saved_tokens > 0);
    let post_prune_view = handle.context_view().await.unwrap();
    assert_eq!(post_prune_view.budget.source, BudgetSource::Estimated);
    assert!(post_prune_view.nodes.iter().any(|n| {
        n.status == ContextNodeStatus::Pruned && n.prune_reason == Some(PruneReason::Manual)
    }));

    // Verify `StepCompleted.head_before` in `SessionState` was frozen BEFORE inference (i.e. Step 1's
    // `head_before` is the initial `UserNode`, NOT Step 1's `ToolResultNode`!).
    handle.close().await.unwrap();
    let store = SessionStore::new(&store_root);
    let state = store.read_state(&sid).unwrap();
    let active_nodes = state.active_nodes();
    let first_user_id = active_nodes[0].id.clone();
    let tel = state
        .last_step_telemetry()
        .expect("last step telemetry persisted");
    assert_ne!(
        tel.head_before.as_ref(),
        Some(&active_nodes.last().unwrap().id),
        "head_before must reflect pre-inference head, never post-step head"
    );
    assert!(first_user_id.as_str().starts_with("itm_"));

    runtime.shutdown().await.unwrap();
}
