use super::*;
use crate::{SessionError, SessionPersistence};
use rpi_agent::{AgentMessage, AgentToolResult, ToolResultStage};
use rpi_ai::{
    ApiKind, AssistantContent, AssistantMessage, Auth, BlockKind, Client, ContentDelta, Message,
    Model, ProviderOptions, StopReason, ToolCall, ToolResultMessage, UserContent, UserMessage,
    api::scripted::{ScriptStep, ScriptedAdapter},
    message::MessageOrigin,
    stream::AdapterEvent,
};
use rpi_protocol::{
    ApprovalOutcome, IncompleteDetails, IncompleteReason, Input, InputDelivery, Item, ItemDelta,
    ItemStatus, Run, RunId, RunStatus, Sequence, ServerEventPayload, SessionId, Timestamp,
    ToolOrigin, Usage,
};
use rpi_session::{
    CompactionNode, HistoryNode, InputQueuedEvent, LogEvent, NodeKind, PermissionDecidedEvent,
    RecordedToolCall, RunAcceptedEvent, StoreError, StoredPart, ToolSettledEvent, WorkingSet,
    run_id_for_number,
};
use serde_json::json;
use std::{collections::BTreeMap, fs::OpenOptions, io::Write, path::PathBuf};
use tokio::sync::oneshot;

fn user(text: &str) -> AgentMessage {
    Message::User(UserMessage {
        content: vec![UserContent::Text(text.into())],
    })
    .into()
}

fn assistant(call: Option<ToolCall>) -> AgentMessage {
    Message::Assistant(AssistantMessage {
        origin: MessageOrigin {
            provider: "offline".into(),
            api: ApiKind::OpenAiChat,
            model: "test".into(),
            endpoint: "http://localhost".into(),
        },
        content: vec![call.map_or_else(
            || AssistantContent::Text("done".into()),
            AssistantContent::ToolCall,
        )],
        usage: Default::default(),
        stop_reason: StopReason::Stop,
    })
    .into()
}

fn text_parts(text: &str) -> Vec<StoredPart> {
    vec![StoredPart::Text { text: text.into() }]
}

fn active_non_compacted_ids(session: &Session) -> Vec<ItemId> {
    session
        .compile_session_context()
        .unwrap()
        .view
        .nodes
        .into_iter()
        .filter(|n| n.status != rpi_protocol::ContextNodeStatus::Compacted)
        .map(|n| n.item_id)
        .collect()
}

fn recorded_call(call: &ToolCall) -> RecordedToolCall {
    RecordedToolCall {
        id: call.id.clone(),
        name: call.name.clone(),
        arguments: serde_json::Value::Object(call.arguments.clone()),
    }
}

fn settled_run(
    session_id: &SessionId,
    run_id: RunId,
    status: RunStatus,
    output_text: Option<&str>,
) -> Run {
    let now = Timestamp::now_utc();
    Run {
        id: run_id,
        session_id: session_id.clone(),
        status,
        max_steps: 32,
        step_count: 1,
        current_step_index: None,
        required_action: None,
        output_text: output_text.map(str::to_owned),
        incomplete_details: (status == RunStatus::Incomplete).then_some(IncompleteDetails {
            reason: IncompleteReason::Interrupted,
        }),
        error: None,
        usage: Usage::default(),
        created_at: now.clone(),
        started_at: Some(now.clone()),
        completed_at: Some(now),
    }
}

#[tokio::test]
async fn tool_display_metadata_replays_by_declaring_entry_and_filters_branches() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let store_root = root.path().join("sessions");
    let session_id = SessionId::try_new("ses_display").unwrap();
    let session_dir = store_root.join(session_id.as_str());
    let mut session = create_new(&store_root, session_id.clone(), &cwd)
        .await
        .unwrap();
    let run_id = run_id_for_number(1);
    session
        .commit(LogEvent::RunAccepted(RunAcceptedEvent {
            run_id: run_id.clone(),
            parts: text_parts("task"),
            max_steps: 32,
            created_at: Timestamp::now_utc(),
        }))
        .await
        .unwrap();
    session
        .commit(LogEvent::RunStarted {
            run_id: run_id.clone(),
            started_at: Timestamp::now_utc(),
        })
        .await
        .unwrap();
    session.append_plain(user("task")).await.unwrap();
    let mut call_entries = Vec::new();
    let mut first_boundary = None;
    for index in 0..2 {
        let call = ToolCall {
            id: "reused-id".into(),
            name: "bash".into(),
            arguments: json!({"command": format!("command-{index}")})
                .as_object()
                .unwrap()
                .clone(),
        };
        let node = session
            .append_plain(assistant(Some(call.clone())))
            .await
            .unwrap();
        call_entries.push(node.id.clone());
        let snapshot = session.snapshot();
        let last_tool = snapshot
            .items
            .iter()
            .rev()
            .find_map(|item| match item {
                Item::ToolCall { status, .. } => Some(*status),
                _ => None,
            })
            .unwrap();
        assert_eq!(last_tool, ItemStatus::InProgress);
        let authorization_seq = test_allow(&mut session, &run_id, &call).await;
        session
            .commit(LogEvent::ToolStarted {
                run_id: run_id.clone(),
                call: recorded_call(&call),
                authorization_seq,
            })
            .await
            .unwrap();
        let mut result = AgentToolResult::text(format!("FINAL-{index}"));
        result.details =
            Some(json!({"exit_code":0,"stdout_artifact":format!("/tmp/full-{index}")}));
        let mut raw = result.clone();
        raw.details = Some(json!({"raw_only":true}));
        session
            .settle_tool(&run_id, "reused-id".into(), &raw, ToolResultStage::Raw)
            .await
            .unwrap();
        session
            .settle_tool(&run_id, "reused-id".into(), &result, ToolResultStage::Final)
            .await
            .unwrap();
        let snapshot = session.snapshot();
        let tool = snapshot
            .items
            .iter()
            .rev()
            .find_map(|item| match item {
                Item::ToolCall {
                    status,
                    output,
                    metadata,
                    ..
                } => Some((*status, output.clone(), metadata.clone())),
                _ => None,
            })
            .unwrap();
        assert_eq!(tool.0, ItemStatus::Completed);
        assert_eq!(
            tool.2.map(serde_json::Value::Object),
            result.details,
            "final metadata supersedes raw output"
        );
        assert_eq!(
            tool.1,
            Some(vec![rpi_protocol::ContentPart::text(format!(
                "FINAL-{index}"
            ))])
        );
        assert!(
            matches!(
                session
                    .compile_session_context()
                    .unwrap()
                    .model_context
                    .messages
                    .last(),
                Some(Message::Assistant(_))
            ),
            "tool results are visible before the conversation entry commits"
        );
        session
            .append_plain(
                Message::ToolResult(ToolResultMessage {
                    tool_call_id: "reused-id".into(),
                    content: format!("FINAL-{index}"),
                    is_error: false,
                })
                .into(),
            )
            .await
            .unwrap();
        first_boundary.get_or_insert(session.state().tree().head().cloned().unwrap());
    }
    session.append_plain(assistant(None)).await.unwrap();
    let run = settled_run(
        session.state().session_id(),
        run_id,
        RunStatus::Completed,
        Some("done"),
    );
    session.commit(LogEvent::RunSettled { run }).await.unwrap();
    let expected = session.snapshot();
    assert_ne!(call_entries[0], call_entries[1]);
    session.close();
    let mut recovered = load_existing(&session_dir, &cwd).await.unwrap();
    assert_eq!(recovered.snapshot().items, expected.items);
    recovered
        .commit(LogEvent::BranchSelected {
            head_node_id: first_boundary,
        })
        .await
        .unwrap();
    let tool_calls: Vec<_> = recovered
        .snapshot()
        .items
        .into_iter()
        .filter(|item| matches!(item, Item::ToolCall { .. }))
        .collect();
    assert_eq!(tool_calls.len(), 1);
    recovered
        .commit(LogEvent::BranchSelected { head_node_id: None })
        .await
        .unwrap();
    assert!(recovered.snapshot().items.is_empty());
    assert!(active_non_compacted_ids(&recovered).is_empty());
}

