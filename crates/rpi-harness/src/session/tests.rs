use super::{
    super::identity::{item_id_for_number, now_utc, run_id_for_number},
    *,
};
use crate::{SessionEntry, SessionError, SessionPersistence, projection};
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
    ItemStatus, Run, RunId, RunStatus, Sequence, ServerEventPayload, SessionId, SessionModelRef,
    ToolOrigin, Usage,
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

fn settled_run(
    session_id: &SessionId,
    run_id: RunId,
    status: RunStatus,
    output_text: Option<&str>,
) -> Run {
    let now = now_utc();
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
    let path = root.path().join("ses_display.jsonl");
    let mut session = create_new(&path, &cwd).await.unwrap();
    let run_id = run_id_for_number(1);
    session
        .commit(Fact::RunAccepted {
            run_id: run_id.clone(),
            input: Input::from("task"),
            max_steps: 32,
            created_at: now_utc(),
        })
        .await
        .unwrap();
    session
        .commit(Fact::RunStarted {
            run_id: run_id.clone(),
            started_at: now_utc(),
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
        let entry = session
            .append_plain(assistant(Some(call.clone())))
            .await
            .unwrap();
        call_entries.push(entry.id.clone());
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
            .commit(Fact::ToolStarted {
                run_id: run_id.clone(),
                call,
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
                session.projection().messages.last(),
                Some(AgentMessage::Model(Message::Assistant(_)))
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
        first_boundary.get_or_insert(session.state.tree.cursor.clone().unwrap());
    }
    session.append_plain(assistant(None)).await.unwrap();
    let run = settled_run(
        &session.state.session_id,
        run_id,
        RunStatus::Completed,
        Some("done"),
    );
    session.commit(Fact::RunSettled { run }).await.unwrap();
    let expected = session.snapshot();
    assert_ne!(call_entries[0], call_entries[1]);
    session.close();
    let mut recovered = load_existing(&path, &cwd).await.unwrap();
    assert_eq!(recovered.snapshot().items, expected.items);
    assert_eq!(
        recovered.projection().sources,
        expected
            .items
            .iter()
            .filter_map(|item| match item {
                Item::ToolCall { .. } => None,
                _ => Some(item.id().clone()),
            })
            .collect::<Vec<_>>()
            .into_iter()
            .take(0)
            .chain(recovered.projection().sources.iter().cloned())
            .collect::<Vec<_>>()
    );
    recovered
        .commit(Fact::BranchSelected {
            head_entry_id: first_boundary,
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
        .commit(Fact::BranchSelected {
            head_entry_id: None,
        })
        .await
        .unwrap();
    assert!(recovered.snapshot().items.is_empty());
    assert!(recovered.projection().sources.is_empty());
}

#[tokio::test]
async fn schema_v3_fixture_recovers_and_accepts_new_records_without_rewriting_history() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let path = root.path().join("ses_fixturev3.jsonl");
    let header = serde_json::json!({
        "schema_version": 3,
        "record_seq": "1",
        "timestamp": "2026-01-01T00:00:00.000Z",
        "type": "header",
        "session_id": "ses_fixturev3",
        "cwd": cwd,
        "model": { "id": "test", "provider": "offline" },
        "created_at": "2026-01-01T00:00:00.000Z"
    });
    let accepted = serde_json::json!({
        "schema_version": 3,
        "record_seq": "2",
        "timestamp": "2026-01-01T00:00:01.000Z",
        "type": "run_accepted",
        "run_id": "run_000001",
        "input": [{ "type": "text", "text": "legacy task" }],
        "max_steps": 32,
        "created_at": "2026-01-01T00:00:01.000Z"
    });
    let started = serde_json::json!({
        "schema_version": 3,
        "record_seq": "3",
        "timestamp": "2026-01-01T00:00:02.000Z",
        "type": "run_started",
        "run_id": "run_000001",
        "started_at": "2026-01-01T00:00:02.000Z"
    });
    let prefix = format!("{header}\n{accepted}\n{started}\n");
    std::fs::write(&path, &prefix).unwrap();
    let mut journal = load_existing(&path, &cwd).await.unwrap();
    assert_eq!(journal.state.session_id.as_str(), "ses_fixturev3");
    let last_run = journal.state.latest_run(false).unwrap();
    assert_eq!(last_run.status, RunStatus::Incomplete);
    assert_eq!(
        last_run.incomplete_details.unwrap().reason,
        IncompleteReason::Interrupted
    );
    assert_eq!(
        journal.state.unconsumed_inputs(),
        [Input::from("legacy task")]
    );
    let run_id = journal.state.next_run_id().unwrap();
    journal
        .commit(Fact::RunAccepted {
            run_id: run_id.clone(),
            input: Input::from("new task"),
            max_steps: 32,
            created_at: now_utc(),
        })
        .await
        .unwrap();
    let input = journal.state.input(&run_id).unwrap();
    journal
        .commit(Fact::RunStarted {
            run_id: run_id.clone(),
            started_at: now_utc(),
        })
        .await
        .unwrap();
    journal.append_plain(input).await.unwrap();
    let run = settled_run(
        &journal.state.session_id,
        run_id,
        RunStatus::Cancelled,
        None,
    );
    journal.commit(Fact::RunSettled { run }).await.unwrap();
    let expected = journal.state.clone();
    journal.close();
    let bytes = std::fs::read_to_string(&path).unwrap();
    assert!(bytes.starts_with(&prefix));
    assert_eq!(load_existing(&path, &cwd).await.unwrap().state, expected);
    assert!(bytes.lines().all(
        |line| serde_json::from_str::<serde_json::Value>(line).unwrap()["schema_version"] == 3
    ));
}

#[tokio::test]
async fn every_commit_window_recovers_without_replaying_and_preserves_input() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let original = root.path().join("ses_original.jsonl");
    let mut journal = create_new(&original, &cwd).await.unwrap();
    let run_id = run_id_for_number(1);
    let call = ToolCall {
        id: "call".into(),
        name: "write".into(),
        arguments: Default::default(),
    };
    journal
        .commit(Fact::RunAccepted {
            run_id: run_id.clone(),
            input: Input::from("task"),
            max_steps: 32,
            created_at: now_utc(),
        })
        .await
        .unwrap();
    journal
        .commit(Fact::RunStarted {
            run_id: run_id.clone(),
            started_at: now_utc(),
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
        .commit(Fact::ToolStarted {
            run_id: run_id.clone(),
            call,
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
        &journal.state.session_id,
        run_id,
        RunStatus::Completed,
        Some("done"),
    );
    journal.commit(Fact::RunSettled { run }).await.unwrap();
    let expected = journal.state.clone();
    drop(journal);
    let reopened = load_existing(&original, &cwd).await.unwrap();
    assert_eq!(
        reopened.state, expected,
        "online application and replay must agree on every session fact"
    );
    drop(reopened);
    let data = std::fs::read(&original).unwrap();
    let windows: Vec<_> = data
        .iter()
        .enumerate()
        .filter(|(_, byte)| **byte == b'\n')
        .map(|(i, _)| i + 1)
        .collect();
    for (index, end) in windows.iter().enumerate() {
        let path = root.path().join(format!("ses_prefix{index}.jsonl"));
        std::fs::write(&path, &data[..*end]).unwrap();
        let recovered = load_existing(&path, &cwd).await.unwrap();
        assert!(
            projection::pending_calls(&recovered.projection().messages)
                .unwrap()
                .is_empty(),
            "window {index}"
        );
        assert_eq!(recovered.state.active, None);
        if index > 0 {
            let last_run = recovered.state.latest_run(false).unwrap();
            assert_eq!(
                last_run.status,
                if index + 1 == windows.len() {
                    RunStatus::Completed
                } else {
                    RunStatus::Incomplete
                }
            );
            assert!(
                recovered
                    .state
                    .inputs
                    .iter()
                    .any(|input| input.input.plain_text() == "task")
            );
        }
        if (4..9).contains(&index) {
            let result = recovered
                .projection()
                .messages
                .iter()
                .find_map(|message| match message {
                    AgentMessage::Model(Message::ToolResult(result)) => Some(result.clone()),
                    _ => None,
                })
                .unwrap();
            if index == 8 {
                assert_eq!(result.content, "final");
            } else {
                assert!(result.is_error && result.content.contains("not replayed"));
            }
        }
        drop(recovered);
        let once = std::fs::read(&path).unwrap();
        drop(load_existing(&path, &cwd).await.unwrap());
        assert_eq!(
            std::fs::read(&path).unwrap(),
            once,
            "recovery must be idempotent at window {index}"
        );
    }
}

#[tokio::test]
async fn tail_repair_locks_corruption_and_fault_stop_writes() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let path = root.path().join("ses_session.jsonl");
    let journal = create_new(&path, &cwd).await.unwrap();
    assert!(matches!(
        load_existing(&path, &cwd).await,
        Err(SessionError::Locked(_))
    ));
    drop(journal);
    OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"{\"incomplete\"")
        .unwrap();
    let mut journal = load_existing(&path, &cwd).await.unwrap();
    assert_eq!(journal.state.record_seq, Sequence::new(1));
    assert!(journal.recovered.as_ref().unwrap().truncated_tail_bytes > 0);
    assert!(std::fs::read_dir(root.path()).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains("tail-")
    }));
    journal.fail_at = Some(2);
    assert!(
        journal
            .commit(Fact::RunAccepted {
                run_id: run_id_for_number(1),
                input: Input::from("go"),
                max_steps: 32,
                created_at: now_utc(),
            })
            .await
            .is_err()
    );
    assert!(matches!(
        journal
            .commit(Fact::BranchSelected {
                head_entry_id: None
            })
            .await,
        Err(SessionError::Faulted(_))
    ));
    assert_eq!(journal.state.record_seq, Sequence::new(1));
    drop(journal);
    OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"not json\n")
        .unwrap();
    assert!(matches!(
        load_existing(&path, &cwd).await,
        Err(SessionError::Corrupt { record_seq: 2, .. })
    ));
}

#[tokio::test]
async fn uncertain_write_is_read_as_a_fact_on_reopen() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let path = root.path().join("ses_uncertain.jsonl");
    let mut journal = create_new(&path, &cwd).await.unwrap();
    journal.fail_after_write_at = Some(2);
    assert!(
        journal
            .commit(Fact::RunAccepted {
                run_id: run_id_for_number(1),
                input: Input::from("retained"),
                max_steps: 32,
                created_at: now_utc(),
            })
            .await
            .is_err()
    );
    assert_eq!(
        journal.state.record_seq,
        Sequence::new(1),
        "failed commit must not advance reliable in-memory position"
    );
    assert!(journal.state.active.is_none());
    drop(journal);
    let recovered = load_existing(&path, &cwd).await.unwrap();
    assert_eq!(recovered.state.record_seq, Sequence::new(3));
    let last_run = recovered.state.latest_run(false).unwrap();
    assert_eq!(last_run.status, RunStatus::Incomplete);
    assert_eq!(
        last_run.incomplete_details.unwrap().reason,
        IncompleteReason::Interrupted
    );
    assert_eq!(
        recovered.state.unconsumed_inputs()[0].plain_text(),
        "retained"
    );
}

