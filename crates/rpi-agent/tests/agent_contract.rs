//! Behavioral contracts for state, tool execution, events and cancellation.
mod common;
use common::*;
use rpi_agent::{
    Agent, AgentContext, AgentErrorKind, AgentEvent, AgentMessage, AgentToolResult, BoxFuture,
    CancellationToken, EventSink, LoopOutcome, MessageStart, SubscriberError, ToolError,
    ToolExecutionMode,
};
use rpi_ai::{
    Message, StopReason, StreamErrorKind, api::scripted::ScriptStep, error::GenerationError,
};
use serde_json::json;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

#[tokio::test]
async fn tool_loop_events_are_ordered_and_state_is_already_updated() {
    let (config, adapter) = setup(vec![
        calls(
            &[("1", "echo", json!({"text":"hello"}))],
            StopReason::ToolUse,
        ),
        text("done"),
    ]);
    let mut agent = Agent::new(config)
        .with_context(AgentContext::new().with_tools(vec![echo()]).unwrap())
        .unwrap();
    let recorder = Arc::new(Recorder::default());
    agent.subscribe(recorder.clone());
    let result = agent
        .prompt(vec![user("go")], CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(adapter.calls(), 2);
    assert_eq!(user_texts(&adapter.requests()[0].context.messages), ["go"]);
    assert_eq!(result.new_messages.len(), 4);
    assert_eq!(tool_results(&result.new_messages)[0].content, "hello");
    assert_eq!(agent.state().context().messages(), result.new_messages);
    assert!(!agent.state().is_running());
    assert!(agent.state().pending_tool_calls().is_empty());
    let events = recorder.0.lock().unwrap();
    assert!(matches!(events.first().unwrap().0, AgentEvent::AgentStart));
    assert!(matches!(
        events.last().unwrap().0,
        AgentEvent::AgentEnd(Ok(_))
    ));
    for (event, state) in events.iter() {
        assert_eq!(
            state.is_running(),
            !matches!(event, AgentEvent::AgentEnd(_))
        );
        match event {
            AgentEvent::MessageEnd(message) => {
                assert_eq!(state.context().messages().last(), Some(message));
                if matches!(message, AgentMessage::Model(Message::Assistant(m)) if m.stop_reason == StopReason::ToolUse)
                {
                    assert!(state.pending_tool_calls().contains("1"));
                }
            }
            AgentEvent::ToolExecutionEnd { call, .. } => {
                assert!(!state.pending_tool_calls().contains(&call.id))
            }
            AgentEvent::ToolExecutionStart(call) => {
                assert!(state.pending_tool_calls().contains(&call.id))
            }
            _ => {}
        }
    }
    let assistant_end = events
        .iter()
        .position(|(e, _)| {
            matches!(
                e,
                AgentEvent::MessageEnd(AgentMessage::Model(Message::Assistant(_)))
            )
        })
        .unwrap();
    let tool_start = events
        .iter()
        .position(|(e, _)| matches!(e, AgentEvent::ToolExecutionStart(_)))
        .unwrap();
    assert!(assistant_end < tool_start);
}

#[tokio::test]
async fn parallel_completion_order_differs_from_history_order_and_progress_expires() {
    let (config, _) = setup(vec![
        calls(
            &[
                ("1", "echo", json!({"text":"first"})),
                ("2", "echo", json!({"text":"second"})),
            ],
            StopReason::ToolUse,
        ),
        text("done"),
    ]);
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let saved = Arc::new(Mutex::new(None));
    let tool = Arc::new(tool("echo", {
        let gate = gate.clone();
        let saved = saved.clone();
        move |call, cx| {
            let gate = gate.clone();
            let saved = saved.clone();
            Box::pin(async move {
                if call.id == "1" {
                    gate.acquire().await.unwrap().forget();
                }
                cx.on_update.send(json!({"id":call.id})).await?;
                *saved.lock().unwrap() = Some(cx.on_update.clone());
                if call.id == "2" {
                    gate.add_permits(1);
                }
                Ok(AgentToolResult {
                    details: Some(json!({"private":true})),
                    ..AgentToolResult::text(call.id)
                })
            })
        }
    }));
    let mut agent = Agent::new(config)
        .with_context(AgentContext::new().with_tools(vec![tool]).unwrap())
        .unwrap();
    let recorder = Arc::new(Recorder::default());
    agent.subscribe(recorder.clone());
    let result = agent
        .prompt(vec![user("go")], CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        tool_results(&result.new_messages)
            .iter()
            .map(|r| r.tool_call_id.as_str())
            .collect::<Vec<_>>(),
        ["1", "2"]
    );
    let order: Vec<_> = recorder
        .0
        .lock()
        .unwrap()
        .iter()
        .filter_map(|(e, _)| match e {
            AgentEvent::ToolExecutionEnd { call, result } => {
                assert_eq!(result.details, Some(json!({"private":true})));
                Some(call.id.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(order, ["2", "1"]);
    let outlet = saved.lock().unwrap().take().unwrap();
    assert!(outlet.send(json!("late")).await.is_err());
}

#[tokio::test]
async fn per_tool_mode_overrides_global_and_any_sequential_tool_serializes_batch() {
    for (global, override_mode, expected_max) in [
        (ToolExecutionMode::Parallel, None, 2),
        (
            ToolExecutionMode::Parallel,
            Some(ToolExecutionMode::Sequential),
            1,
        ),
        (
            ToolExecutionMode::Sequential,
            Some(ToolExecutionMode::Parallel),
            2,
        ),
        (ToolExecutionMode::Sequential, None, 1),
    ] {
        let (config, _) = setup(vec![
            calls(
                &[
                    ("1", "echo", json!({"text":"a"})),
                    ("2", "echo", json!({"text":"b"})),
                ],
                StopReason::ToolUse,
            ),
            text("done"),
        ]);
        let active = Arc::new(AtomicUsize::new(0));
        let maximum = Arc::new(AtomicUsize::new(0));
        let mut tool = tool("echo", {
            let active = active.clone();
            let maximum = maximum.clone();
            move |_, _| {
                let active = active.clone();
                let maximum = maximum.clone();
                Box::pin(async move {
                    maximum.fetch_max(active.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                    tokio::task::yield_now().await;
                    active.fetch_sub(1, Ordering::SeqCst);
                    Ok(AgentToolResult::text("ok"))
                })
            }
        });
        tool.mode = override_mode;
        let mut agent = Agent::new(config.with_tool_execution(global))
            .with_context(
                AgentContext::new()
                    .with_tools(vec![Arc::new(tool)])
                    .unwrap(),
            )
            .unwrap();
        agent
            .prompt(vec![user("go")], CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(
            maximum.load(Ordering::SeqCst),
            expected_max,
            "global {global:?}, override {override_mode:?}"
        );
    }
}

#[tokio::test]
async fn invalid_unknown_and_failed_tools_become_error_results() {
    let (config, _) = setup(vec![
        calls(
            &[
                ("1", "missing", json!({})),
                ("2", "echo", json!({"text":42})),
                ("3", "echo", json!({"text":"valid"})),
            ],
            StopReason::ToolUse,
        ),
        text("done"),
    ]);
    let executed = Arc::new(AtomicUsize::new(0));
    let tool = Arc::new(tool("echo", {
        let executed = executed.clone();
        move |_, _| {
            executed.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Err(ToolError::new("execution failed")) })
        }
    }));
    let mut agent = Agent::new(config)
        .with_context(AgentContext::new().with_tools(vec![tool]).unwrap())
        .unwrap();
    let result = agent
        .prompt(vec![user("go")], CancellationToken::new())
        .await
        .unwrap();
    let results = tool_results(&result.new_messages);
    assert!(results.iter().all(|r| r.is_error));
    assert_eq!(executed.load(Ordering::SeqCst), 1);
    assert!(results[0].content.contains("unknown tool"));
    assert!(results[1].content.contains("invalid tool arguments"));
    assert_eq!(results[2].content, "execution failed");
}

#[tokio::test]
async fn length_response_calls_are_settled_without_execution() {
    let (config, adapter) = setup(vec![
        calls(&[("1", "echo", json!({"text":"a"}))], StopReason::Length),
        text("recovered"),
    ]);
    let executed = Arc::new(AtomicUsize::new(0));
    let tool = Arc::new(tool("echo", {
        let executed = executed.clone();
        move |_, _| {
            executed.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(AgentToolResult::text("bad")) })
        }
    }));
    let mut agent = Agent::new(config)
        .with_context(AgentContext::new().with_tools(vec![tool]).unwrap())
        .unwrap();
    let result = agent
        .prompt(vec![user("go")], CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(executed.load(Ordering::SeqCst), 0);
    assert_eq!(adapter.calls(), 2);
    assert!(tool_results(&result.new_messages)[0].is_error);
}

#[tokio::test]
async fn failed_stream_keeps_sdk_draft_without_committing_or_executing_it() {
    let mut script = calls(&[("1", "echo", json!({"text":"a"}))], StopReason::ToolUse);
    script.pop();
    script.push(ScriptStep::Error(GenerationError::new(
        StreamErrorKind::Truncated,
    )));
    let (config, _) = setup(vec![script]);
    let mut agent = Agent::new(config)
        .with_context(AgentContext::new().with_tools(vec![echo()]).unwrap())
        .unwrap();
    let recorder = Arc::new(Recorder::default());
    agent.subscribe(recorder.clone());
    let error = agent
        .prompt(vec![user("go")], CancellationToken::new())
        .await
        .unwrap_err();
    assert!(matches!(error.kind(), AgentErrorKind::Stream(_)));
    assert_eq!(error.new_messages(), [user("go")]);
    assert_eq!(error.partial().unwrap().blocks.len(), 1);
    assert_eq!(agent.state().context().messages(), [user("go")]);
    assert!(agent.state().error().is_some());
    assert!(!agent.state().is_running());
    let events = recorder.0.lock().unwrap();
    assert!(
        !events
            .iter()
            .any(|(e, _)| matches!(e, AgentEvent::ToolExecutionStart(_)))
    );
    assert!(
        events
            .iter()
            .any(|(e, s)| matches!(e, AgentEvent::MessageFailed(_)) && s.error().is_some())
    );
    assert!(matches!(
        events.last().unwrap().0,
        AgentEvent::AgentEnd(Err(_))
    ));
}

#[tokio::test]
async fn cancellation_during_stream_returns_draft_without_failed_history() {
    let gate = Arc::new(tokio::sync::Notify::new());
    let mut script = text("partial");
    script.pop();
    script.push(ScriptStep::Barrier(gate));
    let (config, _) = setup(vec![script]);
    let token = CancellationToken::new();
    struct CancelOnDelta(CancellationToken);
    impl EventSink for CancelOnDelta {
        fn on_event<'a>(
            &'a self,
            event: &'a AgentEvent,
            _: &'a rpi_agent::AgentState,
        ) -> BoxFuture<'a, Result<(), SubscriberError>> {
            Box::pin(async move {
                if matches!(
                    event,
                    AgentEvent::MessageUpdate(rpi_ai::StreamEvent::BlockDelta { .. })
                ) {
                    self.0.cancel();
                }
                Ok(())
            })
        }
    }
    let mut agent = Agent::new(config);
    let recorder = Arc::new(Recorder::default());
    agent.subscribe(recorder.clone());
    agent.subscribe(Arc::new(CancelOnDelta(token.clone())));
    let result = agent.prompt(vec![user("go")], token).await.unwrap();
    assert_eq!(result.outcome, LoopOutcome::Cancelled);
    assert_eq!(result.new_messages, [user("go")]);
    assert!(agent.state().error().is_none());
    assert!(
        recorder.0.lock().unwrap().iter().any(
            |(e, _)| matches!(e, AgentEvent::MessageFailed(error) if error.partial().is_some())
        )
    );
}

#[tokio::test]
async fn sequential_cancellation_settles_unstarted_calls_and_awaits_active_tool() {
    let (config, adapter) = setup(vec![calls(
        &[
            ("1", "echo", json!({"text":"a"})),
            ("2", "echo", json!({"text":"b"})),
        ],
        StopReason::ToolUse,
    )]);
    let executed = Arc::new(AtomicUsize::new(0));
    let tool = Arc::new(tool("echo", {
        let executed = executed.clone();
        move |_, cx| {
            let executed = executed.clone();
            Box::pin(async move {
                executed.fetch_add(1, Ordering::SeqCst);
                cx.cancellation.cancel();
                tokio::task::yield_now().await;
                Ok(AgentToolResult::text("settled"))
            })
        }
    }));
    let mut agent = Agent::new(config.with_tool_execution(ToolExecutionMode::Sequential))
        .with_context(AgentContext::new().with_tools(vec![tool]).unwrap())
        .unwrap();
    let result = agent
        .prompt(vec![user("go")], CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result.outcome, LoopOutcome::Cancelled);
    assert_eq!(executed.load(Ordering::SeqCst), 1);
    assert_eq!(adapter.calls(), 1);
    let results = tool_results(&result.new_messages);
    assert_eq!(results.len(), 2);
    assert_eq!(results[0].content, "settled");
    assert!(results[1].is_error);
    assert!(agent.state().pending_tool_calls().is_empty());
}

#[tokio::test]
async fn subscriber_failure_after_assistant_commit_still_pairs_every_call() {
    let (config, adapter) = setup(vec![calls(
        &[
            ("1", "echo", json!({"text":"a"})),
            ("2", "echo", json!({"text":"b"})),
        ],
        StopReason::ToolUse,
    )]);
    struct Fail;
    impl EventSink for Fail {
        fn on_event<'a>(
            &'a self,
            event: &'a AgentEvent,
            _: &'a rpi_agent::AgentState,
        ) -> BoxFuture<'a, Result<(), SubscriberError>> {
            Box::pin(async move {
                if matches!(
                    event,
                    AgentEvent::MessageEnd(AgentMessage::Model(Message::Assistant(_)))
                ) {
                    return Err(SubscriberError::new("closed UI"));
                }
                Ok(())
            })
        }
    }
    let executed = Arc::new(AtomicUsize::new(0));
    let tool = Arc::new(tool("echo", {
        let executed = executed.clone();
        move |_, _| {
            executed.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(AgentToolResult::text("bad")) })
        }
    }));
    let mut agent = Agent::new(config)
        .with_context(AgentContext::new().with_tools(vec![tool]).unwrap())
        .unwrap();
    agent.subscribe(Arc::new(Fail));
    let error = agent
        .prompt(vec![user("go")], CancellationToken::new())
        .await
        .unwrap_err();
    assert!(matches!(error.kind(), AgentErrorKind::Subscriber(_)));
    assert_eq!(tool_results(error.new_messages()).len(), 2);
    assert_eq!(agent.state().context().messages().len(), 4);
    assert!(agent.state().pending_tool_calls().is_empty());
    assert_eq!(executed.load(Ordering::SeqCst), 0);
    assert_eq!(adapter.calls(), 1);
}

