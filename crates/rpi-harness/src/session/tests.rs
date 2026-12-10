use rpi_agent::{AgentMessage, AgentToolResult, ToolResultStage};
use rpi_ai::{
    Auth, BlockKind, Client, ContentDelta, Model, ProviderOptions,
    api::scripted::{ScriptStep, ScriptedAdapter},
    stream::AdapterEvent,
};
use serde_json::json;
use std::{fs::OpenOptions, io::Write, path::PathBuf};

use super::*;
use crate::{SessionEntry, SessionError, SessionPersistence, projection};
use rpi_ai::{ApiKind, AssistantContent, AssistantMessage, StopReason, UserMessage};
use rpi_ai::{Message, ToolCall, ToolResultMessage, UserContent};
use rpi_protocol::{EntryId, PromptInput, RunId, RunOutcome, RunResult};

use rpi_ai::message::MessageOrigin;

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

#[tokio::test]
async fn tool_display_metadata_replays_by_declaring_entry_and_filters_branches() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let path = root.path().join("display.jsonl");
    let mut session = create_new(&path, &cwd).await.unwrap();
    let run_id = RunId(1);
    session
        .commit(Fact::RunAccepted {
            run_id,
            input: PromptInput {
                text: "task".into(),
            },
        })
        .await
        .unwrap();
    session.commit(Fact::RunStarted { run_id }).await.unwrap();
    session.append_message(user("task")).await.unwrap();
    let mut call_entries = Vec::new();
    let mut first_boundary = None;
    for index in 0..2 {
        let call = ToolCall {
            id: "reused-id".into(),
            name: "bash".into(),
            arguments: json!({"command":format!("command-{index}")})
                .as_object()
                .unwrap()
                .clone(),
        };
        session
            .append_message(assistant(Some(call.clone())))
            .await
            .unwrap();
        let snapshot = session.snapshot();
        call_entries.push(*snapshot.sources.last().unwrap());
        assert!(!snapshot.tool_executions.last().unwrap().started);
        let authorization_seq = test_allow(&mut session, run_id, &call).await;
        session
            .commit(Fact::ToolStarted {
                run_id,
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
            .settle_tool(run_id, "reused-id".into(), &raw, ToolResultStage::Raw)
            .await
            .unwrap();
        session
            .settle_tool(run_id, "reused-id".into(), &result, ToolResultStage::Final)
            .await
            .unwrap();
        let snapshot = session.snapshot();
        let tool = snapshot.tool_executions.last().unwrap();
        assert!(tool.started);
        assert_eq!(tool.entry_id, call_entries[index]);
        assert_eq!(
            tool.details, result.details,
            "final metadata supersedes raw output"
        );
        assert_eq!(
            tool.result.as_ref().unwrap().content,
            format!("FINAL-{index}")
        );
        assert!(
            matches!(
                snapshot.messages.last(),
                Some(AgentMessage::Model(Message::Assistant(_)))
            ),
            "tool results are visible before the conversation entry commits"
        );
        session
            .append_message(Message::ToolResult(tool.result.clone().unwrap()).into())
            .await
            .unwrap();
        first_boundary.get_or_insert(session.state.tree.cursor.unwrap());
    }
    session.append_message(assistant(None)).await.unwrap();
    session
        .commit(Fact::RunSettled {
            result: RunResult {
                run_id,
                outcome: RunOutcome::Completed,
                text: "done".into(),
                error: None,
                model_requests: 3,
            },
        })
        .await
        .unwrap();
    let expected = session.snapshot();
    assert_ne!(call_entries[0], call_entries[1]);
    session.close();
    let mut recovered = load_existing(&path, &cwd).await.unwrap();
    assert_eq!(
        recovered.snapshot().tool_executions,
        expected.tool_executions
    );
    assert_eq!(recovered.snapshot().sources, expected.sources);
    recovered
        .commit(Fact::CursorMoved {
            cursor: first_boundary,
        })
        .await
        .unwrap();
    assert_eq!(recovered.snapshot().tool_executions.len(), 1);
    assert_eq!(
        recovered.snapshot().tool_executions[0].entry_id,
        call_entries[0]
    );
    recovered
        .commit(Fact::CursorMoved { cursor: None })
        .await
        .unwrap();
    assert!(recovered.snapshot().tool_executions.is_empty());
    assert!(recovered.snapshot().sources.is_empty());
}

#[tokio::test]
async fn schema_v2_fixture_recovers_and_accepts_new_records_without_rewriting_history() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let path = root.path().join("legacy.jsonl");
    // Keep literal wire records independent of the current encoder.
    let header = serde_json::json!({
        "schema_version": 2, "record_seq": 1, "timestamp_ms": 1,
        "type": "header", "session_id": "fixture-v2", "cwd": cwd,
    });
    let prefix = format!(
        "{header}\n{}\n{}\n",
        r#"{"schema_version":2,"record_seq":2,"timestamp_ms":2,"type":"run_accepted","run_id":1,"input":{"text":"legacy task"}}"#,
        r#"{"schema_version":2,"record_seq":3,"timestamp_ms":3,"type":"run_started","run_id":1}"#
    );
    std::fs::write(&path, &prefix).unwrap();
    let mut journal = load_existing(&path, &cwd).await.unwrap();
    assert_eq!(journal.state.session_id.0, "fixture-v2");
    assert_eq!(
        journal.state.last_run.as_ref().unwrap().outcome,
        RunOutcome::Interrupted
    );
    assert_eq!(
        journal.state.unconsumed_inputs(),
        [PromptInput {
            text: "legacy task".into()
        }]
    );
    let run_id = journal.state.next_run_id().unwrap();
    journal
        .commit(Fact::RunAccepted {
            run_id,
            input: PromptInput {
                text: "new task".into(),
            },
        })
        .await
        .unwrap();
    let input = journal.state.input(run_id).unwrap();
    journal.commit(Fact::RunStarted { run_id }).await.unwrap();
    journal.append_message(input).await.unwrap();
    journal
        .commit(Fact::RunSettled {
            result: RunResult {
                run_id,
                outcome: RunOutcome::Cancelled,
                text: String::new(),
                error: None,
                model_requests: 0,
            },
        })
        .await
        .unwrap();
    let expected = journal.state.clone();
    journal.close();
    let bytes = std::fs::read_to_string(&path).unwrap();
    assert!(bytes.starts_with(&prefix));
    assert_eq!(load_existing(&path, &cwd).await.unwrap().state, expected);
    assert!(bytes.lines().all(
        |line| serde_json::from_str::<serde_json::Value>(line).unwrap()["schema_version"] == 2
    ));
}

