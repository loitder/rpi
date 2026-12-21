//! End-to-end coding, memory, display, failure and cooperative cleanup contracts.
mod common;
use common::Fixture;
use rpi_agent::{AgentMessage, CancellationToken};
use rpi_ai::{
    ApiKind, Auth, BlockKind, Client, ContentDelta, Message, Model, ProviderOptions, StopReason,
    api::scripted::{ScriptStep, ScriptedAdapter},
    stream::AdapterEvent,
};
use rpi_harness::WorkspaceOptions;
use rpi_protocol::{IncompleteReason, Input, Item, ItemDelta, RunStatus, ServerEventPayload};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

fn input(text: &str) -> Input {
    Input::from(text)
}

fn response(blocks: &[(&str, &str, Value)]) -> Vec<ScriptStep> {
    let mut events = Vec::new();
    for (index, (id, name, arguments)) in blocks.iter().enumerate() {
        events.extend([
            AdapterEvent::BlockStart {
                index,
                kind: BlockKind::ToolCall,
            },
            AdapterEvent::BlockDelta {
                index,
                delta: ContentDelta::ToolCall {
                    id: (*id).into(),
                    name: (*name).into(),
                    arguments: arguments.to_string(),
                },
            },
            AdapterEvent::BlockEnd {
                index,
                replay: None,
            },
        ]);
    }
    events.push(AdapterEvent::Done {
        reason: StopReason::ToolUse,
    });
    events.into_iter().map(ScriptStep::Event).collect()
}

fn text(text: &str) -> Vec<ScriptStep> {
    [
        AdapterEvent::BlockStart {
            index: 0,
            kind: BlockKind::Text,
        },
        AdapterEvent::BlockDelta {
            index: 0,
            delta: ContentDelta::Text(text.into()),
        },
        AdapterEvent::BlockEnd {
            index: 0,
            replay: None,
        },
        AdapterEvent::Done {
            reason: StopReason::Stop,
        },
    ]
    .into_iter()
    .map(ScriptStep::Event)
    .collect()
}

fn scripted_client(scripts: Vec<Vec<ScriptStep>>) -> (Client, Model, ScriptedAdapter) {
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

async fn session(
    settings: WorkspaceOptions,
    scripts: Vec<Vec<ScriptStep>>,
) -> (Fixture, ScriptedAdapter) {
    let (client, model, adapter) = scripted_client(scripts);
    (
        Fixture::new(client, model, settings).await.unwrap(),
        adapter,
    )
}

fn results(session: &Fixture) -> Vec<&rpi_ai::ToolResultMessage> {
    session
        .history()
        .iter()
        .filter_map(|m| match m {
            AgentMessage::Model(Message::ToolResult(result)) => Some(result),
            _ => None,
        })
        .collect()
}

#[derive(Debug)]
struct ParallelTool {
    declaration: rpi_ai::Tool,
    active: Arc<std::sync::atomic::AtomicUsize>,
    maximum: Arc<std::sync::atomic::AtomicUsize>,
}

impl rpi_agent::Tool for ParallelTool {
    type Params = serde_json::Map<String, Value>;
    fn name(&self) -> &str {
        &self.declaration.name
    }
    fn description(&self) -> &str {
        &self.declaration.description
    }
    fn execution_mode(&self) -> Option<rpi_agent::ToolExecutionMode> {
        Some(rpi_agent::ToolExecutionMode::Parallel)
    }
    fn execute(
        &self,
        _: Self::Params,
        _: rpi_agent::ToolContext,
    ) -> rpi_agent::BoxFuture<'_, Result<rpi_agent::AgentToolResult, rpi_agent::ToolError>> {
        Box::pin(async move {
            use std::sync::atomic::Ordering;
            let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.maximum.fetch_max(active, Ordering::SeqCst);
            tokio::task::yield_now().await;
            self.active.fetch_sub(1, Ordering::SeqCst);
            Ok(rpi_agent::AgentToolResult::text("raw"))
        })
    }
}