#[tokio::test]
async fn schema_v4_fixture_recovers_and_accepts_new_records_without_rewriting_history() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let session_dir = root.path().join("sessions").join("ses_fixturev4");
    std::fs::create_dir_all(&session_dir).unwrap();
    let events_path = session_dir.join("events.jsonl");
    let header = serde_json::json!({
        "schemaVersion": 4,
        "recordSeq": "1",
        "timestamp": "2026-01-01T00:00:00.000Z",
        "type": "header",
        "sessionId": "ses_fixturev4",
        "cwd": cwd,
        "workspace": { "projectId": "dir:000000000000" },
        "origin": { "type": "user" },
        "model": { "id": "test", "provider": "offline" },
        "createdAt": "2026-01-01T00:00:00.000Z"
    });
    let accepted = serde_json::json!({
        "schemaVersion": 4,
        "recordSeq": "2",
        "timestamp": "2026-01-01T00:00:01.000Z",
        "type": "run_accepted",
        "runId": "run_000001",
        "parts": [{ "type": "text", "text": "legacy task" }],
        "maxSteps": 32,
        "createdAt": "2026-01-01T00:00:01.000Z"
    });
    let started = serde_json::json!({
        "schemaVersion": 4,
        "recordSeq": "3",
        "timestamp": "2026-01-01T00:00:02.000Z",
        "type": "run_started",
        "runId": "run_000001",
        "startedAt": "2026-01-01T00:00:02.000Z"
    });
    let prefix = format!("{header}\n{accepted}\n{started}\n");
    std::fs::write(&events_path, &prefix).unwrap();
    let mut journal = load_existing(&session_dir, &cwd).await.unwrap();
    assert_eq!(journal.state().session_id().as_str(), "ses_fixturev4");
    let last_run = journal.state().latest_run(false).unwrap();
    assert_eq!(last_run.status, RunStatus::Incomplete);
    assert_eq!(
        last_run.incomplete_details.unwrap().reason,
        IncompleteReason::Interrupted
    );
    assert_eq!(
        journal
            .state()
            .unconsumed_inputs()
            .into_iter()
            .map(|q| stored_parts_to_protocol_input(&q.parts))
            .collect::<Vec<_>>(),
        [Input::from("legacy task")]
    );
    let run_id = journal.state().next_run_id();
    let seq = journal
        .commit(LogEvent::RunAccepted(RunAcceptedEvent {
            run_id: run_id.clone(),
            parts: text_parts("new task"),
            max_steps: 32,
            created_at: Timestamp::now_utc(),
        }))
        .await
        .unwrap();
    journal
        .commit(LogEvent::RunStarted {
            run_id: run_id.clone(),
            started_at: Timestamp::now_utc(),
        })
        .await
        .unwrap();
    let user_id = journal.next_item_id();
    journal
        .commit(LogEvent::HistoryNode {
            node: HistoryNode {
                id: user_id,
                parent_id: journal.state().tree().head().cloned(),
                run_id: Some(run_id.clone()),
                step_index: None,
                created_at: Timestamp::now_utc(),
                kind: NodeKind::User(UserNode {
                    delivery: InputDelivery::Prompt,
                    parts: text_parts("new task"),
                    input_id: Some(seq.to_string()),
                    skill: None,
                    env_delta: None,
                }),
            },
        })
        .await
        .unwrap();
    let run = settled_run(
        journal.state().session_id(),
        run_id,
        RunStatus::Cancelled,
        None,
    );
    journal.commit(LogEvent::RunSettled { run }).await.unwrap();
    let expected = journal.state().clone();
    journal.close();
    let bytes = std::fs::read_to_string(&events_path).unwrap();
    assert!(bytes.starts_with(&prefix));
    assert_eq!(
        load_existing(&session_dir, &cwd).await.unwrap().state(),
        &expected
    );
    assert!(bytes.lines().all(
        |line| serde_json::from_str::<serde_json::Value>(line).unwrap()["schemaVersion"] == 4
    ));
}