#[tokio::test]
async fn every_commit_window_recovers_without_replaying_and_preserves_input() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let original = root.path().join("original.jsonl");
    let mut journal = create_new(&original, &cwd).await.unwrap();
    let run_id = RunId(1);
    let call = ToolCall {
        id: "call".into(),
        name: "write".into(),
        arguments: Default::default(),
    };
    journal
        .commit(Fact::RunAccepted {
            run_id,
            input: PromptInput {
                text: "task".into(),
            },
        })
        .await
        .unwrap();
    journal.commit(Fact::RunStarted { run_id }).await.unwrap();
    journal.append_message(user("task")).await.unwrap();
    journal
        .append_message(assistant(Some(call.clone())))
        .await
        .unwrap();
    let authorization_seq = test_allow(&mut journal, run_id, &call).await;
    journal
        .commit(Fact::ToolStarted {
            run_id,
            call,
            authorization_seq,
        })
        .await
        .unwrap();
    journal
        .settle_tool(
            run_id,
            "call".into(),
            &AgentToolResult::text("raw"),
            ToolResultStage::Raw,
        )
        .await
        .unwrap();
    journal
        .settle_tool(
            run_id,
            "call".into(),
            &AgentToolResult::text("final"),
            ToolResultStage::Final,
        )
        .await
        .unwrap();
    journal
        .append_message(
            Message::ToolResult(ToolResultMessage {
                tool_call_id: "call".into(),
                content: "final".into(),
                is_error: false,
            })
            .into(),
        )
        .await
        .unwrap();
    journal.append_message(assistant(None)).await.unwrap();
    journal
        .commit(Fact::RunSettled {
            result: RunResult {
                run_id,
                outcome: RunOutcome::Completed,
                text: "done".into(),
                error: None,
                model_requests: 2,
            },
        })
        .await
        .unwrap();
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
        let path = root.path().join(format!("prefix-{index}.jsonl"));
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
            assert_eq!(
                recovered.state.last_run.as_ref().unwrap().outcome,
                if index + 1 == windows.len() {
                    RunOutcome::Completed
                } else {
                    RunOutcome::Interrupted
                }
            );
            assert!(
                recovered
                    .state
                    .inputs
                    .iter()
                    .any(|input| input.input.text == "task")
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
    let path = root.path().join("session.jsonl");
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
    assert_eq!(journal.state.record_seq, 1);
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
                run_id: RunId(1),
                input: PromptInput { text: "go".into() }
            })
            .await
            .is_err()
    );
    assert!(matches!(
        journal.commit(Fact::CursorMoved { cursor: None }).await,
        Err(SessionError::Faulted(_))
    ));
    assert_eq!(journal.state.record_seq, 1);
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
    let path = root.path().join("uncertain.jsonl");
    let mut journal = create_new(&path, &cwd).await.unwrap();
    journal.fail_after_write_at = Some(2);
    assert!(
        journal
            .commit(Fact::RunAccepted {
                run_id: RunId(1),
                input: PromptInput {
                    text: "retained".into()
                }
            })
            .await
            .is_err()
    );
    assert_eq!(
        journal.state.record_seq, 1,
        "failed commit must not advance reliable in-memory position"
    );
    assert!(journal.state.active.is_none());
    drop(journal);
    let recovered = load_existing(&path, &cwd).await.unwrap();
    assert_eq!(recovered.state.record_seq, 3);
    assert_eq!(
        recovered.state.last_run.as_ref().unwrap().outcome,
        RunOutcome::Interrupted
    );
    assert_eq!(recovered.state.unconsumed_inputs()[0].text, "retained");
}

