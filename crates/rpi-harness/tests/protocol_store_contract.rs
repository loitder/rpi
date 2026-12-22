//! M3 acceptance tests: four-layer protocol alignment, Schema v3 persistence,
//! reasoning streaming, lock-free `SessionStore`, `fork_session`, and server-ready APIs.

use rpi_ai::{
    ApiKind, Auth, BlockKind, Client, ContentDelta, Message, Model, ProviderOptions, StopReason,
    StreamErrorKind, Usage as AiUsage, UserContent,
    api::scripted::{ScriptStep, ScriptedAdapter},
    error::GenerationError,
    stream::AdapterEvent,
};
use rpi_harness::{
    ApprovalChannel, ApprovalMode, ApprovalOptions, ItemQuery, PermissionOptions, RunQuery,
    Runtime, SessionError, SessionOptions, SessionPersistence, SessionStatus, StoreError,
    WorkspaceOptions,
};
use rpi_protocol::{
    ApprovalDecision, ApprovalKind, ApprovalReply, ApprovalStatus, ApprovalStatusFilter,
    ArchivedFilter, ContentPart, IncompleteReason, Input, Item, ItemDelta, ItemStatus,
    ModelOptionsPatch, PermissionEffectDto, PermissionModeDto, PermissionsConfigDto, PolicyRuleDto,
    ReasoningEffort, RunStatus, ServerEventPayload, SessionId, SortOrder, StepStatus,
    UpdateSessionRequest,
};
use rpi_session::{ForkOptions, OfflineMetadataPatch, SessionListQuery, SessionStore};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs::OpenOptions, io::Write, sync::Arc, time::Duration};
use tokio::sync::Notify;