#[tokio::test]
async fn every_commit_window_recovers_without_replaying_and_preserves_input() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let store_root = root.path().join("sessions");
    let orig_id = SessionId::try_new("ses_original").unwrap();
    let orig_dir = store_root.join(orig_id.as_str());
    let mut journal = create_new(&store_root, orig_id, &cwd).await.unwrap();
    let run_id = run_id_for_number(1);
    let call = ToolCall {
        id: "call".into(),
        name: "write".into(),
        arguments: Default::default(),
    };
    journal
        .commit(LogEvent::RunAccepted(RunAcceptedEvent {
            run_id: run_id.clone(),
            parts: text_parts("task"),
            max_steps: 32,
            created_at: Timestamp::now_utc(),
        }))
        .await
        .unwrap();
    journal
        .commit(LogEvent::RunStarted {
            run_id: run_id.clone(),
            started_at: Timestamp::now_utc(),
        })
        .await
        .unwrap();
    journal.append_plain(user("task")).await.unwrap();
    journal
        .append_plain(assistant(Some(call.clone())))
        .await
        .unwrap();
    let authorization_seq = test_allow(&mut journal, &run_id, &call).await;
    journal
        .commit(LogEvent::ToolStarted {
            run_id: run_id.clone(),
            call: recorded_call(&call),
            authorization_seq,
        })
        .await
        .unwrap();
    journal
        .settle_tool(
            &run_id,
            "call".into(),
            &AgentToolResult::text("raw"),
            ToolResultStage::Raw,
        )
        .await
        .unwrap();
    journal
        .settle_tool(
            &run_id,
            "call".into(),
            &AgentToolResult::text("final"),
            ToolResultStage::Final,
        )
        .await
        .unwrap();
    journal
        .append_plain(
            Message::ToolResult(ToolResultMessage {
                tool_call_id: "call".into(),
                content: "final".into(),
                is_error: false,
            })
            .into(),
        )
        .await
        .unwrap();
    journal.append_plain(assistant(None)).await.unwrap();
    let run = settled_run(
        journal.state().session_id(),
        run_id,
        RunStatus::Completed,
        Some("done"),
    );
    journal.commit(LogEvent::RunSettled { run }).await.unwrap();
    let expected = journal.state().clone();
    drop(journal);
    let reopened = load_existing(&orig_dir, &cwd).await.unwrap();
    assert_eq!(
        reopened.state(),
        &expected,
        "online application and replay must agree on every session fact"
    );
    drop(reopened);
    let data = std::fs::read(orig_dir.join("events.jsonl")).unwrap();
    let windows: Vec<_> = data
        .iter()
        .enumerate()
        .filter(|(_, byte)| **byte == b'\n')
        .map(|(i, _)| i + 1)
        .collect();
    for (index, end) in windows.iter().enumerate() {
        let dir = store_root.join(format!("ses_prefix{index}"));
        std::fs::create_dir_all(&dir).unwrap();
        if orig_dir.join("artifacts").is_dir() {
            std::fs::create_dir_all(dir.join("artifacts")).unwrap();
            for entry in std::fs::read_dir(orig_dir.join("artifacts")).unwrap() {
                let entry = entry.unwrap();
                std::fs::copy(entry.path(), dir.join("artifacts").join(entry.file_name())).unwrap();
            }
        }
        let events_file = dir.join("events.jsonl");
        std::fs::write(&events_file, &data[..*end]).unwrap();
        let recovered = load_existing(&dir, &cwd).await.unwrap();
        assert!(
            recovered
                .state()
                .tree()
                .pending_calls_at(recovered.state().tree().head())
                .unwrap()
                .is_empty(),
            "window {index}"
        );
        assert_eq!(recovered.state().active_run_id(), None);
        if index > 1 {
            let last_run = recovered.state().latest_run(false).unwrap();
            assert_eq!(
                last_run.status,
                if index + 1 == windows.len() {
                    RunStatus::Completed
                } else {
                    RunStatus::Incomplete
                }
            );
        }
        if (5..10).contains(&index) {
            let result = recovered
                .compile_session_context()
                .unwrap()
                .model_context
                .messages
                .iter()
                .find_map(|message| match message {
                    Message::ToolResult(result) => Some(result.clone()),
                    _ => None,
                })
                .unwrap();
            if index == 9 {
                assert_eq!(result.content, "final");
            } else {
                assert!(result.is_error && result.content.contains("not replayed"));
            }
        }
        drop(recovered);
        let once = std::fs::read(&events_file).unwrap();
        drop(load_existing(&dir, &cwd).await.unwrap());
        assert_eq!(
            std::fs::read(&events_file).unwrap(),
            once,
            "recovery must be idempotent at window {index}"
        );
    }
}

#[tokio::test]
async fn tail_repair_locks_corruption_and_fault_stop_writes() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let store_root = root.path().join("sessions");
    let sid = SessionId::try_new("ses_session").unwrap();
    let session_dir = store_root.join(sid.as_str());
    let events_file = session_dir.join("events.jsonl");
    let journal = create_new(&store_root, sid, &cwd).await.unwrap();
    assert!(matches!(
        load_existing(&session_dir, &cwd).await,
        Err(SessionError::Store(StoreError::Locked(_)))
    ));
    drop(journal);
    OpenOptions::new()
        .append(true)
        .open(&events_file)
        .unwrap()
        .write_all(b"{\"incomplete\"")
        .unwrap();
    let mut journal = load_existing(&session_dir, &cwd).await.unwrap();
    assert_eq!(journal.state().record_seq(), Sequence::new(2));
    assert!(journal.recovered.as_ref().unwrap().truncated_tail_bytes > 0);
    assert!(
        std::fs::read_dir(session_dir.join("backups"))
            .unwrap()
            .any(|entry| {
                entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains("tail-")
            })
    );
    journal.fail_at = Some(3);
    assert!(
        journal
            .commit(LogEvent::RunAccepted(RunAcceptedEvent {
                run_id: run_id_for_number(1),
                parts: text_parts("go"),
                max_steps: 32,
                created_at: Timestamp::now_utc(),
            }))
            .await
            .is_err()
    );
    assert!(matches!(
        journal
            .commit(LogEvent::BranchSelected { head_node_id: None })
            .await,
        Err(SessionError::Faulted(_))
    ));
    assert_eq!(journal.state().record_seq(), Sequence::new(2));
    drop(journal);
    OpenOptions::new()
        .append(true)
        .open(&events_file)
        .unwrap()
        .write_all(b"not json\n")
        .unwrap();
    assert!(matches!(
        load_existing(&session_dir, &cwd).await,
        Err(SessionError::Store(StoreError::Corrupt {
            record_seq: 3,
            ..
        }))
    ));
}

