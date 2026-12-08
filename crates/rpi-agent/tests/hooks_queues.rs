//! Behavioral contracts for application hooks and interactive scheduling.
mod common;
use common::*;
use rpi_agent::{
    Agent, AgentErrorKind, AgentEvent, AgentHandle, AgentHooks, AgentMessage, AgentOptions,
    AgentState, AgentToolResult, AgentTurnContext, BoxFuture, CancellationToken, EventSink,
    HookError, NextTurnUpdate, QueueMode, RequestContext, RequestUpdate, RunOutcome,
    SubscriberError, ToolCallContext, ToolCallDecision, TurnDecision, TurnOutcome,
};
use rpi_ai::{Message, RequestOptions, StopReason};
use serde_json::json;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Debug)]
struct Pipeline {
    log: Arc<Mutex<Vec<&'static str>>>,
}
impl Pipeline {
    fn record(&self, name: &'static str) {
        self.log.lock().unwrap().push(name);
    }
}
impl AgentHooks for Pipeline {
    fn prepare_request(
        &self,
        cx: RequestContext,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<RequestUpdate, HookError>> {
        self.record("request");
        Box::pin(async move {
            Ok(RequestUpdate {
                context: Some(cx.context.with_system_prompt("updated")),
                options: Some(RequestOptions {
                    max_tokens: Some(123),
                    ..RequestOptions::default()
                }),
                ..RequestUpdate::default()
            })
        })
    }
    fn transform_context(
        &self,
        mut messages: Vec<AgentMessage>,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<AgentMessage>, HookError>> {
        self.record("transform");
        messages.push(user("temporary"));
        Box::pin(async move { Ok(messages) })
    }
    fn convert_to_llm(
        &self,
        messages: Vec<AgentMessage>,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<Message>, HookError>> {
        self.record("convert");
        Box::pin(async move {
            Ok(messages
                .into_iter()
                .map(|m| match m {
                    AgentMessage::Model(m) => m,
                    AgentMessage::Custom { kind, .. } => match user(&kind) {
                        AgentMessage::Model(m) => m,
                        _ => unreachable!(),
                    },
                    _ => unreachable!(),
                })
                .collect())
        })
    }
    fn before_tool_call(
        &self,
        _: ToolCallContext,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<ToolCallDecision, HookError>> {
        self.record("before");
        Box::pin(async { Ok(ToolCallDecision::Allow) })
    }
    fn after_tool_call(
        &self,
        _: ToolCallContext,
        mut result: AgentToolResult,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<AgentToolResult, HookError>> {
        self.record("after");
        result.content = "rewritten".into();
        result.details = Some(json!({"application":"only"}));
        Box::pin(async move { Ok(result) })
    }
    fn finish_turn(
        &self,
        _: AgentTurnContext,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<TurnDecision, HookError>> {
        self.record("finish");
        Box::pin(async { Ok(TurnDecision::Default) })
    }
    fn prepare_next_turn(
        &self,
        _: AgentTurnContext,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<NextTurnUpdate, HookError>> {
        self.record("next");
        Box::pin(async { Ok(NextTurnUpdate::default()) })
    }
}
#[tokio::test]
async fn hooks_run_in_order_and_temporary_conversion_does_not_rewrite_history() {
    let (options, adapter) = setup(vec![
        calls(&[("1", "echo", json!({"text":"a"}))], StopReason::ToolUse),
        text("done"),
    ]);
    let log = Arc::new(Mutex::new(Vec::new()));
    let tool = rpi_agent::RegisteredTool::from(tool("echo", {
        let log = log.clone();
        move |_, _| {
            let log = log.clone();
            Box::pin(async move {
                log.lock().unwrap().push("execute");
                Ok(AgentToolResult::text("original"))
            })
        }
    }));
    let mut agent = Agent::new(AgentOptions {
        hooks: Arc::new(Pipeline { log: log.clone() }),
        tools: vec![tool],
        ..options
    })
    .unwrap();
    let custom = AgentMessage::Custom {
        kind: "custom".into(),
        data: json!({}),
    };
    let result = agent
        .prompt(vec![custom.clone()])
        .cancellation(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        *log.lock().unwrap(),
        [
            "request",
            "transform",
            "convert",
            "before",
            "execute",
            "after",
            "finish",
            "next",
            "request",
            "transform",
            "convert",
            "finish"
        ]
    );
    let requests = adapter.requests();
    assert_eq!(
        requests[0].context.system_prompt.as_deref(),
        Some("updated")
    );
    assert_eq!(requests[0].options.max_tokens, Some(123));
    assert_eq!(
        user_texts(&requests[0].context.messages),
        ["custom", "temporary"]
    );
    assert_eq!(agent.state().context().messages()[0], custom);
    assert_eq!(agent.state().options().max_tokens, Some(123));
    assert_eq!(tool_results(&result.new_messages)[0].content, "rewritten");
    assert_eq!(requests[1].context.tools.len(), 1);
    assert!(!format!("{:?}", requests[1].context.messages).contains("application"));
}

#[derive(Debug)]
struct Block {
    after: AtomicUsize,
}
impl AgentHooks for Block {
    fn before_tool_call(
        &self,
        _: ToolCallContext,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<ToolCallDecision, HookError>> {
        Box::pin(async {
            Ok(ToolCallDecision::Block {
                reason: "denied".into(),
                terminate: true,
            })
        })
    }
    fn after_tool_call(
        &self,
        _: ToolCallContext,
        result: AgentToolResult,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<AgentToolResult, HookError>> {
        self.after.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move { Ok(result) })
    }
}
#[tokio::test]
async fn blocked_tools_skip_execution_and_after_hook_and_can_end_automatic_turns() {
    let (options, adapter) = setup(vec![calls(
        &[("1", "echo", json!({"text":"a"}))],
        StopReason::ToolUse,
    )]);
    let hooks = Arc::new(Block {
        after: AtomicUsize::new(0),
    });
    let mut agent = Agent::new(AgentOptions {
        hooks: hooks.clone(),
        tools: vec![echo()],
        ..options
    })
    .unwrap();
    let result = agent
        .prompt(vec![user("go")])
        .cancellation(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(adapter.calls(), 1);
    assert_eq!(hooks.after.load(Ordering::SeqCst), 0);
    assert_eq!(tool_results(&result.new_messages)[0].content, "denied");
}

#[tokio::test]
async fn termination_requires_every_result_to_agree() {
    for terminate_second in [true, false] {
        let (options, adapter) = setup(vec![
            calls(
                &[
                    ("1", "echo", json!({"text":"a"})),
                    ("2", "echo", json!({"text":"b"})),
                ],
                StopReason::ToolUse,
            ),
            text("done"),
        ]);
        let tool = rpi_agent::RegisteredTool::from(tool("echo", move |call, _| {
            Box::pin(async move {
                Ok(AgentToolResult {
                    terminate: call.id == "1" || terminate_second,
                    ..AgentToolResult::text("ok")
                })
            })
        }));
        let mut agent = Agent::new(AgentOptions {
            tools: vec![tool],
            ..options
        })
        .unwrap();
        agent
            .prompt(vec![user("go")])
            .cancellation(CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(adapter.calls(), if terminate_second { 1 } else { 2 });
    }
}

struct EnqueueOnAssistant {
    handle: AgentHandle,
    fired: AtomicUsize,
}
impl EventSink for EnqueueOnAssistant {
    fn on_event<'a>(
        &'a self,
        e: &'a AgentEvent,
        _: &'a AgentState,
    ) -> BoxFuture<'a, Result<(), SubscriberError>> {
        Box::pin(async move {
            if matches!(
                e,
                AgentEvent::MessageEnd(AgentMessage::Model(Message::Assistant(_)))
            ) && self.fired.fetch_add(1, Ordering::SeqCst) == 0
            {
                self.handle.steer(user("s1"));
                self.handle.steer(user("s2"));
                self.handle.follow_up(user("f1"));
                self.handle.follow_up(user("f2"));
            }
            Ok(())
        })
    }
}
#[tokio::test]
async fn steering_precedes_tool_continuation_and_follow_up_with_independent_fifo_modes() {
    for mode in [QueueMode::OneAtATime, QueueMode::All] {
        let (options, adapter) = setup(vec![
            calls(&[("1", "echo", json!({"text":"a"}))], StopReason::ToolUse),
            text("two"),
            text("three"),
            text("four"),
            text("five"),
        ]);
        let mut agent = Agent::new(AgentOptions {
            tools: vec![echo()],
            ..options
        })
        .unwrap();
        let handle = agent.handle();
        handle.set_modes(mode, mode);
        let mut events = Observers::default();
        events.0.push(Arc::new(EnqueueOnAssistant {
            handle,
            fired: AtomicUsize::new(0),
        }));
        agent
            .prompt(vec![user("go")])
            .cancellation(CancellationToken::new())
            .events(&events)
            .await
            .unwrap();
        let requests = adapter.requests();
        if mode == QueueMode::OneAtATime {
            assert_eq!(requests.len(), 5);
            assert_eq!(user_texts(&requests[1].context.messages), ["go", "s1"]);
            assert_eq!(
                user_texts(&requests[2].context.messages),
                ["go", "s1", "s2"]
            );
            assert_eq!(
                user_texts(&requests[4].context.messages),
                ["go", "s1", "s2", "f1", "f2"]
            );
        } else {
            assert_eq!(requests.len(), 3);
            assert_eq!(
                user_texts(&requests[1].context.messages),
                ["go", "s1", "s2"]
            );
            assert_eq!(
                user_texts(&requests[2].context.messages),
                ["go", "s1", "s2", "f1", "f2"]
            );
        }
    }
}

#[derive(Debug)]
struct Decisions {
    handle: AgentHandle,
    count: AtomicUsize,
    decision: TurnDecision,
}
impl AgentHooks for Decisions {
    fn finish_turn(
        &self,
        _: AgentTurnContext,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<TurnDecision, HookError>> {
        let first = self.count.fetch_add(1, Ordering::SeqCst) == 0;
        if first {
            self.handle.steer(user("steer"));
            self.handle.follow_up(user("follow"));
        }
        let decision = if first {
            self.decision
        } else {
            TurnDecision::Default
        };
        Box::pin(async move { Ok(decision) })
    }
}
#[tokio::test]
async fn finish_end_does_not_consume_queues() {
    let (options, adapter) = setup(vec![text("done")]);
    let mut agent = Agent::new(options).unwrap();
    let handle = agent.handle();
    let hooks = Arc::new(Decisions {
        handle: handle.clone(),
        count: AtomicUsize::new(0),
        decision: TurnDecision::End,
    });
    let result = agent
        .prompt(vec![user("go")])
        .hooks(hooks)
        .cancellation(CancellationToken::new())
        .events(&())
        .await
        .unwrap();
    assert_eq!(result.outcome, RunOutcome::EndedByHook);
    assert_eq!(adapter.calls(), 1);
    assert_eq!(handle.pending().steering_len(), 1);
    assert_eq!(handle.pending().follow_up_len(), 1);
}

#[derive(Debug)]
struct ContinueOnce(AtomicUsize);
impl AgentHooks for ContinueOnce {
    fn finish_turn(
        &self,
        _: AgentTurnContext,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<TurnDecision, HookError>> {
        let decision = if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
            TurnDecision::Continue
        } else {
            TurnDecision::Default
        };
        Box::pin(async move { Ok(decision) })
    }
}
#[tokio::test]
async fn explicit_continue_guarantees_one_request_and_shares_tool_scheduling() {
    for with_tools in [true, false] {
        let first = if with_tools {
            calls(&[("1", "echo", json!({"text":"a"}))], StopReason::ToolUse)
        } else {
            text("first")
        };
        let (options, adapter) = setup(vec![first, text("second")]);
        let mut agent = Agent::new(AgentOptions {
            hooks: Arc::new(ContinueOnce(AtomicUsize::new(0))),
            tools: vec![echo()],
            ..options
        })
        .unwrap();
        agent
            .prompt(vec![user("go")])
            .cancellation(CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(adapter.calls(), 2);
    }
}

#[derive(Debug)]
struct LateSteering {
    handle: AgentHandle,
}
impl AgentHooks for LateSteering {
    fn prepare_next_turn(
        &self,
        _: AgentTurnContext,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<NextTurnUpdate, HookError>> {
        self.handle.steer(user("late"));
        Box::pin(async {
            Ok(NextTurnUpdate {
                messages: vec![user("hook input")],
                ..NextTurnUpdate::default()
            })
        })
    }
}
#[tokio::test]
async fn steering_arriving_during_next_turn_preparation_is_taken_before_request() {
    let (options, adapter) = setup(vec![
        calls(&[("1", "echo", json!({"text":"a"}))], StopReason::ToolUse),
        text("done"),
    ]);
    let mut agent = Agent::new(AgentOptions {
        tools: vec![echo()],
        ..options
    })
    .unwrap();
    let handle = agent.handle();
    agent
        .prompt(vec![user("go")])
        .hooks(Arc::new(LateSteering {
            handle: handle.clone(),
        }))
        .cancellation(CancellationToken::new())
        .events(&())
        .await
        .unwrap();
    assert_eq!(adapter.calls(), 2);
    assert_eq!(
        user_texts(&adapter.requests()[1].context.messages),
        ["go", "hook input", "late"]
    );
}

#[derive(Debug)]
struct FailToolHook {
    after: bool,
    finishes: AtomicUsize,
}
impl AgentHooks for FailToolHook {
    fn before_tool_call(
        &self,
        _: ToolCallContext,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<ToolCallDecision, HookError>> {
        let after = self.after;
        Box::pin(async move {
            if after {
                Ok(ToolCallDecision::Allow)
            } else {
                Err(HookError::new("before failed"))
            }
        })
    }
    fn after_tool_call(
        &self,
        _: ToolCallContext,
        _: AgentToolResult,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<AgentToolResult, HookError>> {
        Box::pin(async { Err(HookError::new("after failed")) })
    }
    fn finish_turn(
        &self,
        cx: AgentTurnContext,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<TurnDecision, HookError>> {
        assert!(matches!(cx.outcome, TurnOutcome::Failed(_)));
        assert_eq!(tool_results(&cx.new_messages).len(), 2);
        self.finishes.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(TurnDecision::Default) })
    }
}
#[tokio::test]
async fn tool_hook_failures_still_settle_all_calls_before_finish_turn() {
    for after in [true, false] {
        let (options, _) = setup(vec![calls(
            &[
                ("1", "echo", json!({"text":"a"})),
                ("2", "echo", json!({"text":"b"})),
            ],
            StopReason::ToolUse,
        )]);
        let hooks = Arc::new(FailToolHook {
            after,
            finishes: AtomicUsize::new(0),
        });
        let mut agent = Agent::new(AgentOptions {
            hooks: hooks.clone(),
            tools: vec![echo()],
            ..options
        })
        .unwrap();
        let recorder = Arc::new(Recorder::default());
        let mut events = Observers::default();
        events.0.push(recorder.clone());
        let error = agent
            .prompt(vec![user("go")])
            .cancellation(CancellationToken::new())
            .events(&events)
            .await
            .unwrap_err();
        assert!(matches!(error.kind(), AgentErrorKind::Hook(_)));
        assert_eq!(hooks.finishes.load(Ordering::SeqCst), 1);
        assert!(agent.state().pending_tool_calls().is_empty());
        assert!(
            !recorder
                .0
                .lock()
                .unwrap()
                .iter()
                .any(|(event, _)| matches!(event, AgentEvent::MessageFailed(_)))
        );
    }
}

#[tokio::test]
async fn cancellation_awaits_all_active_parallel_tools() {
    let (options, _) = setup(vec![calls(
        &[
            ("1", "echo", json!({"text":"a"})),
            ("2", "echo", json!({"text":"b"})),
        ],
        StopReason::ToolUse,
    )]);
    let barrier = Arc::new(tokio::sync::Barrier::new(3));
    let finished = Arc::new(AtomicUsize::new(0));
    let tool = rpi_agent::RegisteredTool::from(tool("echo", {
        let barrier = barrier.clone();
        let finished = finished.clone();
        move |_, cx| {
            let barrier = barrier.clone();
            let finished = finished.clone();
            Box::pin(async move {
                barrier.wait().await;
                cx.cancellation.cancelled().await;
                tokio::task::yield_now().await;
                finished.fetch_add(1, Ordering::SeqCst);
                Ok(AgentToolResult::error("cancelled and settled"))
            })
        }
    }));
    let mut agent = Agent::new(AgentOptions {
        tools: vec![tool],
        ..options
    })
    .unwrap();
    let token = CancellationToken::new();
    let (result, ()) = tokio::join!(
        agent.prompt(vec![user("go")]).cancellation(token.clone()),
        async {
            barrier.wait().await;
            token.cancel();
        }
    );
    let result = result.unwrap();
    assert_eq!(result.outcome, RunOutcome::Cancelled);
    assert_eq!(finished.load(Ordering::SeqCst), 2);
    assert_eq!(tool_results(&result.new_messages).len(), 2);
}

#[test]
fn public_run_futures_are_send() {
    fn assert_send<T: Send>(_: T) {}
    let (options, _) = setup(vec![]);
    let mut agent = Agent::new(options).unwrap();
    assert_send(
        agent
            .prompt(vec![user("go")])
            .cancellation(CancellationToken::new()),
    );
}