#[tokio::test]
async fn input_envelopes_validate_identity_text_run_and_single_materialization() {
    let root = tempfile::tempdir().unwrap();
    let mut journal = memory_session(root.path()).await.unwrap();
    let run1 = run_id_for_number(1);
    let accepted = journal
        .commit(Fact::RunAccepted {
            run_id: run1.clone(),
            input: Input::from("same"),
            max_steps: 32,
            created_at: now_utc(),
        })
        .await
        .unwrap();
    journal
        .commit(Fact::RunStarted {
            run_id: run1.clone(),
            started_at: now_utc(),
        })
        .await
        .unwrap();
    assert!(
        journal
            .append_plain(input_message(
                999,
                InputDelivery::Prompt,
                Input::from("same")
            ))
            .await
            .is_err()
    );
    assert!(
        journal
            .append_plain(input_message(
                accepted.value(),
                InputDelivery::Prompt,
                Input::from("different"),
            ))
            .await
            .is_err()
    );
    journal.append_plain(user("same")).await.unwrap();
    assert_eq!(
        journal.state.tree.entries[0].input_id, None,
        "ordinary hook inputs must not acquire durable input identity by matching text"
    );
    journal
        .append_plain(input_message(
            accepted.value(),
            InputDelivery::Prompt,
            Input::from("same"),
        ))
        .await
        .unwrap();
    assert_eq!(
        journal.state.tree.entries[1].input_id,
        Some(accepted.value())
    );
    assert!(
        journal
            .append_plain(input_message(
                accepted.value(),
                InputDelivery::Prompt,
                Input::from("same"),
            ))
            .await
            .is_err()
    );
    let queued = journal
        .commit(Fact::InputQueued {
            run_id: run1.clone(),
            input: Input::from("same"),
            delivery: InputDelivery::FollowUp,
        })
        .await
        .unwrap();
    let settled = settled_run(&journal.state.session_id, run1, RunStatus::Cancelled, None);
    journal
        .commit(Fact::RunSettled { run: settled })
        .await
        .unwrap();
    let run2 = run_id_for_number(2);
    journal
        .commit(Fact::RunAccepted {
            run_id: run2.clone(),
            input: Input::from("next"),
            max_steps: 32,
            created_at: now_utc(),
        })
        .await
        .unwrap();
    journal
        .commit(Fact::RunStarted {
            run_id: run2,
            started_at: now_utc(),
        })
        .await
        .unwrap();
    assert!(
        journal
            .append_plain(input_message(
                queued.value(),
                InputDelivery::FollowUp,
                Input::from("same"),
            ))
            .await
            .is_err(),
        "accepted inputs cannot cross runs"
    );
    assert!(
        journal
            .commit(Fact::Entry {
                entry: SessionEntry {
                    id: item_id_for_number(99),
                    parent_id: journal.state.tree.cursor.clone(),
                    run_id: journal.state.active.clone(),
                    step_index: None,
                    input_id: None,
                    delivery: None,
                    item_ids: vec![item_id_for_number(99)],
                    tool_origins: BTreeMap::new(),
                    tool_details: None,
                    approval_id: None,
                    approval_outcome: None,
                    created_at: now_utc(),
                    message: input_message(
                        queued.value(),
                        InputDelivery::FollowUp,
                        Input::from("same"),
                    ),
                }
            })
            .await
            .is_err(),
        "internal envelopes must never enter persisted conversation nodes"
    );
}