fn scripted_client(scripts: Vec<Vec<ScriptStep>>) -> (Client, Model, ScriptedAdapter) {
    let adapter = ScriptedAdapter::new(ApiKind::OpenAiChat, scripts);
    let mut model = Model::new("offline", "test-model", ApiKind::OpenAiChat);
    model.capabilities.tool_calling = true;
    model.capabilities.reasoning = true;
    model.capabilities.image_input = true;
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

fn auto_workspace(cwd: impl Into<std::path::PathBuf>) -> WorkspaceOptions {
    let mut options = WorkspaceOptions::new(cwd);
    options.permissions.mode = ApprovalMode::FullAccess;
    options
}

fn usage_event(input: u64, output: u64) -> ScriptStep {
    ScriptStep::Event(AdapterEvent::Usage(AiUsage {
        input_tokens: Some(input),
        output_tokens: Some(output),
        cache_read_tokens: None,
        cache_write_tokens: None,
        reasoning_tokens: None,
    }))
}

fn tool_call_step(id: &str, name: &str, args: Value, in_tok: u64, out_tok: u64) -> Vec<ScriptStep> {
    vec![
        ScriptStep::Event(AdapterEvent::BlockStart {
            index: 0,
            kind: BlockKind::ToolCall,
        }),
        ScriptStep::Event(AdapterEvent::BlockDelta {
            index: 0,
            delta: ContentDelta::ToolCall {
                id: id.into(),
                name: name.into(),
                arguments: args.to_string(),
            },
        }),
        ScriptStep::Event(AdapterEvent::BlockEnd {
            index: 0,
            replay: None,
        }),
        usage_event(in_tok, out_tok),
        ScriptStep::Event(AdapterEvent::Done {
            reason: StopReason::ToolUse,
        }),
    ]
}

fn text_step(text: &str, in_tok: u64, out_tok: u64) -> Vec<ScriptStep> {
    vec![
        ScriptStep::Event(AdapterEvent::BlockStart {
            index: 0,
            kind: BlockKind::Text,
        }),
        ScriptStep::Event(AdapterEvent::BlockDelta {
            index: 0,
            delta: ContentDelta::Text(text.into()),
        }),
        ScriptStep::Event(AdapterEvent::BlockEnd {
            index: 0,
            replay: None,
        }),
        usage_event(in_tok, out_tok),
        ScriptStep::Event(AdapterEvent::Done {
            reason: StopReason::Stop,
        }),
    ]
}

#[tokio::test]
async fn multistep_persists_steps_and_recovers_exact_usage_and_steps_on_reopen() {
    let root = tempfile::tempdir().unwrap();
    let sessions_dir = root.path().join("sessions");
    std::fs::create_dir_all(&sessions_dir).unwrap();
    let sid = SessionId::try_new("ses_multistep01").unwrap();
    let session_dir = sessions_dir.join(sid.as_str());
    let (client, model, _) = scripted_client(vec![
        tool_call_step(
            "c1",
            "write",
            json!({"path": "note.txt", "content": "hello"}),
            100,
            25,
        ),
        text_step("All written.", 150, 40),
    ]);

    let runtime = Runtime::new();
    let handle = runtime
        .create_session(SessionOptions {
            session_id: Some(sid),
            persistence: SessionPersistence::Persisted {
                store_root: sessions_dir.clone(),
            },
            workspace: auto_workspace(root.path()),
            title: Some("Multi-step run".into()),
            ..SessionOptions::new(client.clone(), model.clone())
        })
        .await
        .unwrap();

    let mut events = handle.subscribe();
    let run = handle.submit(Input::from("write a note")).await.unwrap();
    let completed = handle.wait(&run.id).await.unwrap();
    assert_eq!(completed.status, RunStatus::Completed);
    assert_eq!(completed.step_count, 2);
    assert_eq!(completed.usage.input_tokens, Some(250));
    assert_eq!(completed.usage.output_tokens, Some(65));
    assert_eq!(completed.usage.total_tokens, Some(315));

    // Verify step events fired cleanly.
    let mut step_started = Vec::new();
    let mut step_completed = Vec::new();
    while let Ok(event) = events.try_recv() {
        match event.payload {
            ServerEventPayload::StepStarted { step_index, .. } => step_started.push(step_index),
            ServerEventPayload::StepCompleted { step } => step_completed.push(step.step_index),
            _ => {}
        }
    }
    assert_eq!(step_started, [1, 2]);
    assert_eq!(step_completed, [1, 2]);

    // Verify live steps() and items() filtering & pagination.
    let steps_page = handle
        .steps(rpi_harness::StepQuery {
            run_id: Some(run.id.clone()),
            order: SortOrder::Asc,
            cursor: None,
            limit: Some(10),
        })
        .await
        .unwrap();
    assert_eq!(steps_page.data.len(), 2);
    assert_eq!(steps_page.data[0].step_index, 1);
    assert_eq!(steps_page.data[0].status, StepStatus::Completed);
    assert_eq!(steps_page.data[0].usage.input_tokens, Some(100));
    assert_eq!(steps_page.data[1].step_index, 2);
    assert_eq!(steps_page.data[1].usage.input_tokens, Some(150));

    let step2_items = handle
        .items(ItemQuery {
            run_id: Some(run.id.clone()),
            step_index: Some(2),
            order: SortOrder::Asc,
            cursor: None,
            limit: Some(10),
        })
        .await
        .unwrap();
    assert_eq!(step2_items.data.len(), 1);
    assert!(matches!(step2_items.data[0], Item::AssistantMessage { .. }));

    let live_session = handle.session_snapshot();
    assert_eq!(live_session.usage.input_tokens, Some(250));
    assert_eq!(live_session.usage.output_tokens, Some(65));
    assert_eq!(live_session.usage.total_tokens, Some(315));

    // Close and reopen from disk; verify exact usage and steps recovery.
    runtime
        .close_session(handle.session_id(), false)
        .await
        .unwrap();
    let reopened = runtime
        .open_session(
            SessionOptions {
                workspace: auto_workspace(root.path()),
                ..SessionOptions::new(client, model)
            },
            &session_dir,
        )
        .await
        .unwrap();
    let recovered_session = reopened.session_snapshot();
    assert_eq!(recovered_session.usage, live_session.usage);
    assert_eq!(recovered_session.title.as_deref(), Some("Multi-step run"));
    let recovered_steps = reopened
        .steps(rpi_harness::StepQuery {
            run_id: Some(run.id.clone()),
            order: SortOrder::Asc,
            cursor: None,
            limit: Some(10),
        })
        .await
        .unwrap();
    assert_eq!(recovered_steps.data, steps_page.data);
    let recovered_run = reopened.run(&run.id).await.unwrap();
    assert_eq!(recovered_run.usage, completed.usage);
    assert_eq!(recovered_run.step_count, 2);

    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn max_steps_settles_incomplete_and_retries_do_not_consume_step_budget() {
    let root = tempfile::tempdir().unwrap();
    let (client, model, adapter) = scripted_client(vec![
        // Step 1: transient failure, then retry succeeds with a tool call.
        vec![ScriptStep::Error(GenerationError::new(
            StreamErrorKind::Http,
        ))],
        tool_call_step(
            "c1",
            "write",
            json!({"path": "step1", "content": "one"}),
            10,
            5,
        ),
        // Step 2: transient failure, then retry succeeds with another tool call.
        vec![ScriptStep::Error(GenerationError::new(
            StreamErrorKind::Timeout,
        ))],
        tool_call_step(
            "c2",
            "write",
            json!({"path": "step2", "content": "two"}),
            20,
            10,
        ),
        // Step 3 must never be called because max_steps == 2.
        text_step("must not run", 1, 1),
    ]);

    let mut workspace = auto_workspace(root.path());
    workspace.max_steps = 2;
    workspace.model_retries = 2;

    let runtime = Runtime::new();
    let handle = runtime
        .create_session(SessionOptions {
            workspace,
            ..SessionOptions::new(client, model)
        })
        .await
        .unwrap();

    let run = handle.submit(Input::from("keep working")).await.unwrap();
    let settled = handle.wait(&run.id).await.unwrap();
    assert_eq!(settled.status, RunStatus::Incomplete);
    assert_eq!(
        settled.incomplete_details.as_ref().unwrap().reason,
        IncompleteReason::MaxSteps
    );
    assert_eq!(settled.step_count, 2);
    assert_eq!(settled.max_steps, 2);
    assert_eq!(adapter.calls(), 4);
    assert!(root.path().join("step1").exists());
    assert!(root.path().join("step2").exists());

    let steps = handle
        .steps(rpi_harness::StepQuery {
            run_id: Some(run.id.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(steps.data.len(), 2);
    assert_eq!(steps.data[0].retry_count, 1);
    assert_eq!(steps.data[1].retry_count, 1);

    // Also test per-run max_steps override via submit_with_options.
    let (client2, model2, adapter2) = scripted_client(vec![
        tool_call_step(
            "c3",
            "write",
            json!({"path": "override", "content": "ok"}),
            5,
            5,
        ),
        text_step("never", 1, 1),
    ]);
    let handle2 = runtime
        .create_session(SessionOptions {
            workspace: auto_workspace(root.path()),
            ..SessionOptions::new(client2, model2)
        })
        .await
        .unwrap();
    let run2 = handle2
        .submit_with_options(Input::from("limit to 1"), Some(1), None)
        .await
        .unwrap();
    let settled2 = handle2.wait(&run2.id).await.unwrap();
    assert_eq!(settled2.status, RunStatus::Incomplete);
    assert_eq!(
        settled2.incomplete_details.as_ref().unwrap().reason,
        IncompleteReason::MaxSteps
    );
    assert_eq!(settled2.max_steps, 1);
    assert_eq!(settled2.step_count, 1);
    assert_eq!(adapter2.calls(), 1);

    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn streaming_thinking_emits_reasoning_deltas_and_persists_reasoning_item() {
    let root = tempfile::tempdir().unwrap();
    let store_root = root.path().join("sessions");
    let sid = SessionId::try_new("ses_thinking01").unwrap();
    let session_dir = store_root.join(sid.as_str());
    let script = vec![
        ScriptStep::Event(AdapterEvent::BlockStart {
            index: 0,
            kind: BlockKind::Thinking,
        }),
        ScriptStep::Event(AdapterEvent::BlockDelta {
            index: 0,
            delta: ContentDelta::Thinking("First, analyze the problem. ".into()),
        }),
        ScriptStep::Event(AdapterEvent::BlockDelta {
            index: 0,
            delta: ContentDelta::Thinking("Second, verify the answer.".into()),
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
            delta: ContentDelta::Text("42".into()),
        }),
        ScriptStep::Event(AdapterEvent::BlockEnd {
            index: 1,
            replay: None,
        }),
        usage_event(30, 15),
        ScriptStep::Event(AdapterEvent::Done {
            reason: StopReason::Stop,
        }),
    ];

    let (client, model, _) = scripted_client(vec![script]);
    let runtime = Runtime::new();
    let handle = runtime
        .create_session(SessionOptions {
            session_id: Some(sid),
            persistence: SessionPersistence::Persisted {
                store_root: store_root.clone(),
            },
            workspace: auto_workspace(root.path()),
            ..SessionOptions::new(client.clone(), model.clone())
        })
        .await
        .unwrap();

    let mut observer = handle.subscribe();
    let run = handle.submit(Input::from("think carefully")).await.unwrap();
    let settled = handle.wait(&run.id).await.unwrap();
    assert_eq!(settled.status, RunStatus::Completed);
    assert_eq!(settled.output_text.as_deref(), Some("42"));

    let mut reasoning_started_id = None;
    let mut reasoning_deltas = String::new();
    let mut reasoning_completed = None;
    while let Ok(event) = observer.try_recv() {
        match event.payload {
            ServerEventPayload::ItemStarted { item, .. } => {
                if let Item::Reasoning { id, .. } = *item {
                    reasoning_started_id = Some(id);
                }
            }
            ServerEventPayload::ItemDelta {
                item_id,
                delta: ItemDelta::ReasoningDelta { text },
                ..
            } => {
                assert_eq!(Some(&item_id), reasoning_started_id.as_ref());
                reasoning_deltas.push_str(&text);
            }
            ServerEventPayload::ItemCompleted { item, .. } => {
                if let Item::Reasoning { id, text, .. } = *item {
                    reasoning_completed = Some((id, text));
                }
            }
            _ => {}
        }
    }

    assert!(reasoning_started_id.is_some());
    assert_eq!(
        reasoning_deltas,
        "First, analyze the problem. Second, verify the answer."
    );
    let (completed_id, completed_text) = reasoning_completed.expect("Item::Reasoning completed");
    assert_eq!(Some(&completed_id), reasoning_started_id.as_ref());
    assert_eq!(
        completed_text.as_deref(),
        Some("First, analyze the problem. Second, verify the answer.")
    );

    // Check persisted items via live handle and after reopening.
    let items = handle.items(ItemQuery::default()).await.unwrap().data;
    assert_eq!(items.len(), 3);
    assert!(matches!(items[0], Item::UserMessage { .. }));
    assert!(matches!(
        &items[1],
        Item::Reasoning { id, text: Some(text), status: ItemStatus::Completed, .. }
            if *id == completed_id && text == "First, analyze the problem. Second, verify the answer."
    ));
    assert!(matches!(items[2], Item::AssistantMessage { .. }));

    handle.close().await.unwrap();
    let reopened = runtime
        .open_session(
            SessionOptions {
                workspace: auto_workspace(root.path()),
                ..SessionOptions::new(client, model)
            },
            &session_dir,
        )
        .await
        .unwrap();
    assert_eq!(
        reopened.items(ItemQuery::default()).await.unwrap().data,
        items
    );

    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn lock_free_session_store_reads_unloaded_and_live_locked_sessions_without_mutating_files() {
    let root = tempfile::tempdir().unwrap();
    let sessions_dir = root.path().join("sessions");
    std::fs::create_dir_all(&sessions_dir).unwrap();
    let store = SessionStore::new(&sessions_dir);

    let sid_a = SessionId::try_new("ses_storea01").unwrap();
    let sid_b = SessionId::try_new("ses_storeb02").unwrap();
    let events_a = sessions_dir.join(sid_a.as_str()).join("events.jsonl");
    let (client_a, model_a, _) = scripted_client(vec![
        tool_call_step(
            "c1",
            "write",
            json!({"path": "a.txt", "content": "a"}),
            12,
            8,
        ),
        text_step("done A", 20, 10),
    ]);
    let (client_b, model_b, _) = scripted_client(vec![text_step("done B", 5, 5)]);

    let runtime = Runtime::new();
    let mut meta_a = BTreeMap::new();
    meta_a.insert("env".into(), "staging".into());
    let handle_a = runtime
        .create_session(SessionOptions {
            session_id: Some(sid_a),
            persistence: SessionPersistence::Persisted {
                store_root: sessions_dir.clone(),
            },
            workspace: auto_workspace(root.path()),
            title: Some("Alpha Investigation".into()),
            metadata: meta_a,
            ..SessionOptions::new(client_a, model_a)
        })
        .await
        .unwrap();
    let run_a = handle_a.submit(Input::from("do alpha")).await.unwrap();
    handle_a.wait(&run_a.id).await.unwrap();
    let id_a = handle_a.session_id().clone();
    // Close session A and append an incomplete trailing line to prove read-only queries never repair or mutate.
    runtime.close_session(&id_a, false).await.unwrap();
    OpenOptions::new()
        .append(true)
        .open(&events_a)
        .unwrap()
        .write_all(b"{\"partial_tail\":")
        .unwrap();
    let bytes_a_before = std::fs::read(&events_a).unwrap();

    // Keep session B OPEN and EXCLUSIVELY LOCKED in Runtime!
    let handle_b = runtime
        .create_session(SessionOptions {
            session_id: Some(sid_b),
            persistence: SessionPersistence::Persisted {
                store_root: sessions_dir.clone(),
            },
            workspace: auto_workspace(root.path()),
            title: Some("Beta Live".into()),
            ..SessionOptions::new(client_b, model_b)
        })
        .await
        .unwrap();
    let run_b = handle_b.submit(Input::from("do beta")).await.unwrap();
    handle_b.wait(&run_b.id).await.unwrap();
    let id_b = handle_b.session_id().clone();

    // Lock-free list sees BOTH unloaded A and live-locked B, with loaded == false.
    let listed = store
        .list(SessionListQuery {
            limit: Some(10),
            ..SessionListQuery::default()
        })
        .unwrap();
    assert_eq!(listed.data.len(), 2);
    assert!(listed.data.iter().all(|s| !s.loaded));

    // Filter by cwd works.
    let filtered = store
        .list(SessionListQuery {
            cwd: Some(root.path().canonicalize().unwrap().display().to_string()),
            archived: ArchivedFilter::False,
            ..SessionListQuery::default()
        })
        .unwrap();
    assert_eq!(filtered.data.len(), 2);

    // Cursor pagination over sessions.
    let page1 = store
        .list(SessionListQuery {
            limit: Some(1),
            ..SessionListQuery::default()
        })
        .unwrap();
    assert_eq!(page1.data.len(), 1);
    assert!(page1.has_more);
    let page2 = store
        .list(SessionListQuery {
            cursor: page1.next_cursor.clone(),
            limit: Some(1),
            ..SessionListQuery::default()
        })
        .unwrap();
    assert_eq!(page2.data.len(), 1);
    assert!(!page2.has_more);
    assert_ne!(page1.data[0].id, page2.data[0].id);

    // Lock-free read_session, read_items, read_runs, read_steps, read_tree work on BOTH A and live-locked B.
    let read_a = store.read_session(&id_a).unwrap();
    assert!(!read_a.loaded);
    assert_eq!(read_a.usage.total_tokens, Some(50));
    assert_eq!(
        read_a.metadata.get("env").map(String::as_str),
        Some("staging")
    );

    let items_a = store.read_items(&id_a, ItemQuery::default()).unwrap();
    assert_eq!(items_a.data.len(), 3); // user, tool_call, assistant
    let runs_a = store.read_runs(&id_a, RunQuery::default()).unwrap();
    assert_eq!(runs_a.data.len(), 1);
    assert_eq!(runs_a.data[0].id, run_a.id);
    let steps_a = store
        .read_steps(
            &id_a,
            rpi_harness::StepQuery {
                run_id: Some(run_a.id.clone()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(steps_a.data.len(), 2);
    let tree_a = store.read_tree(&id_a).unwrap();
    assert_eq!(tree_a.nodes.len(), 4); // user, assistant(tool_call), tool_result, assistant(text)
    for node in &tree_a.nodes {
        let full = store.read_node(&id_a, &node.id).unwrap();
        assert_eq!(full.node_kind(), node.kind);
    }

    // Reading live-locked session B also succeeds without conflicting with Runtime's lock.
    let read_b = store.read_session(&id_b).unwrap();
    assert_eq!(read_b.id, id_b);
    assert!(!read_b.loaded);
    assert_eq!(
        store
            .read_items(&id_b, ItemQuery::default())
            .unwrap()
            .data
            .len(),
        2
    );

    // Verify file A was NOT modified or repaired by read-only queries!
    assert_eq!(std::fs::read(&events_a).unwrap(), bytes_a_before);
    assert!(
        !sessions_dir.join(id_a.as_str()).join("backups").exists(),
        "read-only store queries must never create tail repair artifacts"
    );

    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn fork_session_truncates_active_path_sets_parent_and_evolves_independently() {
    let root = tempfile::tempdir().unwrap();
    let sessions_dir = root.path().join("sessions");
    std::fs::create_dir_all(&sessions_dir).unwrap();
    let store = SessionStore::new(&sessions_dir);

    let source_sid = SessionId::try_new("ses_source01").unwrap();
    let (client, model, _) = scripted_client(vec![
        tool_call_step(
            "t1",
            "write",
            json!({"path": "f.txt", "content": "v1"}),
            10,
            5,
        ),
        text_step("first done", 15, 5),
        text_step("second done", 20, 5),
    ]);

    let runtime = Runtime::new();
    let source = runtime
        .create_session(SessionOptions {
            session_id: Some(source_sid),
            persistence: SessionPersistence::Persisted {
                store_root: sessions_dir.clone(),
            },
            workspace: auto_workspace(root.path()),
            title: Some("Original".into()),
            ..SessionOptions::new(client, model)
        })
        .await
        .unwrap();
    let source_id = source.session_id().clone();

    let r1 = source.submit(Input::from("turn one")).await.unwrap();
    source.wait(&r1.id).await.unwrap();
    let after_turn1_items = source.items(ItemQuery::default()).await.unwrap().data;
    assert_eq!(after_turn1_items.len(), 3); // user1, tool_call, assistant1
    let fork_point = after_turn1_items.last().unwrap().id().clone();

    let r2 = source.submit(Input::from("turn two")).await.unwrap();
    source.wait(&r2.id).await.unwrap();
    assert_eq!(
        source.items(ItemQuery::default()).await.unwrap().data.len(),
        5
    );

    // Fork from the end of turn 1 while source is still live (lock-free read).
    let mut fork_meta = BTreeMap::new();
    fork_meta.insert("branch".into(), "experiment".into());
    let forked_meta = store
        .fork(
            &source_id,
            ForkOptions {
                from_item_id: Some(fork_point.clone()),
                title: Some("Forked Experiment".into()),
                metadata: Some(fork_meta),
            },
        )
        .unwrap();
    assert_ne!(forked_meta.id, source_id);
    assert_eq!(forked_meta.origin.parent_session_id(), Some(&source_id));
    assert_eq!(forked_meta.title.as_deref(), Some("Forked Experiment"));
    assert_eq!(
        forked_meta.metadata.get("branch").map(String::as_str),
        Some("experiment")
    );
    assert!(!forked_meta.loaded);

    // Forked session contains ONLY turn 1's items (preserving item IDs, content, and tool metadata,
    // re-parented to the forked session ID with no stale parent run references).
    let forked_items = store
        .read_items(&forked_meta.id, ItemQuery::default())
        .unwrap()
        .data;
    assert_eq!(forked_items.len(), 3);
    assert_eq!(
        forked_items.iter().map(Item::id).collect::<Vec<_>>(),
        after_turn1_items.iter().map(Item::id).collect::<Vec<_>>()
    );
    assert!(
        forked_items
            .iter()
            .all(|item| item.session_id() == &forked_meta.id && item.run_id().is_none())
    );
    assert!(matches!(
        &forked_items[1],
        Item::ToolCall {
            tool_name,
            status: ItemStatus::Completed,
            metadata: Some(meta),
            is_error: Some(false),
            ..
        } if tool_name == "write" && meta.get("bytes_written") == Some(&json!(2))
    ));

    // Open forked session and mutate both source and fork independently.
    let (client_fork, model_fork, fork_adapter) =
        scripted_client(vec![text_step("fork answer", 8, 4)]);
    let forked = runtime
        .open_session(
            SessionOptions {
                workspace: auto_workspace(root.path()),
                ..SessionOptions::new(client_fork, model_fork)
            },
            store.session_dir(&forked_meta.id),
        )
        .await
        .unwrap();
    let rf = forked
        .submit(Input::from("fork continuation"))
        .await
        .unwrap();
    forked.wait(&rf.id).await.unwrap();

    // Model context sent by the fork includes turn one, does NOT include turn two!
    let fork_ctx = format!("{:?}", fork_adapter.requests()[0].context.messages);
    assert!(fork_ctx.contains("turn one"));
    assert!(fork_ctx.contains("first done"));
    assert!(!fork_ctx.contains("turn two"));
    assert!(!fork_ctx.contains("second done"));

    // Source still has its exact 5 items, untouched by the fork!
    assert_eq!(
        source.items(ItemQuery::default()).await.unwrap().data.len(),
        5
    );
    assert_eq!(
        forked.items(ItemQuery::default()).await.unwrap().data.len(),
        5
    );

    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn server_ready_metadata_patch_force_close_multimodal_and_approval_contracts() {
    let root = tempfile::tempdir().unwrap();
    let store_root = root.path().join("sessions");
    let sid = SessionId::try_new("ses_server01").unwrap();
    let session_dir = store_root.join(sid.as_str());
    let barrier = Arc::new(Notify::new());
    let mut gated = text_step("after gate", 10, 5);
    gated.insert(0, ScriptStep::Barrier(barrier.clone()));
    let (client, model, adapter) = scripted_client(vec![text_step("saw image", 10, 5), gated]);

    let runtime = Runtime::new();
    let handle = runtime
        .create_session(SessionOptions {
            session_id: Some(sid),
            persistence: SessionPersistence::Persisted {
                store_root: store_root.clone(),
            },
            workspace: auto_workspace(root.path()),
            ..SessionOptions::new(client.clone(), model.clone())
        })
        .await
        .unwrap();

    // 1. Multimodal input validation: reject unsupported parts, accept Text + inline Image.
    let file_input = Input::new(vec![ContentPart::File {
        path: Some("foo.txt".into()),
        uri: None,
        media_type: None,
        name: None,
    }]);
    assert!(matches!(
        handle.submit(file_input).await,
        Err(SessionError::InvalidInput(_))
    ));
    let custom_input = Input::new(vec![ContentPart::Custom {
        kind: "x.custom".into(),
        data: json!({}),
    }]);
    assert!(matches!(
        handle.submit(custom_input).await,
        Err(SessionError::InvalidInput(_))
    ));
    let uri_only_image = Input::new(vec![ContentPart::Image {
        uri: Some("https://example.com/a.png".into()),
        data: None,
        media_type: "image/png".into(),
    }]);
    assert!(matches!(
        handle.submit(uri_only_image).await,
        Err(SessionError::InvalidInput(_))
    ));
    assert!(matches!(
        handle.submit(Input::from("   ")).await,
        Err(SessionError::BlankInput)
    ));

    let valid_multimodal = Input::new(vec![
        ContentPart::text("describe this"),
        ContentPart::Image {
            uri: None,
            data: Some("AQID".into()),
            media_type: "image/png".into(),
        },
    ]);
    let r1 = handle.submit(valid_multimodal).await.unwrap();
    handle.wait(&r1.id).await.unwrap();
    let first_user = &adapter.requests()[0].context.messages[0];
    assert!(matches!(
        first_user,
        Message::User(user)
            if matches!(
                user.content.as_slice(),
                [UserContent::Text(env), UserContent::Text(prompt), UserContent::Image { .. }]
                    if env.starts_with("<environment_context>") && prompt == "describe this"
            )
    ));

    // 2. Metadata patch + model options patch while idle.
    let mut meta_patch = BTreeMap::new();
    meta_patch.insert("owner".into(), "alice".into());
    meta_patch.insert("temp".into(), "remove-me".into());
    let updated = handle
        .update_metadata(UpdateSessionRequest {
            title: Some("Renamed".into()),
            metadata: Some(meta_patch),
            archived: Some(true),
            model_id: None,
            options: Some(ModelOptionsPatch {
                max_tokens: Some(512),
                temperature: Some(0.2),
                reasoning: Some(ReasoningEffort::High),
            }),
        })
        .await
        .unwrap();
    assert_eq!(updated.title.as_deref(), Some("Renamed"));
    assert!(updated.archived_at.is_some());
    assert_eq!(
        updated.metadata.get("owner").map(String::as_str),
        Some("alice")
    );

    // Replace metadata & unarchive.
    let mut updated_meta = BTreeMap::new();
    updated_meta.insert("owner".into(), "alice".into());
    let updated2 = handle
        .update_metadata(UpdateSessionRequest {
            title: None,
            metadata: Some(updated_meta),
            archived: Some(false),
            model_id: None,
            options: None,
        })
        .await
        .unwrap();
    assert!(updated2.archived_at.is_none());
    assert!(!updated2.metadata.contains_key("temp"));
    assert_eq!(
        updated2.metadata.get("owner").map(String::as_str),
        Some("alice")
    );

    // 3. While busy, options patch & close_force(false) return Busy; close_force(true) succeeds.
    let r2 = handle.submit(Input::from("block on gate")).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while adapter.calls() < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(matches!(
        handle
            .update_metadata(UpdateSessionRequest {
                title: None,
                metadata: None,
                archived: None,
                model_id: None,
                options: Some(ModelOptionsPatch {
                    max_tokens: Some(64),
                    temperature: None,
                    reasoning: None,
                }),
            })
            .await,
        Err(SessionError::Store(StoreError::Busy { .. }))
    ));
    assert!(matches!(
        handle.close_force(false).await,
        Err(SessionError::Store(StoreError::Busy { .. }))
    ));
    runtime
        .close_session(handle.session_id(), true)
        .await
        .unwrap();
    assert_eq!(handle.snapshot().session.status, SessionStatus::Closed);
    assert_eq!(
        handle.wait(&r2.id).await.unwrap().status,
        RunStatus::Cancelled
    );

    // Reopen to verify metadata persisted and closed session can be re-loaded cleanly.
    let reopened = runtime
        .open_session(
            SessionOptions {
                workspace: auto_workspace(root.path()),
                ..SessionOptions::new(client, model)
            },
            &session_dir,
        )
        .await
        .unwrap();
    assert_eq!(
        reopened.session_snapshot().title.as_deref(),
        Some("Renamed")
    );
    assert_eq!(
        reopened
            .session_snapshot()
            .metadata
            .get("owner")
            .map(String::as_str),
        Some("alice")
    );

    // 4. PermissionsConfigDto conversion + ApprovalKind mapping + approvals()/approval() APIs.
    let dto = PermissionsConfigDto {
        mode: PermissionModeDto::Auto,
        rules: vec![PolicyRuleDto {
            tool: vec!["shell_exec".into()],
            command_prefix: vec![vec!["echo".into(), "hi".into()]],
            ..PolicyRuleDto::new("ask-bash", PermissionEffectDto::Ask)
        }],
    };
    let perm = PermissionOptions::from_dto(&dto);
    assert_eq!(perm.to_dto(), dto);

    let (client_apr, model_apr, _) = scripted_client(vec![
        tool_call_step("b1", "bash", json!({"command": "echo hi"}), 5, 5),
        text_step("done", 5, 5),
    ]);
    let mut ws_apr = WorkspaceOptions::new(root.path());
    ws_apr.permissions = perm;
    let apr_session = runtime
        .create_session(SessionOptions {
            workspace: ws_apr,
            approval: ApprovalOptions {
                channel: ApprovalChannel::Handle,
                timeout: None,
            },
            ..SessionOptions::new(client_apr, model_apr)
        })
        .await
        .unwrap();
    let ra = apr_session.submit(Input::from("run echo")).await.unwrap();
    let req = tokio::time::timeout(Duration::from_secs(3), async {
        let mut watch = apr_session.watch();
        loop {
            if let Some(req) = watch.borrow().pending_approvals.first() {
                return req.clone();
            }
            watch.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert_eq!(req.kind, ApprovalKind::CommandExecution);
    assert_eq!(req.status, ApprovalStatus::Pending);
    assert!(
        !req.allowed_decisions
            .contains(&ApprovalDecision::AllowSession)
    );
    assert_eq!(
        apr_session
            .approvals(ApprovalStatusFilter::Pending)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(apr_session.approval(&req.id).await.unwrap().id, req.id);
    let resolved = apr_session
        .respond_approval(
            &req.id,
            ApprovalReply {
                decision: ApprovalDecision::AllowOnce,
                reason: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(resolved.status, ApprovalStatus::Allowed);
    assert_eq!(
        apr_session.wait(&ra.id).await.unwrap().status,
        RunStatus::Completed
    );

    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn list_persisted_prefilters_header_skips_corrupt_and_sets_private_permissions() {
    let root = tempfile::tempdir().unwrap();
    let ws_a = root.path().join("project-a");
    let ws_b = root.path().join("project-b");
    std::fs::create_dir_all(&ws_a).unwrap();
    std::fs::create_dir_all(&ws_b).unwrap();
    let sessions_dir = root.path().join("global-sessions");
    let sid_a = SessionId::try_new("ses_projecta01").unwrap();
    let session_dir_a = sessions_dir.join(sid_a.as_str());
    let events_a = session_dir_a.join("events.jsonl");

    let runtime = Runtime::new();
    let (client_a, model_a, _) = scripted_client(vec![text_step("ok-a", 5, 5)]);
    let handle_a = runtime
        .create_session(SessionOptions {
            session_id: Some(sid_a),
            persistence: SessionPersistence::Persisted {
                store_root: sessions_dir.clone(),
            },
            workspace: auto_workspace(&ws_a),
            ..SessionOptions::new(client_a, model_a)
        })
        .await
        .unwrap();
    let id_a = handle_a.session_id().clone();
    let run_a = handle_a.submit(Input::from("hello a")).await.unwrap();
    handle_a.wait(&run_a.id).await.unwrap();
    runtime.close_session(&id_a, false).await.unwrap();

    // Verify Unix 0o700 dir and 0o600 log file permissions.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_mode = std::fs::metadata(&session_dir_a)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700, "session dir should be owner-only (0o700)");
        let file_mode = std::fs::metadata(&events_a).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600, "session log should be owner-only (0o600)");
    }

    // Write a completely corrupt session directory alongside valid sessions.
    let corrupt_id: SessionId = "ses_corrupt0001".parse().unwrap();
    std::fs::create_dir_all(sessions_dir.join(corrupt_id.as_str())).unwrap();
    std::fs::write(
        sessions_dir.join(corrupt_id.as_str()).join("events.jsonl"),
        "not valid json at all\n",
    )
    .unwrap();

    // Write a session for project B whose line 1 header is valid for ws_b, followed by corrupt line 2.
    let other_id: SessionId = "ses_otherproj01".parse().unwrap();
    std::fs::create_dir_all(sessions_dir.join(other_id.as_str())).unwrap();
    let header_line = serde_json::json!({
        "schemaVersion": 4,
        "recordSeq": "1",
        "timestamp": "2026-01-01T00:00:00Z",
        "type": "header",
        "sessionId": other_id.to_string(),
        "cwd": ws_b.display().to_string(),
        "workspace": { "projectId": "dir:000000000000" },
        "origin": { "type": "user" },
        "model": { "id": "mock/test", "provider": "mock" },
        "createdAt": "2026-01-01T00:00:00Z"
    });
    std::fs::write(
        sessions_dir.join(other_id.as_str()).join("events.jsonl"),
        format!("{header_line}\n{{broken-second-line\n"),
    )
    .unwrap();

    let store = SessionStore::new(&sessions_dir);

    // Listing for ws_a succeeds and returns only id_a.
    let filtered = store
        .list(SessionListQuery {
            cwd: Some(ws_a.display().to_string()),
            archived: ArchivedFilter::False,
            ..SessionListQuery::default()
        })
        .unwrap();
    assert_eq!(filtered.data.len(), 1);
    assert_eq!(filtered.data[0].id, id_a);

    // Global listing also skips corrupt directories instead of failing the entire list.
    let all = store.list(SessionListQuery::default()).unwrap();
    assert_eq!(all.data.len(), 1);
    assert_eq!(all.data[0].id, id_a);

    // Direct single-session reads still strictly report `StoreError::Corrupt`.
    assert!(matches!(
        store.read_session(&corrupt_id),
        Err(StoreError::Corrupt { .. })
    ));
    assert!(matches!(
        store.read_session(&other_id),
        Err(StoreError::Corrupt { .. })
    ));

    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn auto_title_offline_metadata_update_and_locked_delete_enforce_invariants() {
    let root = tempfile::tempdir().unwrap();
    let sessions_dir = root.path().join("sessions");
    let store = SessionStore::new(&sessions_dir);
    let runtime = Runtime::new();

    // 1. Auto-title derives from the first user prompt (collapsing whitespace & truncating at 60 chars)
    // and is never overwritten on subsequent runs.
    let sid_a = SessionId::try_new("ses_autotitle1").unwrap();
    let (client_a, model_a, _) = scripted_client(vec![
        text_step("first reply", 5, 5),
        text_step("second reply", 5, 5),
    ]);
    let handle_a = runtime
        .create_session(SessionOptions {
            session_id: Some(sid_a),
            persistence: SessionPersistence::Persisted {
                store_root: sessions_dir.clone(),
            },
            workspace: auto_workspace(root.path()),
            ..SessionOptions::new(client_a, model_a)
        })
        .await
        .unwrap();
    let id_a = handle_a.session_id().clone();
    assert_eq!(handle_a.session_snapshot().title, None);

    let long_prompt =
        "   Refactor   session\nstorage to global RPI_HOME/sessions across every crate cleanly   ";
    let run1 = handle_a.submit(Input::from(long_prompt)).await.unwrap();
    handle_a.wait(&run1.id).await.unwrap();
    let derived = handle_a
        .session_snapshot()
        .title
        .expect("auto-title should be set");
    assert!(derived.chars().count() <= 60, "derived={derived:?}");
    assert!(derived.ends_with('…'), "derived={derived:?}");
    assert!(!derived.contains('\n'));
    assert!(derived.starts_with("Refactor session storage"));

    // Second run must keep the derived title untouched.
    let run2 = handle_a
        .submit(Input::from("Completely different follow-up"))
        .await
        .unwrap();
    handle_a.wait(&run2.id).await.unwrap();
    assert_eq!(
        handle_a.session_snapshot().title.as_deref(),
        Some(derived.as_str())
    );

    // 2. While session A is still open/locked, offline update and delete both fail with Locked.
    assert!(matches!(
        store.update_metadata(
            &id_a,
            OfflineMetadataPatch {
                title: Some("Blocked".into()),
                ..OfflineMetadataPatch::default()
            }
        ),
        Err(StoreError::Locked(_))
    ));
    assert!(matches!(store.delete(&id_a), Err(StoreError::Locked(_))));

    // 3. After closing session A, offline rename / archive / unarchive persist cleanly.
    runtime.close_session(&id_a, false).await.unwrap();
    let renamed = store
        .update_metadata(
            &id_a,
            OfflineMetadataPatch {
                title: Some("Session Storage Overhaul".into()),
                archived: Some(true),
                ..OfflineMetadataPatch::default()
            },
        )
        .unwrap();
    assert!(!renamed.loaded);
    assert_eq!(renamed.title.as_deref(), Some("Session Storage Overhaul"));
    assert!(renamed.archived_at.is_some());

    let unarchived = store
        .update_metadata(
            &id_a,
            OfflineMetadataPatch {
                archived: Some(false),
                ..OfflineMetadataPatch::default()
            },
        )
        .unwrap();
    assert_eq!(
        unarchived.title.as_deref(),
        Some("Session Storage Overhaul")
    );
    assert!(unarchived.archived_at.is_none());

    // 4. Safe delete removes the directory and subsequent reads return NotFound.
    store.delete(&id_a).unwrap();
    assert!(matches!(
        store.read_session(&id_a),
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(store.delete(&id_a), Err(StoreError::NotFound(_))));

    runtime.shutdown().await.unwrap();
}