#[tokio::test]
async fn continue_does_not_repeat_old_events_and_reset_clears_queues() {
    let (config, adapter) = setup(vec![text("one"), text("two")]);
    let mut agent = Agent::new(config);
    assert!(agent.continue_run(CancellationToken::new()).await.is_err());
    agent.replace_messages(vec![user("old")]);
    let recorder = Arc::new(Recorder::default());
    agent.subscribe(recorder.clone());
    let result = agent.continue_run(CancellationToken::new()).await.unwrap();
    assert_eq!(result.new_messages.len(), 1);
    assert!(
        !recorder
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|(e, _)| matches!(e, AgentEvent::MessageStart(MessageStart::Complete(_))))
    );
    assert!(agent.continue_run(CancellationToken::new()).await.is_err());
    assert_eq!(adapter.calls(), 1);
    agent.handle().follow_up(user("new"));
    let result = agent.continue_run(CancellationToken::new()).await.unwrap();
    assert_eq!(result.new_messages.len(), 2);
    assert_eq!(adapter.calls(), 2);
    agent.handle().steer(user("queued"));
    agent.handle().follow_up(user("queued too"));
    agent.reset();
    assert!(agent.state().context().messages().is_empty());
    assert_eq!(agent.handle().pending().steering_len(), 0);
    assert_eq!(agent.handle().pending().follow_up_len(), 0);
}

#[test]
fn tools_reject_invalid_names_duplicates_and_schemas() {
    assert!(
        AgentContext::new()
            .with_tools(vec![echo(), echo()])
            .is_err()
    );
    let bad = tool("bad name", |_, _| {
        Box::pin(async { Ok(AgentToolResult::default()) })
    });
    assert!(AgentContext::new().with_tools(vec![Arc::new(bad)]).is_err());
    let mut bad = tool("bad", |_, _| {
        Box::pin(async { Ok(AgentToolResult::default()) })
    });
    bad.declaration.parameters = json!({"type":"nonsense"});
    assert!(AgentContext::new().with_tools(vec![Arc::new(bad)]).is_err());
}