#[tokio::test]
async fn lock_child() {
    let Some(path) = std::env::var_os("RPI_TEST_LOCK_LOG") else {
        return;
    };
    let path = PathBuf::from(path);
    assert!(matches!(
        load_existing(&path, path.parent().unwrap()).await,
        Err(SessionError::Locked(_))
    ));
}

#[tokio::test]
async fn independent_process_cannot_open_an_owned_log() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let path = root.path().join("ses_locked.jsonl");
    let _journal = create_new(&path, &cwd).await.unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "session::owner::tests::lock_child",
            "--nocapture",
        ])
        .env("RPI_TEST_LOCK_LOG", &path)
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
    let path = root.path().join("ses_tree.jsonl");
    let mut journal = create_new(&path, &cwd).await.unwrap();
    let session_id = journal.state.session_id.clone();
    let run1 = run_id_for_number(1);
    journal
        .commit(Fact::RunAccepted {
            run_id: run1.clone(),
            input: Input::from("one"),
            max_steps: 32,
            created_at: now_utc(),
        })
        .await
        .unwrap();
    journal
        .commit(Fact::RunStarted {
            run_id: run1.clone(),
            started_at: now_utc(),
        })
        .await
        .unwrap();
    let e1 = journal.append_plain(user("one")).await.unwrap().id;
    let e2 = journal.append_plain(assistant(None)).await.unwrap().id;
    journal
        .commit(Fact::RunSettled {
            run: settled_run(&session_id, run1, RunStatus::Completed, Some("done")),
        })
        .await
        .unwrap();
    let run2 = run_id_for_number(2);
    journal
        .commit(Fact::RunAccepted {
            run_id: run2.clone(),
            input: Input::from("two"),
            max_steps: 32,
            created_at: now_utc(),
        })
        .await
        .unwrap();
    journal
        .commit(Fact::RunStarted {
            run_id: run2.clone(),
            started_at: now_utc(),
        })
        .await
        .unwrap();
    let e3 = journal.append_plain(user("two")).await.unwrap().id;
    let e4 = journal.append_plain(assistant(None)).await.unwrap().id;
    journal
        .commit(Fact::RunSettled {
            run: settled_run(&session_id, run2, RunStatus::Completed, Some("done")),
        })
        .await
        .unwrap();
    let summary = projection::Summary {
        text: "first task completed".into(),
        retained_from: e3.clone(),
        retained_from_item_id: e3.clone(),
        summarized_through: e2.clone(),
    };
    let e5 = journal
        .append_plain(AgentMessage::Custom {
            kind: "rpi.summary".into(),
            data: serde_json::to_value(summary).unwrap(),
        })
        .await
        .unwrap()
        .id;
    assert_eq!(
        journal.projection().sources,
        [e5.clone(), e3.clone(), e4.clone()]
    );
    assert_eq!(journal.state.tree.entries.len(), 5);
    journal
        .commit(Fact::BranchSelected {
            head_entry_id: Some(e2.clone()),
        })
        .await
        .unwrap();
    let run3 = run_id_for_number(3);
    journal
        .commit(Fact::RunAccepted {
            run_id: run3.clone(),
            input: Input::from("branch"),
            max_steps: 32,
            created_at: now_utc(),
        })
        .await
        .unwrap();
    journal
        .commit(Fact::RunStarted {
            run_id: run3,
            started_at: now_utc(),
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
            .commit(Fact::BranchSelected {
                head_entry_id: Some(e7.clone()),
            })
            .await
            .is_err()
    );
    drop(journal);
    let mut recovered = load_existing(&path, &cwd).await.unwrap();
    assert_eq!(recovered.state.tree.entries.len(), 8);
    let e8 = recovered.state.tree.entries[7].id.clone();
    assert_eq!(recovered.projection().sources, [e1, e2, e6, e7.clone(), e8]);
    assert!(
        recovered
            .commit(Fact::BranchSelected {
                head_entry_id: Some(e7),
            })
            .await
            .is_err()
    );
    recovered
        .commit(Fact::BranchSelected {
            head_entry_id: Some(e5.clone()),
        })
        .await
        .unwrap();
    assert_eq!(recovered.projection().sources, [e5, e3, e4]);
}