#[tokio::test]
async fn uncertain_write_is_read_as_a_fact_on_reopen() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let store_root = root.path().join("sessions");
    let sid = SessionId::try_new("ses_uncertain").unwrap();
    let session_dir = store_root.join(sid.as_str());
    let mut journal = create_new(&store_root, sid, &cwd).await.unwrap();
    journal.fail_after_write_at = Some(3);
    assert!(
        journal
            .commit(LogEvent::RunAccepted(RunAcceptedEvent {
                run_id: run_id_for_number(1),
                parts: text_parts("retained"),
                max_steps: 32,
                created_at: Timestamp::now_utc(),
            }))
            .await
            .is_err()
    );
    assert!(journal.fault.is_some());
    drop(journal);
    let recovered = load_existing(&session_dir, &cwd).await.unwrap();
    let last_run = recovered.state().latest_run(false).unwrap();
    assert_eq!(last_run.status, RunStatus::Incomplete);
    assert_eq!(
        last_run.incomplete_details.unwrap().reason,
        IncompleteReason::Interrupted
    );
    assert_eq!(
        stored_parts_to_protocol_input(&recovered.state().unconsumed_inputs()[0].parts)
            .plain_text(),
        "retained"
    );
}

#[tokio::test]
async fn accepted_inputs_validate_identity_text_run_and_single_materialization() {
    let root = tempfile::tempdir().unwrap();
    let mut journal = memory_session(root.path()).await.unwrap();
    let run1 = run_id_for_number(1);
    let accepted = journal
        .commit(LogEvent::RunAccepted(RunAcceptedEvent {
            run_id: run1.clone(),
            parts: text_parts("same"),
            max_steps: 32,
            created_at: Timestamp::now_utc(),
        }))
        .await
        .unwrap();
    journal
        .commit(LogEvent::RunStarted {
            run_id: run1.clone(),
            started_at: Timestamp::now_utc(),
        })
        .await
        .unwrap();
    let commit_user_with_id = |j: &mut Session, run: &RunId, input_id: &str, text: &str| {
        let node = HistoryNode {
            id: j.next_item_id(),
            parent_id: j.state().tree().head().cloned(),
            run_id: Some(run.clone()),
            step_index: None,
            created_at: Timestamp::now_utc(),
            kind: NodeKind::User(UserNode {
                delivery: InputDelivery::Prompt,
                parts: text_parts(text),
                input_id: Some(input_id.into()),
                skill: None,
                env_delta: None,
            }),
        };
        LogEvent::HistoryNode { node }
    };
    let bad1 = commit_user_with_id(&mut journal, &run1, "999", "same");
    assert!(journal.commit(bad1).await.is_err());
    let bad2 = commit_user_with_id(&mut journal, &run1, &accepted.to_string(), "different");
    assert!(journal.commit(bad2).await.is_err());
    journal.append_plain(user("same")).await.unwrap();
    assert!(matches!(
        &journal.state().active_nodes()[0].kind,
        NodeKind::User(u) if u.input_id.is_none()
    ));
    let good = commit_user_with_id(&mut journal, &run1, &accepted.to_string(), "same");
    journal.commit(good).await.unwrap();
    assert!(matches!(
        &journal.state().active_nodes()[1].kind,
        NodeKind::User(u) if u.input_id.as_deref() == Some(accepted.to_string().as_str())
    ));
    let dup = commit_user_with_id(&mut journal, &run1, &accepted.to_string(), "same");
    assert!(journal.commit(dup).await.is_err());
    journal
        .commit(LogEvent::InputQueued(InputQueuedEvent {
            run_id: run1.clone(),
            input_id: "inp_q1".into(),
            parts: text_parts("same"),
            delivery: InputDelivery::FollowUp,
        }))
        .await
        .unwrap();
    let settled = settled_run(
        journal.state().session_id(),
        run1,
        RunStatus::Cancelled,
        None,
    );
    journal
        .commit(LogEvent::RunSettled { run: settled })
        .await
        .unwrap();
    let run2 = run_id_for_number(2);
    journal
        .commit(LogEvent::RunAccepted(RunAcceptedEvent {
            run_id: run2.clone(),
            parts: text_parts("next"),
            max_steps: 32,
            created_at: Timestamp::now_utc(),
        }))
        .await
        .unwrap();
    journal
        .commit(LogEvent::RunStarted {
            run_id: run2.clone(),
            started_at: Timestamp::now_utc(),
        })
        .await
        .unwrap();
    let cross_run = HistoryNode {
        id: journal.next_item_id(),
        parent_id: journal.state().tree().head().cloned(),
        run_id: Some(run2),
        step_index: None,
        created_at: Timestamp::now_utc(),
        kind: NodeKind::User(UserNode {
            delivery: InputDelivery::FollowUp,
            parts: text_parts("same"),
            input_id: Some("inp_q1".into()),
            skill: None,
            env_delta: None,
        }),
    };
    assert!(
        journal
            .commit(LogEvent::HistoryNode { node: cross_run })
            .await
            .is_err(),
        "accepted inputs cannot cross runs"
    );
}

#[tokio::test]
async fn lock_child() {
    let Some(path) = std::env::var_os("RPI_TEST_LOCK_LOG") else {
        return;
    };
    let session_dir = PathBuf::from(path);
    let cwd = PathBuf::from(std::env::var_os("RPI_TEST_LOCK_CWD").unwrap());
    assert!(matches!(
        load_existing(&session_dir, &cwd).await,
        Err(SessionError::Store(StoreError::Locked(_)))
    ));
}