#[derive(Debug)]
struct ReplaceTools(rpi_agent::RegisteredTool);
impl rpi_agent::AgentHooks for ReplaceTools {
    fn prepare_request(
        &self,
        context: rpi_agent::RequestContext,
        _: CancellationToken,
    ) -> rpi_agent::BoxFuture<'_, Result<rpi_agent::RequestUpdate, rpi_agent::HookError>> {
        Box::pin(async move {
            Ok(rpi_agent::RequestUpdate {
                context: Some(context.context.with_tools(vec![self.0.clone()]).map_err(
                    |error| rpi_agent::HookError::new(error.to_string()).with_source(error),
                )?),
                ..Default::default()
            })
        })
    }
    fn after_tool_call(
        &self,
        _: rpi_agent::ToolCallContext,
        _: rpi_agent::AgentToolResult,
        _: CancellationToken,
    ) -> rpi_agent::BoxFuture<'_, Result<rpi_agent::AgentToolResult, rpi_agent::HookError>> {
        Box::pin(async { Ok(rpi_agent::AgentToolResult::text("final")) })
    }
}

#[tokio::test]
async fn hook_replaced_parallel_tools_still_execute_serially_and_commit_raw_and_final() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let root = tempfile::tempdir().unwrap();
    let maximum = Arc::new(AtomicUsize::new(0));
    let tool = rpi_agent::RegisteredTool::new(ParallelTool {
        declaration: rpi_ai::Tool {
            name: "replacement".into(),
            description: "replacement".into(),
            parameters: json!({"type":"object"}),
        },
        active: Arc::new(AtomicUsize::new(0)),
        maximum: maximum.clone(),
    });
    let mut extension = rpi_harness::Extension::new("replacement");
    extension.hooks = Some(Arc::new(ReplaceTools(tool)));
    let mut settings = unrestricted_workspace(root.path());
    settings.extensions.push(extension);
    let (client, model, _) = scripted_client(vec![
        response(&[
            ("1", "replacement", json!({})),
            ("2", "replacement", json!({})),
        ]),
        text("done"),
    ]);
    let path = root.path().join("ses_replacement.jsonl");
    let mut session = Fixture::create(client, model, settings, &path)
        .await
        .unwrap();
    session
        .prompt(input("go"), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        maximum.load(Ordering::SeqCst),
        1,
        "the harness must serialize even explicitly parallel replacement tools"
    );
    assert_eq!(
        results(&session)
            .iter()
            .map(|result| result.content.as_str())
            .collect::<Vec<_>>(),
        ["final", "final"]
    );
    let events_path = root
        .path()
        .join(session.session_id().as_str())
        .join("events.jsonl");
    session.close().await.unwrap();
    let records: Vec<Value> = std::fs::read_to_string(events_path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let settlements: Vec<_> = records
        .iter()
        .filter(|record| record["type"] == "tool_settled")
        .map(|record| {
            (
                record["callId"].as_str().unwrap(),
                record["finalResult"].as_bool().unwrap(),
                record["content"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        settlements,
        [
            ("1", false, "raw"),
            ("1", true, "final"),
            ("2", false, "raw"),
            ("2", true, "final")
        ]
    );
}

#[tokio::test]
async fn coding_task_reads_edits_writes_and_runs_real_rust_tests_with_memory() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("AGENTS.md"), "Use focused changes.").unwrap();
    let cwd = root.path().join("project");
    std::fs::create_dir(&cwd).unwrap();
    std::fs::write(cwd.join("AGENTS.md"), "Run the Rust tests.").unwrap();
    std::fs::write(cwd.join("lib.rs"), "pub fn value() -> u8 { 41 }\n").unwrap();
    let (mut session, adapter) = session(unrestricted_workspace(&cwd), vec![
        response(&[
            ("read", "read", json!({"path":"lib.rs","offset":1,"limit":1})),
            ("edit", "edit", json!({"path":"lib.rs","old_text":"41","new_text":"42"})),
            ("write", "write", json!({"path":"tests.rs","content":"include!(\"lib.rs\"); #[test] fn answer() { assert_eq!(value(), 42); }"})),
            ("test", "bash", json!({"command":"rustc --test tests.rs -o verify && ./verify"})),
        ]), text("Fixed value; the Rust test passed."), text("The value is still 42."),
    ]).await;
    let mut events = session.subscribe();
    let result = session
        .prompt(input("Fix the value and test it"), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(result.step_count, 2);
    assert_eq!(
        result.output_text.as_deref(),
        Some("Fixed value; the Rust test passed.")
    );
    assert!(
        results(&session).iter().all(|r| !r.is_error),
        "{:?}",
        results(&session)
    );
    assert!(
        results(&session)[1]
            .content
            .contains("-pub fn value() -> u8 { 41 }")
    );
    assert!(results(&session)[3].content.contains("1 passed"));
    assert_eq!(
        std::fs::read_to_string(cwd.join("lib.rs")).unwrap(),
        "pub fn value() -> u8 { 42 }\n"
    );
    let prompt = adapter.requests()[0].context.system_prompt.clone().unwrap();
    assert!(
        prompt.find("Use focused changes.").unwrap() < prompt.find("Run the Rust tests.").unwrap()
    );
    assert!(
        session
            .prompt_snapshot()
            .sources
            .iter()
            .any(|s| s.path == cwd.canonicalize().unwrap().join("AGENTS.md"))
    );
    let mut tools = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let ServerEventPayload::ItemCompleted { item, .. } = event
            && let Item::ToolCall { tool_name, .. } = *item
        {
            tools.push(tool_name);
        }
    }
    assert_eq!(tools, ["read", "edit", "write", "bash"]);
    let old_length = session.history().len();
    let next = session
        .prompt(input("What is the value now?"), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(next.id.as_str(), "run_000002");
    assert_eq!(session.history().len(), old_length + 2);
    assert_eq!(adapter.requests()[2].context.messages.len(), old_length + 1);
    assert_eq!(session.last_run(), Some(&next));
}

#[tokio::test]
async fn file_ranges_unique_edit_and_tool_errors_preserve_original_data() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("file"), "a\nb\nc\naaaa\n").unwrap();
    std::fs::write(root.path().join("binary"), [0xff]).unwrap();
    let (mut session, _) = session(
        unrestricted_workspace(root.path()),
        vec![
            response(&[
                ("1", "read", json!({"path":"file","offset":2,"limit":2})),
                (
                    "2",
                    "edit",
                    json!({"path":"file","old_text":"aa","new_text":"x"}),
                ),
                (
                    "3",
                    "edit",
                    json!({"path":"file","old_text":"missing","new_text":"x"}),
                ),
                ("4", "read", json!({"path":"binary"})),
                ("5", "read", json!({"path":"file","offset":99})),
                (
                    "6",
                    "write",
                    json!({"path":"nested/file","content":"new\n"}),
                ),
                ("7", "bash", json!({"command":"printf failure >&2; exit 7"})),
                ("8", "read", json!({"path":"file","offset":0})),
            ]),
            text("done"),
        ],
    )
    .await;
    session
        .prompt(input("check tools"), CancellationToken::new())
        .await
        .unwrap();
    let results = results(&session);
    assert!(results[0].content.starts_with("b\nc\n"));
    assert!(results[0].content.contains("continue with offset 4"));
    assert!(results[1].is_error && results[1].content.contains("ambiguous"));
    assert!(results[2].is_error && results[2].content.contains("does not occur"));
    assert!(results[3].is_error && results[3].content.contains("UTF-8"));
    assert!(results[4].is_error);
    assert!(!results[5].is_error);
    assert!(
        results[6].is_error
            && results[6].content.contains("Some(7)")
            && results[6].content.contains("failure")
    );
    assert!(results[7].is_error);
    assert_eq!(
        std::fs::read_to_string(root.path().join("file")).unwrap(),
        "a\nb\nc\naaaa\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("nested/file")).unwrap(),
        "new\n"
    );
}