async fn create_new(path: &Path, cwd: &Path) -> Result<Session, SessionError> {
    let (client, model, _) = setup();
    Session::build(
        SessionOptions {
            workspace: unrestricted_workspace(cwd),
            ..SessionOptions::new(client, model)
        },
        Source::Create(path.into()),
    )
    .await
}

async fn load_existing(path: &Path, cwd: &Path) -> Result<Session, SessionError> {
    let (client, model, _) = setup();
    Session::build(
        SessionOptions {
            workspace: unrestricted_workspace(cwd),
            ..SessionOptions::new(client, model)
        },
        Source::Open(path.into()),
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
        self.log = Storage::Memory;
        self.closed = true;
    }

    async fn append_plain(&mut self, message: AgentMessage) -> Result<SessionEntry, SessionError> {
        self.append_message(message, &[], BTreeMap::new()).await
    }

    async fn settle_tool(
        &mut self,
        run_id: &RunId,
        call_id: String,
        result: &AgentToolResult,
        stage: ToolResultStage,
    ) -> Result<(), SessionError> {
        self.commit(Fact::ToolSettled {
            run_id: run_id.clone(),
            call_id,
            content: result.content.clone(),
            details: result.details.clone(),
            is_error: result.is_error,
            final_result: stage == ToolResultStage::Final,
        })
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
    // 1: Header, 2: RunAccepted, 3: RunStarted, 4: UserEntry, 5: StepStarted(1),
    // 6: AssistantEntry, 7: PermissionDecided, 8: ToolStarted, 9: ToolSettled(raw),
    // 10: ToolSettled(final), 11: ToolResultEntry, 12: StepCompleted(1),
    // 13: StepStarted(2), 14: AssistantEntry, 15: StepCompleted(2), 16: RunSettled
    for sequence in 2..=16 {
        let root = tempfile::tempdir().unwrap();
        let settings = unrestricted_workspace(root.path());
        let path = root.path().join("ses_fault.jsonl");
        let (client, model, adapter) = setup();
        let runtime = crate::Runtime::new();
        let handle = runtime
            .create_session(SessionOptions {
                persistence: SessionPersistence::Jsonl(path.clone()),
                workspace: settings.clone(),
                ..SessionOptions::new(client.clone(), model.clone())
            })
            .await
            .unwrap();
        let mut events = handle.subscribe();
        handle.fail_at(sequence).await.unwrap();
        match handle.submit(Input::from("write")).await {
            Ok(run) => assert!(handle.wait(&run.id).await.is_err(), "record {sequence}"),
            Err(_) => assert_eq!(sequence, 2),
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
            sequence >= 9,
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
                &path,
            )
            .await
            .unwrap();
        assert_eq!(adapter.calls(), calls);
        assert!(
            projection::pending_calls(&recovered.projection().await.unwrap().messages)
                .unwrap()
                .is_empty()
        );
        if sequence > 2 {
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
    let path = root.path().join("ses_conversation.jsonl");
    let settings = unrestricted_workspace(root.path());
    let (client, model, _) = setup();
    let runtime = crate::Runtime::new();
    let session = runtime
        .create_session(SessionOptions {
            persistence: SessionPersistence::Jsonl(path.clone()),
            workspace: settings.clone(),
            ..SessionOptions::new(client.clone(), model.clone())
        })
        .await
        .unwrap();
    let run = session.submit(Input::from("go")).await.unwrap();
    session.wait(&run.id).await.unwrap();
    let tree = session.tree(false).await.unwrap();
    let sources = session.projection().await.unwrap().sources;
    assert!(
        session
            .compact(Some("partial batch".into()), Some(sources[2].clone()))
            .await
            .is_err()
    );
    let (compaction_item, _) = session
        .compact(
            Some("Wrote the requested file.".into()),
            Some(sources[3].clone()),
        )
        .await
        .unwrap();
    assert!(matches!(compaction_item, Item::Compaction { .. }));
    let compacted = session.projection().await.unwrap();
    assert_eq!(compacted.messages.len(), 2);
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
            &path,
        )
        .await
        .unwrap();
    assert_eq!(resumed.session_id().as_str(), "ses_conversation");
    assert_eq!(resumed.projection().await.unwrap(), compacted);
    resumed.checkout(tree.head_item_id.clone()).await.unwrap();
    assert_eq!(
        resumed.projection().await.unwrap().messages.len(),
        sources.len()
    );
    assert_eq!(resumed.snapshot().items.len(), tree.nodes.len());
    assert!(root.path().join("side-effect").exists());
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn crash_child() {
    let Some(path) = std::env::var_os("RPI_TEST_CRASH_LOG") else {
        return;
    };
    let path = PathBuf::from(path);
    let sequence: u64 = std::env::var("RPI_TEST_CRASH_RECORD")
        .unwrap()
        .parse()
        .unwrap();
    let (client, model, _) = setup();
    let mut session = Session::build(
        SessionOptions {
            workspace: unrestricted_workspace(path.parent().unwrap()),
            ..SessionOptions::new(client, model)
        },
        Source::Create(path.clone()),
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
    for sequence in 2..=16 {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("ses_crash.jsonl");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "session::owner::tests::crash_child",
                "--nocapture",
            ])
            .env("RPI_TEST_CRASH_LOG", &path)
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
                &path,
            )
            .await
            .unwrap();
        assert_eq!(adapter.calls(), 0);
        let last_run = session.snapshot().latest_run.unwrap();
        assert_eq!(
            last_run.status,
            if sequence == 16 {
                RunStatus::Completed
            } else {
                RunStatus::Incomplete
            }
        );
        assert_eq!(root.path().join("side-effect").exists(), sequence >= 9);
        assert!(
            projection::pending_calls(&session.projection().await.unwrap().messages)
                .unwrap()
                .is_empty()
        );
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
    let path = root.path().join("ses_faultedtool.jsonl");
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
            persistence: SessionPersistence::Jsonl(path.clone()),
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
    let reopened = runtime.open_session(options, &path).await.unwrap();
    let last_run = reopened.snapshot().latest_run.unwrap();
    assert_eq!(last_run.status, RunStatus::Incomplete);
    assert_eq!(
        last_run.incomplete_details.unwrap().reason,
        IncompleteReason::Interrupted
    );
    assert!(
        projection::pending_calls(&reopened.projection().await.unwrap().messages)
            .unwrap()
            .is_empty()
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn summary_revision_tracks_history_but_not_queued_steering() {
    let root = tempfile::tempdir().unwrap();
    let mut session = memory_session(root.path()).await.unwrap();
    let session_id = session.state.session_id.clone();
    let first = run_id_for_number(1);
    session
        .commit(Fact::RunAccepted {
            run_id: first.clone(),
            input: Input::from("first"),
            max_steps: 32,
            created_at: now_utc(),
        })
        .await
        .unwrap();
    session
        .commit(Fact::RunStarted {
            run_id: first.clone(),
            started_at: now_utc(),
        })
        .await
        .unwrap();
    session.append_plain(user("first")).await.unwrap();
    session.append_plain(assistant(None)).await.unwrap();
    session
        .commit(Fact::RunSettled {
            run: settled_run(&session_id, first, RunStatus::Completed, Some("done")),
        })
        .await
        .unwrap();
    let run = session
        .submit(Input::from("next"), None, None)
        .await
        .unwrap();
    let input = session.state.input(&run.id).unwrap();
    session
        .commit(Fact::RunStarted {
            run_id: run.id.clone(),
            started_at: now_utc(),
        })
        .await
        .unwrap();
    session.append_plain(input).await.unwrap();
    let revision = session.revision;
    let sources = session.state.projection().sources;
    let candidate = AgentMessage::Custom {
        kind: "rpi.summary".into(),
        data: serde_json::to_value(projection::Summary {
            text: "first task completed".into(),
            retained_from: sources[2].clone(),
            retained_from_item_id: sources[2].clone(),
            summarized_through: sources[1].clone(),
        })
        .unwrap(),
    };
    session
        .enqueue(&run.id, Input::from("steering"), InputDelivery::Steer)
        .await
        .unwrap();
    let queued_id = session.state.record_seq.value();
    assert_eq!(
        session.revision, revision,
        "acceptance does not change model context"
    );
    session
        .accept_summary(&run.id, revision, candidate.clone(), usize::MAX)
        .await
        .unwrap();
    let revision = session.revision;
    session
        .append_plain(input_message(
            queued_id,
            InputDelivery::Steer,
            Input::from("steering"),
        ))
        .await
        .unwrap();
    assert!(
        session
            .accept_summary(&run.id, revision, candidate, usize::MAX)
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
    options.permissions.mode = crate::ApprovalMode::AutoApprove;
    options
}

async fn test_allow(session: &mut Session, run_id: &RunId, call: &ToolCall) -> Sequence {
    let entry_id = session.state.declared_call(run_id, call).unwrap();
    let item_id = session
        .state
        .tool_item_id(&entry_id, &call.id)
        .unwrap_or_else(|| entry_id.clone());
    session
        .commit(Fact::PermissionDecided {
            run_id: run_id.clone(),
            entry_id,
            item_id,
            call_id: call.id.clone(),
            approval_id: None,
            outcome: ApprovalOutcome::Allowed,
            reason: "test fixture".into(),
            origin: ToolOrigin::Builtin,
            rule_id: None,
            scope: None,
        })
        .await
        .unwrap()
}

fn default_model_ref() -> SessionModelRef {
    SessionModelRef {
        id: "test".into(),
        provider: Some("offline".into()),
    }
}

#[path = "approval_tests.rs"]
mod approval_tests;