#[tokio::test]
async fn independent_process_cannot_open_an_owned_log() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let store_root = root.path().join("sessions");
    let sid = SessionId::try_new("ses_locked").unwrap();
    let session_dir = store_root.join(sid.as_str());
    let _journal = create_new(&store_root, sid, &cwd).await.unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "session::owner::tests::lock_child",
            "--nocapture",
        ])
        .env("RPI_TEST_LOCK_LOG", &session_dir)
        .env("RPI_TEST_LOCK_CWD", &cwd)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn branch_boundaries_summary_provenance_and_recovery() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let store_root = root.path().join("sessions");
    let sid = SessionId::try_new("ses_tree").unwrap();
    let session_dir = store_root.join(sid.as_str());
    let mut journal = create_new(&store_root, sid.clone(), &cwd).await.unwrap();
    let run1 = run_id_for_number(1);
    journal
        .commit(LogEvent::RunAccepted(RunAcceptedEvent {
            run_id: run1.clone(),
            parts: text_parts("one"),
            max_steps: 32,
            created_at: Timestamp::now_utc(),
        }))
        .await
        .unwrap();
    journal
        .commit(LogEvent::RunStarted {
            run_id: run1.clone(),
            started_at: Timestamp::now_utc(),
        })
        .await
        .unwrap();
    let e1 = journal.append_plain(user("one")).await.unwrap().id;
    let e2 = journal.append_plain(assistant(None)).await.unwrap().id;
    journal
        .commit(LogEvent::RunSettled {
            run: settled_run(&sid, run1, RunStatus::Completed, Some("done")),
        })
        .await
        .unwrap();
    let run2 = run_id_for_number(2);
    journal
        .commit(LogEvent::RunAccepted(RunAcceptedEvent {
            run_id: run2.clone(),
            parts: text_parts("two"),
            max_steps: 32,
            created_at: Timestamp::now_utc(),
        }))
        .await
        .unwrap();
    journal
        .commit(LogEvent::RunStarted {
            run_id: run2.clone(),
            started_at: Timestamp::now_utc(),
        })
        .await
        .unwrap();
    let e3 = journal.append_plain(user("two")).await.unwrap().id;
    let e4 = journal.append_plain(assistant(None)).await.unwrap().id;
    journal
        .commit(LogEvent::RunSettled {
            run: settled_run(&sid, run2, RunStatus::Completed, Some("done")),
        })
        .await
        .unwrap();
    let e5 = journal.next_item_id();
    journal
        .commit(LogEvent::HistoryNode {
            node: HistoryNode {
                id: e5.clone(),
                parent_id: journal.state().tree().head().cloned(),
                run_id: None,
                step_index: None,
                created_at: Timestamp::now_utc(),
                kind: NodeKind::Compaction(CompactionNode {
                    trigger: ContextTrigger::Manual,
                    summarized_through: e2.clone(),
                    retained_from: e3.clone(),
                    is_split_run: false,
                    summary: "first task completed".into(),
                    focus_instructions: None,
                    working_set: WorkingSet::default(),
                    tokens_before: None,
                    tokens_after: None,
                }),
            },
        })
        .await
        .unwrap();
    assert_eq!(
        active_non_compacted_ids(&journal),
        [e3.clone(), e4.clone(), e5.clone()]
    );
    assert_eq!(journal.state().tree().all_nodes().len(), 5);
    journal
        .commit(LogEvent::BranchSelected {
            head_node_id: Some(e2.clone()),
        })
        .await
        .unwrap();
    let run3 = run_id_for_number(3);
    journal
        .commit(LogEvent::RunAccepted(RunAcceptedEvent {
            run_id: run3.clone(),
            parts: text_parts("branch"),
            max_steps: 32,
            created_at: Timestamp::now_utc(),
        }))
        .await
        .unwrap();
    journal
        .commit(LogEvent::RunStarted {
            run_id: run3,
            started_at: Timestamp::now_utc(),
        })
        .await
        .unwrap();
    let e6 = journal.append_plain(user("branch")).await.unwrap().id;
    let call = ToolCall {
        id: "new".into(),
        name: "write".into(),
        arguments: Default::default(),
    };
    let e7 = journal
        .append_plain(assistant(Some(call)))
        .await
        .unwrap()
        .id;
    assert!(
        journal
            .commit(LogEvent::BranchSelected {
                head_node_id: Some(e7.clone()),
            })
            .await
            .is_err()
    );
    drop(journal);
    let mut recovered = load_existing(&session_dir, &cwd).await.unwrap();
    assert_eq!(recovered.state().tree().all_nodes().len(), 8);
    let e8 = recovered.state().tree().all_nodes()[7].id.clone();
    assert_eq!(
        active_non_compacted_ids(&recovered),
        [e1, e2, e6, e7.clone(), e8]
    );
    assert!(
        recovered
            .commit(LogEvent::BranchSelected {
                head_node_id: Some(e7),
            })
            .await
            .is_err()
    );
    recovered
        .commit(LogEvent::BranchSelected {
            head_node_id: Some(e5.clone()),
        })
        .await
        .unwrap();
    assert_eq!(active_non_compacted_ids(&recovered), [e3, e4, e5]);
}

async fn create_new(
    store_root: &Path,
    session_id: SessionId,
    cwd: &Path,
) -> Result<Session, SessionError> {
    let (client, model, _) = setup();
    Session::build(
        SessionOptions {
            session_id: Some(session_id),
            workspace: unrestricted_workspace(cwd),
            ..SessionOptions::new(client, model)
        },
        Source::Persisted(store_root.into()),
    )
    .await
}

async fn load_existing(session_dir: &Path, cwd: &Path) -> Result<Session, SessionError> {
    let (client, model, _) = setup();
    Session::build(
        SessionOptions {
            workspace: unrestricted_workspace(cwd),
            ..SessionOptions::new(client, model)
        },
        Source::Open(session_dir.into()),
    )
    .await
}

async fn memory_session(cwd: &Path) -> Result<Session, SessionError> {
    let (client, model, _) = setup();
    Session::build(
        SessionOptions {
            workspace: unrestricted_workspace(cwd),
            ..SessionOptions::new(client, model)
        },
        Source::Memory,
    )
    .await
}

impl Session {
    fn close(&mut self) {
        if let Some(log) = self.log.take() {
            let _ = log.close();
        }
        self.closed = true;
    }

    async fn append_plain(&mut self, message: AgentMessage) -> Result<HistoryNode, SessionError> {
        self.append_message(message, &[], BTreeMap::new()).await
    }

    async fn settle_tool(
        &mut self,
        run_id: &RunId,
        call_id: String,
        result: &AgentToolResult,
        stage: ToolResultStage,
    ) -> Result<(), SessionError> {
        let details = result
            .details
            .clone()
            .and_then(|val| val.as_object().cloned());
        self.commit(LogEvent::ToolSettled(ToolSettledEvent {
            run_id: run_id.clone(),
            call_id,
            content: result.content.clone(),
            artifact_id: None,
            details,
            is_error: result.is_error,
            final_result: stage == ToolResultStage::Final,
        }))
        .await
        .map(|_| ())
    }
}

fn scripts() -> Vec<Vec<ScriptStep>> {
    vec![
        vec![
            AdapterEvent::BlockStart {
                index: 0,
                kind: BlockKind::ToolCall,
            },
            AdapterEvent::BlockDelta {
                index: 0,
                delta: ContentDelta::ToolCall {
                    id: "call".into(),
                    name: "write".into(),
                    arguments: json!({"path":"side-effect","content":"created"}).to_string(),
                },
            },
            AdapterEvent::BlockEnd {
                index: 0,
                replay: None,
            },
            AdapterEvent::Done {
                reason: StopReason::ToolUse,
            },
        ],
        vec![
            AdapterEvent::BlockStart {
                index: 0,
                kind: BlockKind::Text,
            },
            AdapterEvent::BlockDelta {
                index: 0,
                delta: ContentDelta::Text("done".into()),
            },
            AdapterEvent::BlockEnd {
                index: 0,
                replay: None,
            },
            AdapterEvent::Done {
                reason: StopReason::Stop,
            },
        ],
    ]
    .into_iter()
    .map(|events| events.into_iter().map(ScriptStep::Event).collect())
    .collect()
}