#[tokio::test]
async fn truncated_file_and_shell_output_retain_full_artifacts() {
    let root = tempfile::tempdir().unwrap();
    let content = "汉字".repeat(1000);
    std::fs::write(root.path().join("large"), &content).unwrap();
    let mut settings = unrestricted_workspace(root.path());
    settings.max_output_bytes = 256;
    let (mut session, _) = session(
        settings,
        vec![
            response(&[
                ("1", "read", json!({"path":"large"})),
                ("2", "bash", json!({"command":"cat large; cat large >&2"})),
            ]),
            text("done"),
        ],
    )
    .await;
    let mut events = session.subscribe();
    session
        .prompt(input("large output"), CancellationToken::new())
        .await
        .unwrap();
    assert!(
        results(&session)
            .iter()
            .all(|r| r.content.contains("truncated"))
    );
    let mut artifact_count = 0;
    while let Ok(event) = events.try_recv() {
        if let ServerEventPayload::ItemCompleted { item, .. } = event
            && let Item::ToolCall {
                metadata: Some(details),
                ..
            } = *item
        {
            for key in ["artifact", "stdout_artifact", "stderr_artifact"] {
                if let Some(path) = details.get(key).and_then(|value| value.as_str()) {
                    assert_eq!(std::fs::read_to_string(path).unwrap(), content);
                    std::fs::remove_file(path).unwrap();
                    artifact_count += 1;
                }
            }
        }
    }
    assert_eq!(artifact_count, 3);
}