#[tokio::test]
async fn input_envelopes_validate_identity_text_run_and_single_materialization() {
    let root = tempfile::tempdir().unwrap();
    let mut journal = memory_session(root.path()).await.unwrap();
    let accepted = journal
        .commit(Fact::RunAccepted {
            run_id: RunId(1),
            input: PromptInput {
                text: "same".into(),
            },
        })
        .await
        .unwrap();
    journal
        .commit(Fact::RunStarted { run_id: RunId(1) })
        .await
        .unwrap();
    assert!(
        journal
            .append_message(input_message(
                999,
                PromptInput {
                    text: "same".into()
                }
            ))
            .await
            .is_err()
    );
    assert!(
        journal
            .append_message(input_message(
                accepted,
                PromptInput {
                    text: "different".into()
                }
            ))
            .await
            .is_err()
    );
    journal.append_message(user("same")).await.unwrap();
    assert_eq!(
        journal.state.tree.entries[0].input_id, None,
        "ordinary hook inputs must not acquire durable input identity by matching text"
    );
    journal
        .append_message(input_message(
            accepted,
            PromptInput {
                text: "same".into(),
            },
        ))
        .await
        .unwrap();
    assert_eq!(journal.state.tree.entries[1].input_id, Some(accepted));
    assert!(
        journal
            .append_message(input_message(
                accepted,
                PromptInput {
                    text: "same".into()
                }
            ))
            .await
            .is_err()
    );
    let queued = journal
        .commit(Fact::InputQueued {
            run_id: RunId(1),
            input: PromptInput {
                text: "same".into(),
            },
            steering: false,
        })
        .await
        .unwrap();
    journal
        .commit(Fact::RunSettled {
            result: RunResult {
                run_id: RunId(1),
                outcome: RunOutcome::Cancelled,
                text: String::new(),
                error: None,
                model_requests: 0,
            },
        })
        .await
        .unwrap();
    journal
        .commit(Fact::RunAccepted {
            run_id: RunId(2),
            input: PromptInput {
                text: "next".into(),
            },
        })
        .await
        .unwrap();
    journal
        .commit(Fact::RunStarted { run_id: RunId(2) })
        .await
        .unwrap();
    assert!(
        journal
            .append_message(input_message(
                queued,
                PromptInput {
                    text: "same".into()
                }
            ))
            .await
            .is_err(),
        "accepted inputs cannot cross runs"
    );
    assert!(
        journal
            .commit(Fact::Entry {
                entry: SessionEntry {
                    id: EntryId(3),
                    parent_id: journal.state.tree.cursor,
                    run_id: journal.state.active,
                    input_id: None,
                    message: input_message(
                        queued,
                        PromptInput {
                            text: "same".into()
                        }
                    )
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
    let path = root.path().join("locked.jsonl");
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
    let path = root.path().join("tree.jsonl");
    let mut journal = create_new(&path, &cwd).await.unwrap();
    let settled = |run_id| Fact::RunSettled {
        result: RunResult {
            run_id,
            outcome: RunOutcome::Completed,
            text: "done".into(),
            error: None,
            model_requests: 1,
        },
    };
    journal
        .commit(Fact::RunAccepted {
            run_id: RunId(1),
            input: PromptInput { text: "one".into() },
        })
        .await
        .unwrap();
    journal
        .commit(Fact::RunStarted { run_id: RunId(1) })
        .await
        .unwrap();
    journal.append_message(user("one")).await.unwrap();
    journal.append_message(assistant(None)).await.unwrap();
    journal.commit(settled(RunId(1))).await.unwrap();
    journal
        .commit(Fact::RunAccepted {
            run_id: RunId(2),
            input: PromptInput { text: "two".into() },
        })
        .await
        .unwrap();
    journal
        .commit(Fact::RunStarted { run_id: RunId(2) })
        .await
        .unwrap();
    journal.append_message(user("two")).await.unwrap();
    journal.append_message(assistant(None)).await.unwrap();
    journal.commit(settled(RunId(2))).await.unwrap();
    let summary = projection::Summary {
        text: "first task completed".into(),
        retained_from: EntryId(3),
        summarized_through: EntryId(2),
    };
    journal
        .append_message(AgentMessage::Custom {
            kind: "rpi.summary".into(),
            data: serde_json::to_value(summary).unwrap(),
        })
        .await
        .unwrap();
    assert_eq!(
        journal.projection().sources,
        [EntryId(5), EntryId(3), EntryId(4)]
    );
    assert_eq!(journal.state.tree.entries.len(), 5);
    journal
        .commit(Fact::CursorMoved {
            cursor: Some(EntryId(2)),
        })
        .await
        .unwrap();
    journal
        .commit(Fact::RunAccepted {
            run_id: RunId(3),
            input: PromptInput {
                text: "branch".into(),
            },
        })
        .await
        .unwrap();
    journal
        .commit(Fact::RunStarted { run_id: RunId(3) })
        .await
        .unwrap();
    journal.append_message(user("branch")).await.unwrap();
    let call = ToolCall {
        id: "new".into(),
        name: "write".into(),
        arguments: Default::default(),
    };
    journal.append_message(assistant(Some(call))).await.unwrap();
    assert!(
        journal
            .commit(Fact::CursorMoved {
                cursor: Some(EntryId(7))
            })
            .await
            .is_err()
    );
    drop(journal);
    let mut recovered = load_existing(&path, &cwd).await.unwrap();
    assert_eq!(recovered.state.tree.entries.len(), 8);
    assert_eq!(
        recovered.projection().sources,
        [EntryId(1), EntryId(2), EntryId(6), EntryId(7), EntryId(8)]
    );
    assert!(
        recovered
            .commit(Fact::CursorMoved {
                cursor: Some(EntryId(7))
            })
            .await
            .is_err()
    );
    recovered
        .commit(Fact::CursorMoved {
            cursor: Some(EntryId(5)),
        })
        .await
        .unwrap();
    assert_eq!(
        recovered.projection().sources,
        [EntryId(5), EntryId(3), EntryId(4)]
    );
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
    async fn settle_tool(
        &mut self,
        run_id: RunId,
        call_id: String,
        result: &rpi_agent::AgentToolResult,
        stage: ToolResultStage,
    ) -> Result<(), SessionError> {
        self.commit(Fact::ToolSettled {
            run_id,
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
    for sequence in 2..=12 {
        let root = tempfile::tempdir().unwrap();
        let settings = unrestricted_workspace(root.path());
        let path = root.path().join("fault.jsonl");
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
        match handle
            .submit(PromptInput {
                text: "write".into(),
            })
            .await
        {
            Ok(run_id) => assert!(handle.wait(run_id).await.is_err(), "record {sequence}"),
            Err(_) => assert_eq!(sequence, 2),
        }
        let snapshot = handle.snapshot();
        assert_eq!(snapshot.status, SessionStatus::Faulted, "record {sequence}");
        assert_eq!(snapshot.record_seq, sequence - 1);
        assert_eq!(
            root.path().join("side-effect").exists(),
            sequence >= 8,
            "record {sequence}: tools must follow ToolStarted"
        );
        assert!(snapshot.last_run.is_none());
        assert!(
            !std::iter::from_fn(|| events.try_recv().ok())
                .any(|event| matches!(event.event, DisplayEvent::RunSettled(_)))
        );
        assert!(
            handle
                .submit(PromptInput {
                    text: "again".into()
                })
                .await
                .is_err()
        );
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
            assert_eq!(
                recovered.snapshot().last_run.unwrap().outcome,
                RunOutcome::Interrupted
            );
        }
        runtime.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn resume_branch_and_compaction_preserve_source_history() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("conversation.jsonl");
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
    let run = session
        .submit(PromptInput { text: "go".into() })
        .await
        .unwrap();
    session.wait(run).await.unwrap();
    let tree = session.tree().await.unwrap();
    let sources = session.projection().await.unwrap().sources;
    assert!(
        session
            .compact("partial batch".into(), sources[2])
            .await
            .is_err()
    );
    let compacted = session
        .compact("Wrote the requested file.".into(), sources[3])
        .await
        .unwrap();
    assert_eq!(compacted.messages.len(), 2);
    assert_eq!(
        session.tree().await.unwrap().entries.len(),
        tree.entries.len() + 1
    );
    assert_eq!(session.snapshot().messages, compacted.messages);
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
    assert_eq!(resumed.session_id().0, "conversation");
    assert_eq!(resumed.projection().await.unwrap(), compacted);
    resumed.navigate(tree.cursor).await.unwrap();
    assert_eq!(resumed.snapshot().messages.len(), tree.entries.len());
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
    let run_id = handle
        .submit(PromptInput {
            text: "crash test".into(),
        })
        .await
        .unwrap();
    let _ = handle.wait(run_id).await;
    panic!("expected hard exit at record {sequence}");
}

#[tokio::test]
async fn process_exit_at_every_execution_barrier_recovers_without_side_effect_replay() {
    for sequence in 2..=12 {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("crash.jsonl");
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
        assert_eq!(
            session.snapshot().last_run.unwrap().outcome,
            if sequence == 12 {
                RunOutcome::Completed
            } else {
                RunOutcome::Interrupted
            }
        );
        assert_eq!(root.path().join("side-effect").exists(), sequence >= 8);
        assert!(
            projection::pending_calls(&session.projection().await.unwrap().messages)
                .unwrap()
                .is_empty()
        );
        assert_eq!(session.snapshot().status, SessionStatus::Idle);
        runtime.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn cancelled_wait_futures_do_not_accumulate_while_other_clients_wait() {
    let root = tempfile::tempdir().unwrap();
    let mut session = memory_session(root.path()).await.unwrap();
    let id = session
        .submit(PromptInput {
            text: "queued".into(),
        })
        .await
        .unwrap();
    let (persistent, _received) = oneshot::channel();
    session
        .command(Command::Wait {
            run_id: id,
            reply: persistent,
        })
        .await;
    for _ in 0..1000 {
        let (reply, receive) = oneshot::channel();
        session.command(Command::Wait { run_id: id, reply }).await;
        drop(receive);
    }
    assert_eq!(session.waiters[&id].len(), 2);
}

#[tokio::test]
async fn close_services_a_core_commit_that_is_already_waiting_for_acknowledgement() {
    let root = tempfile::tempdir().unwrap();
    let mut session = memory_session(root.path()).await.unwrap();
    let run_id = session
        .submit(PromptInput {
            text: "accepted".into(),
        })
        .await
        .unwrap();
    // Drive the real Core future up to an outstanding ExecutionSink commit,
    // before launching its owner. No timing assumptions are needed here.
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
    assert_eq!(handle.snapshot().status, SessionStatus::Closed);
    assert_eq!(
        handle.wait(run_id).await.unwrap().outcome,
        RunOutcome::Cancelled
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn storage_failure_replies_to_core_and_close_reaps_the_started_tool() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("faulted-tool.jsonl");
    let events = vec![
        AdapterEvent::BlockStart { index: 0, kind: BlockKind::ToolCall },
        AdapterEvent::BlockDelta { index: 0, delta: ContentDelta::ToolCall {
            id: "shell".into(), name: "bash".into(),
            arguments: json!({"command":"printf started > started; sleep 30; printf escaped > escaped"}).to_string(),
        } },
        AdapterEvent::BlockEnd { index: 0, replay: None },
        AdapterEvent::Done { reason: StopReason::ToolUse },
    ].into_iter().map(ScriptStep::Event).collect();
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
    let run = handle
        .submit(PromptInput {
            text: "start".into(),
        })
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while !root.path().join("started").exists() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    handle
        .fail_at(handle.snapshot().record_seq + 1)
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), handle.close())
        .await
        .unwrap()
        .unwrap();
    assert!(handle.wait(run).await.is_err());
    assert!(!root.path().join("escaped").exists());
    // Keeping the old handle cannot retain the writer after the task joins.
    let reopened = runtime.open_session(options, &path).await.unwrap();
    assert_eq!(
        reopened.snapshot().last_run.unwrap().outcome,
        RunOutcome::Interrupted
    );
    assert!(
        projection::pending_calls(&reopened.snapshot().messages)
            .unwrap()
            .is_empty()
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn summary_revision_tracks_history_but_not_queued_steering() {
    let root = tempfile::tempdir().unwrap();
    let mut session = memory_session(root.path()).await.unwrap();
    let first = RunId(1);
    session
        .commit(Fact::RunAccepted {
            run_id: first,
            input: PromptInput {
                text: "first".into(),
            },
        })
        .await
        .unwrap();
    session
        .commit(Fact::RunStarted { run_id: first })
        .await
        .unwrap();
    session.append_message(user("first")).await.unwrap();
    session.append_message(assistant(None)).await.unwrap();
    session
        .commit(Fact::RunSettled {
            result: RunResult {
                run_id: first,
                outcome: RunOutcome::Completed,
                text: "done".into(),
                error: None,
                model_requests: 1,
            },
        })
        .await
        .unwrap();
    let run = session
        .submit(PromptInput {
            text: "next".into(),
        })
        .await
        .unwrap();
    let input = session.state.input(run).unwrap();
    session
        .commit(Fact::RunStarted { run_id: run })
        .await
        .unwrap();
    session.append_message(input).await.unwrap();
    let revision = session.revision;
    let sources = session.state.projection().sources;
    let candidate = AgentMessage::Custom {
        kind: "rpi.summary".into(),
        data: serde_json::to_value(projection::Summary {
            text: "first task completed".into(),
            retained_from: sources[2],
            summarized_through: sources[1],
        })
        .unwrap(),
    };
    session
        .enqueue(
            run,
            PromptInput {
                text: "steering".into(),
            },
            InputQueue::Steering,
        )
        .await
        .unwrap();
    let queued_id = session.state.record_seq;
    assert_eq!(
        session.revision, revision,
        "acceptance does not change model context"
    );
    session
        .accept_summary(run, revision, candidate.clone(), usize::MAX)
        .await
        .unwrap();
    let revision = session.revision;
    session
        .append_message(input_message(
            queued_id,
            PromptInput {
                text: "steering".into(),
            },
        ))
        .await
        .unwrap();
    assert!(
        session
            .accept_summary(run, revision, candidate, usize::MAX)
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
        let run = handle
            .submit(PromptInput {
                text: "write".into(),
            })
            .await
            .unwrap();
        let mut events = Vec::new();
        loop {
            let event = tokio::time::timeout(std::time::Duration::from_secs(3), observer.recv())
                .await
                .unwrap()
                .unwrap();
            let is_delta = matches!(event.event, DisplayEvent::TextDelta { .. });
            events.push(event);
            if is_delta {
                break;
            }
        }
        if close_during_stream {
            handle.close().await.unwrap();
        }
        let result = handle.wait(run).await.unwrap();
        assert_eq!(
            result.outcome,
            if close_during_stream {
                RunOutcome::Cancelled
            } else {
                RunOutcome::Completed
            }
        );
        loop {
            let event = tokio::time::timeout(std::time::Duration::from_secs(3), observer.recv())
                .await
                .unwrap()
                .unwrap();
            let settled = matches!(event.event, DisplayEvent::RunSettled(_));
            events.push(event);
            if settled {
                break;
            }
        }
        let preparing = events
            .iter()
            .position(|event| matches!(event.event, DisplayEvent::ToolPreparing { .. }))
            .unwrap();
        let tool_settled = events
            .iter()
            .position(|event| matches!(event.event, DisplayEvent::ToolSettled { .. }))
            .unwrap();
        let delta = events
            .iter()
            .position(|event| matches!(event.event, DisplayEvent::TextDelta { .. }))
            .unwrap();
        assert!(preparing < tool_settled);
        assert!(tool_settled < delta);
        assert!(delta < events.len() - 1);
        assert!(
            events
                .windows(2)
                .all(|pair| pair[0].event_seq < pair[1].event_seq
                    && pair[0].record_seq <= pair[1].record_seq)
        );
        runtime.shutdown().await.unwrap();
    }
}

fn unrestricted_workspace(cwd: impl Into<std::path::PathBuf>) -> crate::WorkspaceOptions {
    let mut options = crate::WorkspaceOptions::new(cwd);
    options.permissions.mode = crate::ApprovalMode::AutoApprove;
    options
}

async fn test_allow(session: &mut Session, run_id: RunId, call: &ToolCall) -> u64 {
    let entry_id = session.state.declared_call(run_id, call).unwrap();
    session
        .commit(Fact::PermissionDecided {
            run_id,
            entry_id,
            call_id: call.id.clone(),
            request_id: None,
            outcome: rpi_protocol::ApprovalOutcome::Allowed,
            reason: "test fixture".into(),
            origin: rpi_protocol::ToolOrigin::Builtin,
            rule_id: None,
            scope: None,
        })
        .await
        .unwrap()
}

#[path = "approval_tests.rs"]
mod approval_tests;