fn setup() -> (Client, Model, ScriptedAdapter) {
    setup_with_scripts(scripts())
}

fn setup_with_scripts(scripts: Vec<Vec<ScriptStep>>) -> (Client, Model, ScriptedAdapter) {
    let adapter = ScriptedAdapter::new(ApiKind::OpenAiChat, scripts);
    let mut model = Model::new("offline", "test", ApiKind::OpenAiChat);
    model.capabilities.tool_calling = true;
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

#[tokio::test]
async fn commit_failures_block_execution_and_all_recovered_runs_are_safe() {
    // 1: Header, 2: EnvironmentSnapshot, 3: RunAccepted, 4: RunStarted, 5: UserNode,
    // 6: StepStarted(1), 7: AssistantNode, 8: PermissionDecided, 9: ToolStarted,
    // 10: ToolSettled(raw), 11: ToolSettled(final), 12: ToolResultNode, 13: StepCompleted(1),
    // 14: StepStarted(2), 15: AssistantNode, 16: StepCompleted(2), 17: RunSettled
    for sequence in 3..=17 {
        let root = tempfile::tempdir().unwrap();
        let settings = unrestricted_workspace(root.path());
        let store_root = root.path().join("sessions");
        let sid = SessionId::try_new("ses_fault").unwrap();
        let session_dir = store_root.join(sid.as_str());
        let (client, model, adapter) = setup();
        let runtime = crate::Runtime::new();
        let handle = runtime
            .create_session(SessionOptions {
                session_id: Some(sid),
                persistence: SessionPersistence::Persisted {
                    store_root: store_root.clone(),
                },
                workspace: settings.clone(),
                ..SessionOptions::new(client.clone(), model.clone())
            })
            .await
            .unwrap();
        let mut events = handle.subscribe();
        handle.fail_at(sequence).await.unwrap();
        match handle.submit(Input::from("write")).await {
            Ok(run) => assert!(handle.wait(&run.id).await.is_err(), "record {sequence}"),
            Err(_) => assert_eq!(sequence, 3),
        }
        let snapshot = handle.snapshot();
        assert_eq!(
            snapshot.session.status,
            SessionStatus::Faulted,
            "record {sequence}"
        );
        assert_eq!(snapshot.session.record_seq, Sequence::new(sequence - 1));
        assert_eq!(
            root.path().join("side-effect").exists(),
            sequence >= 10,
            "record {sequence}: tools must follow ToolStarted"
        );
        assert!(
            snapshot
                .latest_run
                .as_ref()
                .is_none_or(|run| !run.status.is_terminal())
        );
        assert!(
            !std::iter::from_fn(|| events.try_recv().ok())
                .any(|event| matches!(event.payload, ServerEventPayload::RunCompleted { .. }))
        );
        assert!(handle.submit(Input::from("again")).await.is_err());
        let calls = adapter.calls();
        handle.close().await.unwrap();
        let recovered = runtime
            .open_session(
                SessionOptions {
                    workspace: settings,
                    ..SessionOptions::new(client, model)
                },
                &session_dir,
            )
            .await
            .unwrap();
        assert_eq!(adapter.calls(), calls);
        if sequence > 3 {
            let last_run = recovered.snapshot().latest_run.unwrap();
            assert_eq!(last_run.status, RunStatus::Incomplete);
            assert_eq!(
                last_run.incomplete_details.unwrap().reason,
                IncompleteReason::Interrupted
            );
        }
        runtime.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn resume_branch_and_compaction_preserve_source_history() {
    let root = tempfile::tempdir().unwrap();
    let store_root = root.path().join("sessions");
    let sid = SessionId::try_new("ses_conversation").unwrap();
    let session_dir = store_root.join(sid.as_str());
    let settings = unrestricted_workspace(root.path());
    let (client, model, _) = setup();
    let runtime = crate::Runtime::new();
    let session = runtime
        .create_session(SessionOptions {
            session_id: Some(sid),
            persistence: SessionPersistence::Persisted {
                store_root: store_root.clone(),
            },
            workspace: settings.clone(),
            ..SessionOptions::new(client.clone(), model.clone())
        })
        .await
        .unwrap();
    let run = session.submit(Input::from("go")).await.unwrap();
    session.wait(&run.id).await.unwrap();
    let tree = session.tree(false).await.unwrap();
    let sources: Vec<ItemId> = session
        .context_view()
        .await
        .unwrap()
        .nodes
        .into_iter()
        .map(|n| n.item_id)
        .collect();
    assert!(
        session
            .compact(None, Some("partial batch".into()), Some(sources[2].clone()))
            .await
            .is_err()
    );
    let (compaction_item, _) = session
        .compact(
            None,
            Some("Wrote the requested file.".into()),
            Some(sources[3].clone()),
        )
        .await
        .unwrap();
    assert!(matches!(compaction_item, Item::Compaction { .. }));
    let compacted = session.context_view().await.unwrap();
    let non_compacted = compacted
        .nodes
        .iter()
        .filter(|n| n.status != rpi_protocol::ContextNodeStatus::Compacted)
        .count();
    assert_eq!(non_compacted, 2);
    assert_eq!(
        session.tree(false).await.unwrap().nodes.len(),
        tree.nodes.len() + 1
    );
    session.close().await.unwrap();
    let resumed = runtime
        .open_session(
            SessionOptions {
                workspace: settings,
                ..SessionOptions::new(client, model)
            },
            &session_dir,
        )
        .await
        .unwrap();
    assert_eq!(resumed.session_id().as_str(), "ses_conversation");
    let mut resumed_ctx = resumed.context_view().await.unwrap();
    resumed_ctx.loaded = compacted.loaded;
    assert_eq!(resumed_ctx, compacted);
    resumed.checkout(tree.head_item_id.clone()).await.unwrap();
    assert_eq!(
        resumed.context_view().await.unwrap().nodes.len(),
        sources.len()
    );
    assert_eq!(resumed.snapshot().items.len(), 3);
    assert!(root.path().join("side-effect").exists());
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn crash_child() {
    let Some(store_root) = std::env::var_os("RPI_TEST_CRASH_STORE") else {
        return;
    };
    let store_root = PathBuf::from(store_root);
    let cwd = PathBuf::from(std::env::var_os("RPI_TEST_CRASH_CWD").unwrap());
    let sequence: u64 = std::env::var("RPI_TEST_CRASH_RECORD")
        .unwrap()
        .parse()
        .unwrap();
    let (client, model, _) = setup();
    let mut session = Session::build(
        SessionOptions {
            session_id: Some(SessionId::try_new("ses_crash").unwrap()),
            workspace: unrestricted_workspace(&cwd),
            ..SessionOptions::new(client, model)
        },
        Source::Persisted(store_root),
    )
    .await
    .unwrap();
    session.crash_after = Some(sequence);
    let runtime = crate::Runtime::new();
    let handle = runtime.register_test(session).await.unwrap();
    let run = handle.submit(Input::from("crash test")).await.unwrap();
    let _ = handle.wait(&run.id).await;
    panic!("expected hard exit at record {sequence}");
}

#[tokio::test]
async fn process_exit_at_every_execution_barrier_recovers_without_side_effect_replay() {
    for sequence in 3..=17 {
        let root = tempfile::tempdir().unwrap();
        let store_root = root.path().join("sessions");
        let session_dir = store_root.join("ses_crash");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "session::owner::tests::crash_child",
                "--nocapture",
            ])
            .env("RPI_TEST_CRASH_STORE", &store_root)
            .env("RPI_TEST_CRASH_CWD", root.path())
            .env("RPI_TEST_CRASH_RECORD", sequence.to_string())
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(99),
            "record {sequence}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let (client, model, adapter) = setup();
        let runtime = crate::Runtime::new();
        let session = runtime
            .open_session(
                SessionOptions {
                    workspace: unrestricted_workspace(root.path()),
                    ..SessionOptions::new(client, model)
                },
                &session_dir,
            )
            .await
            .unwrap();
        assert_eq!(adapter.calls(), 0);
        let last_run = session.snapshot().latest_run.unwrap();
        assert_eq!(
            last_run.status,
            if sequence == 17 {
                RunStatus::Completed
            } else {
                RunStatus::Incomplete
            }
        );
        assert_eq!(root.path().join("side-effect").exists(), sequence >= 10);
        assert_eq!(session.snapshot().session.status, SessionStatus::Idle);
        runtime.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn cancelled_wait_futures_do_not_accumulate_while_other_clients_wait() {
    let root = tempfile::tempdir().unwrap();
    let mut session = memory_session(root.path()).await.unwrap();
    let run = session
        .submit(Input::from("queued"), None, None)
        .await
        .unwrap();
    let (persistent, _received) = oneshot::channel();
    session
        .command(Command::Wait {
            run_id: run.id.clone(),
            reply: persistent,
        })
        .await;
    for _ in 0..1000 {
        let (reply, receive) = oneshot::channel();
        session
            .command(Command::Wait {
                run_id: run.id.clone(),
                reply,
            })
            .await;
        drop(receive);
    }
    assert_eq!(session.waiters[&run.id].len(), 2);
}

#[tokio::test]
async fn close_services_a_core_commit_that_is_already_waiting_for_acknowledgement() {
    let root = tempfile::tempdir().unwrap();
    let mut session = memory_session(root.path()).await.unwrap();
    let run = session
        .submit(Input::from("accepted"), None, None)
        .await
        .unwrap();
    loop {
        std::future::poll_fn(|cx| {
            assert!(
                session
                    .active
                    .as_mut()
                    .unwrap()
                    .future
                    .as_mut()
                    .poll(cx)
                    .is_pending()
            );
            std::task::Poll::Ready(())
        })
        .await;
        let request = session
            .requests
            .try_recv()
            .expect("Core waits on an owner request");
        if matches!(request, Request::Commit { .. }) {
            session
                .request_tx
                .try_send(request)
                .unwrap_or_else(|_| panic!("request queue has room"));
            break;
        }
        session.request(request).await;
    }
    let runtime = crate::Runtime::new();
    let handle = runtime.register_test(session).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), handle.close())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(handle.snapshot().session.status, SessionStatus::Closed);
    assert_eq!(
        handle.wait(&run.id).await.unwrap().status,
        RunStatus::Cancelled
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn storage_failure_replies_to_core_and_close_reaps_the_started_tool() {
    let root = tempfile::tempdir().unwrap();
    let store_root = root.path().join("sessions");
    let sid = SessionId::try_new("ses_faultedtool").unwrap();
    let session_dir = store_root.join(sid.as_str());
    let events = vec![
        AdapterEvent::BlockStart {
            index: 0,
            kind: BlockKind::ToolCall,
        },
        AdapterEvent::BlockDelta {
            index: 0,
            delta: ContentDelta::ToolCall {
                id: "shell".into(),
                name: "bash".into(),
                arguments: json!({
                    "command": "printf started > started; sleep 30; printf escaped > escaped"
                })
                .to_string(),
            },
        },
        AdapterEvent::BlockEnd {
            index: 0,
            replay: None,
        },
        AdapterEvent::Done {
            reason: StopReason::ToolUse,
        },
    ]
    .into_iter()
    .map(ScriptStep::Event)
    .collect();
    let (client, model, _) = setup_with_scripts(vec![events]);
    let runtime = crate::Runtime::new();
    let options = SessionOptions {
        workspace: unrestricted_workspace(root.path()),
        ..SessionOptions::new(client, model)
    };
    let handle = runtime
        .create_session(SessionOptions {
            session_id: Some(sid),
            persistence: SessionPersistence::Persisted {
                store_root: store_root.clone(),
            },
            ..options.clone()
        })
        .await
        .unwrap();
    let run = handle.submit(Input::from("start")).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while !root.path().join("started").exists() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    handle
        .fail_at(handle.snapshot().session.record_seq.value() + 1)
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), handle.close())
        .await
        .unwrap()
        .unwrap();
    assert!(handle.wait(&run.id).await.is_err());
    assert!(!root.path().join("escaped").exists());
    // Keeping the old handle cannot retain the writer after the task joins.
    let reopened = runtime.open_session(options, &session_dir).await.unwrap();
    let last_run = reopened.snapshot().latest_run.unwrap();
    assert_eq!(last_run.status, RunStatus::Incomplete);
    assert_eq!(
        last_run.incomplete_details.unwrap().reason,
        IncompleteReason::Interrupted
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn summary_revision_tracks_history_but_not_queued_steering() {
    let root = tempfile::tempdir().unwrap();
    let mut session = memory_session(root.path()).await.unwrap();
    let session_id = session.state().session_id().clone();
    let first = run_id_for_number(1);
    session
        .commit(LogEvent::RunAccepted(RunAcceptedEvent {
            run_id: first.clone(),
            parts: text_parts("first"),
            max_steps: 32,
            created_at: Timestamp::now_utc(),
        }))
        .await
        .unwrap();
    session
        .commit(LogEvent::RunStarted {
            run_id: first.clone(),
            started_at: Timestamp::now_utc(),
        })
        .await
        .unwrap();
    session.append_plain(user("first")).await.unwrap();
    session.append_plain(assistant(None)).await.unwrap();
    session
        .commit(LogEvent::RunSettled {
            run: settled_run(&session_id, first, RunStatus::Completed, Some("done")),
        })
        .await
        .unwrap();
    let run = session
        .submit(Input::from("next"), None, None)
        .await
        .unwrap();
    session
        .commit(LogEvent::RunStarted {
            run_id: run.id.clone(),
            started_at: Timestamp::now_utc(),
        })
        .await
        .unwrap();
    session.append_plain(user("next")).await.unwrap();

    let revision = session.revision;
    let compiled = session.compile_session_context().unwrap();
    let plan = plan_compaction(
        session.state(),
        &compiled,
        &session.frozen_env,
        None,
        ContextTrigger::Auto,
        None,
        None,
        true,
        None,
        revision,
    )
    .unwrap()
    .unwrap();

    session
        .enqueue(&run.id, Input::from("steering"), InputDelivery::Steer)
        .await
        .unwrap();
    assert_eq!(
        session.revision, revision,
        "acceptance does not change model context"
    );
    session
        .commit_in_run_compaction(&run.id, plan.clone(), "first task completed".into(), None)
        .await
        .unwrap();
    let next_revision = session.revision;
    let compiled_after = session.compile_session_context().unwrap();
    let stale_plan = CompactionPlan {
        revision_at_plan: next_revision,
        head_at_plan: session.state().tree().head().cloned().unwrap(),
        ..plan
    };
    let _ = compiled_after;
    session.append_plain(user("steering")).await.unwrap();
    assert!(
        session
            .commit_in_run_compaction(&run.id, stale_plan, "first task completed".into(), None)
            .await
            .unwrap_err()
            .to_string()
            .contains("context changed")
    );
}

#[tokio::test]
async fn display_order_preserves_tool_preparation_and_last_delta_before_settlement() {
    for close_during_stream in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let mut scripts = scripts();
        if close_during_stream {
            let response = &mut scripts[1];
            response.insert(
                response.len() - 1,
                ScriptStep::Barrier(Arc::new(tokio::sync::Notify::new())),
            );
        }
        let (client, model, _) = setup_with_scripts(scripts);
        let runtime = crate::Runtime::new();
        let handle = runtime
            .create_session(SessionOptions {
                workspace: unrestricted_workspace(root.path()),
                ..SessionOptions::new(client, model)
            })
            .await
            .unwrap();
        let mut observer = handle.subscribe();
        let run = handle.submit(Input::from("write")).await.unwrap();
        let mut events = Vec::new();
        loop {
            let event = tokio::time::timeout(std::time::Duration::from_secs(3), observer.recv())
                .await
                .unwrap()
                .unwrap();
            let is_delta = matches!(
                event.payload,
                ServerEventPayload::ItemDelta {
                    delta: ItemDelta::TextDelta { .. },
                    ..
                }
            );
            events.push(event);
            if is_delta {
                break;
            }
        }
        if close_during_stream {
            handle.close().await.unwrap();
        }
        let result = handle.wait(&run.id).await.unwrap();
        assert_eq!(
            result.status,
            if close_during_stream {
                RunStatus::Cancelled
            } else {
                RunStatus::Completed
            }
        );
        loop {
            let event = tokio::time::timeout(std::time::Duration::from_secs(3), observer.recv())
                .await
                .unwrap()
                .unwrap();
            let settled = matches!(event.payload, ServerEventPayload::RunCompleted { .. });
            events.push(event);
            if settled {
                break;
            }
        }
        let preparing = events
            .iter()
            .position(|event| match &event.payload {
                ServerEventPayload::ItemStarted { item, .. } => {
                    matches!(item.as_ref(), Item::ToolCall { .. })
                }
                ServerEventPayload::ItemDelta {
                    delta: ItemDelta::ToolArgumentsDelta { .. },
                    ..
                } => true,
                _ => false,
            })
            .unwrap();
        let tool_settled = events
            .iter()
            .position(|event| match &event.payload {
                ServerEventPayload::ItemCompleted { item, .. } => {
                    matches!(item.as_ref(), Item::ToolCall { .. })
                }
                _ => false,
            })
            .unwrap();
        let delta = events
            .iter()
            .position(|event| {
                matches!(
                    event.payload,
                    ServerEventPayload::ItemDelta {
                        delta: ItemDelta::TextDelta { .. },
                        ..
                    }
                )
            })
            .unwrap();
        assert!(preparing < tool_settled);
        assert!(tool_settled < delta);
        assert!(delta < events.len() - 1);
        assert!(events.windows(2).all(|pair| {
            pair[0].event_seq < pair[1].event_seq && pair[0].record_seq <= pair[1].record_seq
        }));
        runtime.shutdown().await.unwrap();
    }
}

fn unrestricted_workspace(cwd: impl Into<std::path::PathBuf>) -> crate::WorkspaceOptions {
    let mut options = crate::WorkspaceOptions::new(cwd);
    options.permissions.mode = crate::ApprovalMode::FullAccess;
    options
}

async fn test_allow(session: &mut Session, run_id: &RunId, call: &ToolCall) -> Sequence {
    let rec = recorded_call(call);
    let node_id = session.state().declared_call(run_id, &rec).unwrap();
    let item_id = session
        .state()
        .tool_item_id(&node_id, &call.id)
        .unwrap_or_else(|| node_id.clone());
    session
        .commit(LogEvent::PermissionDecided(PermissionDecidedEvent {
            run_id: run_id.clone(),
            node_id,
            item_id,
            call_id: call.id.clone(),
            approval_id: None,
            outcome: ApprovalOutcome::Allowed,
            reason: "test fixture".into(),
            origin: ToolOrigin::Builtin,
            rule_id: None,
            scope: None,
        }))
        .await
        .unwrap()
}

#[path = "approval_tests.rs"]
mod approval_tests;