#[tokio::test]
async fn step_limit_settles_incomplete_and_leaves_history() {
    let root = tempfile::tempdir().unwrap();
    let mut settings = unrestricted_workspace(root.path());
    settings.max_steps = 1;
    let (mut session, adapter) = session(
        settings,
        vec![
            response(&[("1", "write", json!({"path":"created","content":"ok"}))]),
            text("recover"),
        ],
    )
    .await;
    let run = session
        .prompt(input("go"), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(run.status, RunStatus::Incomplete);
    assert_eq!(
        run.incomplete_details.as_ref().unwrap().reason,
        IncompleteReason::MaxSteps
    );
    assert_eq!(run.step_count, 1);
    assert_eq!(results(&session).len(), 1);
    assert_eq!(adapter.calls(), 1);
    // A new task resets the per-run step budget while retaining prior work.
    let next = session
        .prompt(input("continue"), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(next.status, RunStatus::Completed);
    assert_eq!(adapter.calls(), 2);
    assert_eq!(
        std::fs::read_to_string(root.path().join("created")).unwrap(),
        "ok"
    );
}

#[tokio::test]
async fn cancel_during_generation_does_not_commit_or_execute_draft_calls() {
    let root = tempfile::tempdir().unwrap();
    let mut script = response(&[("1", "write", json!({"path":"never","content":"bad"}))]);
    script.pop();
    script.push(ScriptStep::Barrier(Arc::new(tokio::sync::Notify::new())));
    let (mut session, _) = session(unrestricted_workspace(root.path()), vec![script]).await;
    let token = CancellationToken::new();
    let run = session.prompt(input("go"), token.clone());
    let cancel = async {
        tokio::task::yield_now().await;
        token.cancel();
    };
    let (result, _) = tokio::join!(run, cancel);
    assert_eq!(result.unwrap().status, RunStatus::Cancelled);
    assert_eq!(session.history().len(), 1);
    assert!(!root.path().join("never").exists());
}

#[tokio::test]
async fn failed_generation_retains_diagnostic_draft_without_executing_calls() {
    let root = tempfile::tempdir().unwrap();
    let mut script = response(&[("1", "write", json!({"path":"never","content":"bad"}))]);
    script.pop();
    script.push(ScriptStep::Error(rpi_ai::error::GenerationError::new(
        rpi_ai::StreamErrorKind::Truncated,
    )));
    let (mut session, _) = session(unrestricted_workspace(root.path()), vec![script]).await;
    let error = session
        .prompt(input("go"), CancellationToken::new())
        .await
        .unwrap_err();
    let rpi_harness::SessionError::Run { source, .. } = error.as_ref() else {
        panic!("expected an accepted run failure");
    };
    assert_eq!(source.partial().unwrap().blocks.len(), 1);
    assert_eq!(session.last_run().unwrap().status, RunStatus::Failed);
    assert_eq!(session.history().len(), 1);
    assert!(!root.path().join("never").exists());
}

#[tokio::test]
async fn truncated_answer_is_incomplete_while_filtered_and_empty_fail_with_history() {
    {
        let root = tempfile::tempdir().unwrap();
        let mut script = text("partial answer");
        *script.last_mut().unwrap() = ScriptStep::Event(AdapterEvent::Done {
            reason: StopReason::Length,
        });
        let (mut session, _) = session(unrestricted_workspace(root.path()), vec![script]).await;
        let result = session
            .prompt(input("go"), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(result.status, RunStatus::Incomplete);
        assert_eq!(
            result.incomplete_details.as_ref().unwrap().reason,
            IncompleteReason::MaxTokens
        );
        assert_eq!(result.output_text.as_deref(), Some("partial answer"));
        assert_eq!(session.history().len(), 2);
    }
    for (answer, reason) in [
        ("filtered answer", StopReason::ContentFilter),
        ("", StopReason::Stop),
    ] {
        let root = tempfile::tempdir().unwrap();
        let mut script = text(answer);
        *script.last_mut().unwrap() = ScriptStep::Event(AdapterEvent::Done { reason });
        let (mut session, _) = session(unrestricted_workspace(root.path()), vec![script]).await;
        assert!(matches!(
            session
                .prompt(input("go"), CancellationToken::new())
                .await
                .as_ref()
                .map_err(Arc::as_ref),
            Err(rpi_harness::SessionError::Incomplete { .. })
        ));
        let result = session.last_run().unwrap();
        assert_eq!(result.status, RunStatus::Failed);
        assert!(result.error.is_some());
        assert_eq!(result.output_text.as_deref().unwrap_or(""), answer);
        assert_eq!(
            session.history().len(),
            2,
            "complete SDK messages remain in history"
        );
    }
}

#[tokio::test]
async fn independent_sessions_keep_their_cwd_and_history_separate() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let script = || {
        vec![
            response(&[(
                "1",
                "bash",
                json!({"command":"printf '%s' \"$PWD\" > location"}),
            )]),
            text("done"),
        ]
    };
    let (mut left, _) = session(unrestricted_workspace(first.path()), script()).await;
    let (mut right, _) = session(unrestricted_workspace(second.path()), script()).await;
    let (a, b) = tokio::join!(
        left.prompt(input("left"), CancellationToken::new()),
        right.prompt(input("right"), CancellationToken::new()),
    );
    assert_eq!(a.unwrap().status, RunStatus::Completed);
    assert_eq!(b.unwrap().status, RunStatus::Completed);
    assert_eq!(
        std::fs::read_to_string(first.path().join("location")).unwrap(),
        first.path().canonicalize().unwrap().to_str().unwrap()
    );
    assert_eq!(
        std::fs::read_to_string(second.path().join("location")).unwrap(),
        second.path().canonicalize().unwrap().to_str().unwrap()
    );
    assert_ne!(left.history().first(), right.history().first());
}

#[cfg(unix)]
#[tokio::test]
async fn cancellation_reaps_shell_and_children_and_pairs_unstarted_calls() {
    let root = tempfile::tempdir().unwrap();
    let (mut session, adapter) = session(
        unrestricted_workspace(root.path()),
        vec![response(&[
            (
                "1",
                "bash",
                json!({"command":"(sleep 1; printf leaked > leaked) & printf ready; wait"}),
            ),
            ("2", "write", json!({"path":"never","content":"bad"})),
        ])],
    )
    .await;
    let mut events = session.subscribe();
    let token = CancellationToken::new();
    let cancel = async {
        loop {
            if let ServerEventPayload::ItemDelta {
                delta: ItemDelta::ToolOutputDelta { update, .. },
                ..
            } = events.recv().await.unwrap()
                && update["text"].as_str().is_some_and(|s| s.contains("ready"))
            {
                token.cancel();
                break;
            }
        }
    };
    let (result, _) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            session.prompt(input("run and cancel"), token.clone()),
            cancel
        )
    })
    .await
    .expect("cancellation must settle promptly");
    assert_eq!(result.unwrap().status, RunStatus::Cancelled);
    assert_eq!(adapter.calls(), 1);
    assert_eq!(results(&session).len(), 2);
    assert!(results(&session).iter().all(|r| r.is_error));
    assert!(results(&session)[0].content.contains("cancelled"));
    assert!(!root.path().join("never").exists());
    // Observe the would-be side effect after its scheduled time.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert!(!root.path().join("leaked").exists());
    let mut calls = Vec::new();
    for message in session.history() {
        if let AgentMessage::Model(Message::Assistant(assistant)) = message {
            for content in &assistant.content {
                if let rpi_ai::AssistantContent::ToolCall(call) = content {
                    calls.push(call.id.as_str());
                }
            }
        }
    }
    assert_eq!(
        calls,
        results(&session)
            .iter()
            .map(|r| r.tool_call_id.as_str())
            .collect::<Vec<_>>()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn timeout_is_a_tool_error_and_background_children_do_not_hold_pipes_open() {
    let root = tempfile::tempdir().unwrap();
    let mut settings = unrestricted_workspace(root.path());
    settings.bash_timeout = Duration::from_millis(100);
    let (mut session, _) = session(
        settings,
        vec![
            response(&[
                ("1", "bash", json!({"command":"sleep 30"})),
                ("2", "bash", json!({"command":"sleep 30 & printf done"})),
            ]),
            text("done"),
        ],
    )
    .await;
    tokio::time::timeout(
        Duration::from_secs(5),
        session.prompt(input("timeout"), CancellationToken::new()),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(results(&session)[0].is_error && results(&session)[0].content.contains("timed out"));
    assert!(
        !results(&session)[1].is_error,
        "{}",
        results(&session)[1].content
    );
}

#[tokio::test]
async fn slow_display_consumers_never_block_completion_and_blank_input_is_rejected() {
    let root = tempfile::tempdir().unwrap();
    let mut script = text("a");
    for _ in 0..256 {
        script.insert(
            2,
            ScriptStep::Event(AdapterEvent::BlockDelta {
                index: 0,
                delta: ContentDelta::Text("b".into()),
            }),
        );
    }
    let (mut session, adapter) = session(unrestricted_workspace(root.path()), vec![script]).await;
    let mut slow = session.subscribe();
    assert!(
        session
            .prompt(input("  "), CancellationToken::new())
            .await
            .is_err()
    );
    assert_eq!(adapter.calls(), 0);
    let result = session
        .prompt(input("go"), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result.id.as_str(), "run_000001");
    assert_eq!(result.output_text.as_deref().unwrap().len(), 257);
    assert!(matches!(
        slow.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_))
    ));
    assert_eq!(session.last_run(), Some(&result));
}

fn unrestricted_workspace(cwd: impl Into<std::path::PathBuf>) -> rpi_harness::WorkspaceOptions {
    let mut options = rpi_harness::WorkspaceOptions::new(cwd);
    options.permissions.mode = rpi_harness::ApprovalMode::FullAccess;
    options
}
