//! Execution ownership remains reliable independently of policy and observation.
mod common;
use common::*;
use rpi_agent::{
    Agent, AgentErrorKind, AgentEvent, AgentHooks, AgentMessage, AgentOptions, AgentToolResult,
    BoxFuture, CancellationToken, ExecutionCommitError, ExecutionFact, ExecutionSink, HookError,
    StepContext, StepDecision, SubscriberError, ToolBatchContext, ToolCallContext,
    ToolCallDecision, ToolExecutionMode, ToolResultStage, ToolScheduling,
};
use rpi_ai::{Message, StopReason};
use serde_json::json;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Debug, Default)]
struct Owner {
    facts: Mutex<Vec<String>>,
    reject_at: Option<usize>,
}

fn label(fact: ExecutionFact<'_>) -> String {
    match fact {
        ExecutionFact::Message(message) => match message {
            AgentMessage::Model(Message::User(_)) => "user".into(),
            AgentMessage::Model(Message::Assistant(_)) => "assistant".into(),
            AgentMessage::Model(Message::ToolResult(result)) => {
                format!("message:{}", result.content)
            }
            _ => "custom".into(),
        },
        ExecutionFact::ToolStarted(call) => format!("start:{}", call.id),
        ExecutionFact::ToolResult { result, stage, .. } => format!("{stage:?}:{}", result.content),
        _ => panic!("unexpected execution fact"),
    }
}

impl ExecutionSink for Owner {
    fn commit<'a>(
        &'a self,
        fact: ExecutionFact<'a>,
    ) -> BoxFuture<'a, Result<(), ExecutionCommitError>> {
        Box::pin(async move {
            let mut facts = self.facts.lock().unwrap();
            let index = facts.len();
            facts.push(label(fact));
            if self.reject_at == Some(index) {
                return Err(ExecutionCommitError::new("owner rejected fact")
                    .with_source(std::io::Error::other("disk unavailable")));
            }
            Ok(())
        })
    }
}

#[derive(Debug)]
struct Observer {
    owner: Option<Arc<Owner>>,
    fail_assistant: bool,
    fail_end: bool,
}
impl rpi_agent::EventSink for Observer {
    fn on_event<'a>(
        &'a self,
        event: &'a AgentEvent,
        state: &'a rpi_agent::AgentState,
    ) -> BoxFuture<'a, Result<(), SubscriberError>> {
        Box::pin(async move {
            if let Some(owner) = &self.owner {
                let facts = owner.facts.lock().unwrap();
                match event {
                    AgentEvent::MessageEnd(message) => {
                        assert_eq!(
                            facts.last().unwrap(),
                            &label(ExecutionFact::Message(message))
                        );
                        assert_eq!(state.context().messages().last(), Some(message));
                    }
                    AgentEvent::ToolExecutionEnd { result, .. } => {
                        assert_eq!(facts.last().unwrap(), &format!("Final:{}", result.content))
                    }
                    _ => {}
                }
            }
            if (self.fail_assistant
                && matches!(
                    event,
                    AgentEvent::MessageEnd(AgentMessage::Model(Message::Assistant(_)))
                ))
                || (self.fail_end && matches!(event, AgentEvent::RunEnd(_)))
            {
                return Err(SubscriberError::new("observer failed"));
            }
            Ok(())
        })
    }
}

#[derive(Debug, Default)]
struct Rewrite {
    calls: AtomicUsize,
}
impl AgentHooks for Rewrite {
    fn after_tool_call(
        &self,
        _: ToolCallContext,
        result: AgentToolResult,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<AgentToolResult, HookError>> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        Box::pin(async move { Ok(AgentToolResult::text(format!("final:{}", result.content))) })
    }
}

#[tokio::test]
async fn owner_accepts_raw_then_transformed_results_before_notifications_and_history() {
    let (options, adapter) = setup(vec![
        calls(&[("1", "echo", json!({"text":"raw"}))], StopReason::ToolUse),
        text("done"),
    ]);
    let owner = Arc::new(Owner::default());
    let recorder = Arc::new(Recorder::default());
    let mut agent = Agent::new(AgentOptions {
        hooks: Arc::new(Rewrite::default()),
        tools: vec![echo()],
        ..options
    })
    .unwrap();
    let observer = Arc::new(Observer {
        owner: Some(owner.clone()),
        fail_assistant: false,
        fail_end: false,
    });
    let mut events = Observers::default();
    events.0.push(observer);
    events.0.push(recorder.clone());
    let result = agent
        .prompt(vec![user("go")])
        .execution_sink(owner.clone())
        .cancellation(CancellationToken::new())
        .events(&events)
        .await
        .unwrap();
    assert_eq!(
        *owner.facts.lock().unwrap(),
        [
            "user",
            "assistant",
            "start:1",
            "Raw:raw",
            "Final:final:raw",
            "message:final:raw",
            "assistant"
        ]
    );
    assert_eq!(tool_results(&result.new_messages)[0].content, "final:raw");
    assert_eq!(user_texts(&adapter.requests()[0].context.messages), ["go"]);
    assert!(matches!(
        recorder.0.lock().unwrap().last().unwrap().0,
        AgentEvent::RunEnd(Ok(_))
    ));
}

#[tokio::test]
async fn failure_at_every_barrier_stops_new_work_and_preserves_the_owner_error() {
    for reject_at in 0..11 {
        let (options, adapter) = setup(vec![
            calls(
                &[
                    ("1", "work", json!({"text":"a"})),
                    ("2", "work", json!({"text":"b"})),
                ],
                StopReason::ToolUse,
            ),
            text("done"),
        ]);
        let owner = Arc::new(Owner {
            reject_at: Some(reject_at),
            ..Default::default()
        });
        let hooks = Arc::new(Rewrite::default());
        let executed = Arc::new(AtomicUsize::new(0));
        let count = executed.clone();
        let work = rpi_agent::RegisteredTool::from(tool("work", move |_, _| {
            count.fetch_add(1, Ordering::Relaxed);
            Box::pin(async { Ok(AgentToolResult::text("raw")) })
        }));
        let mut agent = Agent::new(AgentOptions {
            tool_scheduling: ToolScheduling::PerTool(ToolExecutionMode::Sequential),
            hooks: hooks.clone(),
            tools: vec![work],
            ..options
        })
        .unwrap();
        let error = agent
            .prompt(vec![user("go")])
            .execution_sink(owner.clone())
            .cancellation(CancellationToken::new())
            .await
            .unwrap_err();
        assert!(
            matches!(error.kind(), AgentErrorKind::Commit(_)),
            "barrier {reject_at}: {error:?}"
        );
        let AgentErrorKind::Commit(cause) = error.kind() else {
            unreachable!()
        };
        assert_eq!(
            std::error::Error::source(cause).unwrap().to_string(),
            "disk unavailable"
        );
        assert_eq!(
            owner.facts.lock().unwrap().len(),
            reject_at + 1,
            "no submissions after failure at {reject_at}"
        );
        assert_eq!(
            executed.load(Ordering::Relaxed),
            usize::from(reject_at > 2) + usize::from(reject_at > 4)
        );
        assert_eq!(
            hooks.calls.load(Ordering::Relaxed),
            usize::from(reject_at > 3) + usize::from(reject_at > 5)
        );
        assert_eq!(
            adapter.calls(),
            if reject_at == 0 {
                0
            } else if reject_at == 10 {
                2
            } else {
                1
            }
        );
        assert_eq!(error.new_messages(), agent.state().context().messages());
        assert!(!agent.state().is_running());
    }
}

#[derive(Debug)]
struct Block;
impl AgentHooks for Block {
    fn before_tool_call(
        &self,
        _: ToolCallContext,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<ToolCallDecision, HookError>> {
        Box::pin(async {
            Ok(ToolCallDecision::Block {
                reason: "blocked".into(),
                terminate: true,
            })
        })
    }
}

#[tokio::test]
async fn synthetic_results_commit_final_only_without_claiming_tool_execution() {
    let (options, _) = setup(vec![calls(
        &[("1", "echo", json!({"text":"unused"}))],
        StopReason::ToolUse,
    )]);
    let owner = Arc::new(Owner::default());
    let mut agent = Agent::new(AgentOptions {
        hooks: Arc::new(Block),
        tools: vec![echo()],
        ..options
    })
    .unwrap();
    agent
        .prompt(vec![user("go")])
        .execution_sink(owner.clone())
        .cancellation(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        *owner.facts.lock().unwrap(),
        ["user", "assistant", "Final:blocked", "message:blocked"]
    );
}

#[tokio::test]
async fn subscriber_failure_does_not_disable_reliable_result_pairing() {
    let (options, _) = setup(vec![calls(
        &[("1", "echo", json!({"text":"unused"}))],
        StopReason::ToolUse,
    )]);
    let owner = Arc::new(Owner::default());
    let mut agent = Agent::new(AgentOptions {
        tools: vec![echo()],
        ..options
    })
    .unwrap();
    let observer = Arc::new(Observer {
        owner: None,
        fail_assistant: true,
        fail_end: false,
    });
    let mut events = Observers::default();
    events.0.push(observer);
    let error = agent
        .prompt(vec![user("go")])
        .execution_sink(owner.clone())
        .cancellation(CancellationToken::new())
        .events(&events)
        .await
        .unwrap_err();
    assert!(matches!(error.kind(), AgentErrorKind::Subscriber(_)));
    let facts = owner.facts.lock().unwrap();
    assert_eq!(facts.len(), 4);
    assert!(facts[2].starts_with("Final:"));
    assert!(facts[3].starts_with("message:"));
    assert!(agent.state().pending_tool_calls().is_empty());
}

#[derive(Debug)]
struct FailRaw {
    release: Arc<tokio::sync::Semaphore>,
}
impl ExecutionSink for FailRaw {
    fn commit<'a>(
        &'a self,
        fact: ExecutionFact<'a>,
    ) -> BoxFuture<'a, Result<(), ExecutionCommitError>> {
        Box::pin(async move {
            if matches!(
                fact,
                ExecutionFact::ToolResult {
                    stage: ToolResultStage::Raw,
                    ..
                }
            ) {
                self.release.add_permits(1);
                return Err(ExecutionCommitError::new("raw result rejected"));
            }
            Ok(())
        })
    }
}

#[tokio::test]
async fn parallel_commit_failure_awaits_every_started_tool_without_running_after_hooks() {
    let (options, _) = setup(vec![calls(
        &[
            ("1", "work", json!({"text":"a"})),
            ("2", "work", json!({"text":"b"})),
        ],
        StopReason::ToolUse,
    )]);
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    let completed = Arc::new(AtomicUsize::new(0));
    let finished = completed.clone();
    let gate = release.clone();
    let work = rpi_agent::RegisteredTool::from(tool("work", move |call, _| {
        let (barrier, gate, completed) = (barrier.clone(), gate.clone(), finished.clone());
        Box::pin(async move {
            barrier.wait().await;
            if call.id == "2" {
                gate.acquire().await.unwrap().forget();
            }
            completed.fetch_add(1, Ordering::Relaxed);
            Ok(AgentToolResult::text("raw"))
        })
    }));
    let hooks = Arc::new(Rewrite::default());
    let mut agent = Agent::new(AgentOptions {
        hooks: hooks.clone(),
        tools: vec![work],
        ..options
    })
    .unwrap();
    let error = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        agent
            .prompt(vec![user("go")])
            .execution_sink(Arc::new(FailRaw { release }))
            .cancellation(CancellationToken::new()),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert!(matches!(error.kind(), AgentErrorKind::Commit(_)));
    assert_eq!(completed.load(Ordering::Relaxed), 2);
    assert_eq!(hooks.calls.load(Ordering::Relaxed), 0);
}

#[derive(Debug)]
struct FailingFinish(AtomicUsize);
impl AgentHooks for FailingFinish {
    fn finish_step(
        &self,
        _: StepContext,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<StepDecision, HookError>> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Box::pin(async { Err(HookError::new("must not replace owner failure")) })
    }
}

#[tokio::test]
async fn finish_policy_cannot_override_execution_failure() {
    let (options, _) = setup(vec![text("unused")]);
    let owner = Arc::new(Owner {
        reject_at: Some(0),
        ..Default::default()
    });
    let hooks = Arc::new(FailingFinish(AtomicUsize::new(0)));
    let recorder = Arc::new(Recorder::default());
    let mut agent = Agent::new(AgentOptions {
        hooks: hooks.clone(),
        ..options
    })
    .unwrap();
    let mut events = Observers::default();
    events.0.push(recorder.clone());
    let error = agent
        .prompt(vec![user("go")])
        .execution_sink(owner)
        .cancellation(CancellationToken::new())
        .events(&events)
        .await
        .unwrap_err();
    assert!(matches!(error.kind(), AgentErrorKind::Commit(_)));
    assert_eq!(hooks.0.load(Ordering::Relaxed), 0);
    assert!(
        !recorder.0.lock().unwrap().iter().any(|(event, _)| matches!(
            event,
            AgentEvent::StepEnd { .. } | AgentEvent::StepRetry { .. }
        ))
    );
}

#[tokio::test]
async fn final_observer_failure_cannot_replace_the_execution_owner_error() {
    let (options, _) = setup(vec![text("unused")]);
    let owner = Arc::new(Owner {
        reject_at: Some(0),
        ..Default::default()
    });
    let mut agent = Agent::new(options).unwrap();
    let observer = Arc::new(Observer {
        owner: None,
        fail_assistant: false,
        fail_end: true,
    });
    let mut events = Observers::default();
    events.0.push(observer);
    let error = agent
        .prompt(vec![user("go")])
        .execution_sink(owner)
        .cancellation(CancellationToken::new())
        .events(&events)
        .await
        .unwrap_err();
    assert!(
        matches!(error.kind(), AgentErrorKind::Commit(_)),
        "{error:?}"
    );
}

#[derive(Debug)]
struct BlockingOwner {
    entered: Arc<tokio::sync::Semaphore>,
    release: Arc<tokio::sync::Semaphore>,
}
impl ExecutionSink for BlockingOwner {
    fn commit<'a>(
        &'a self,
        fact: ExecutionFact<'a>,
    ) -> BoxFuture<'a, Result<(), ExecutionCommitError>> {
        Box::pin(async move {
            if matches!(
                fact,
                ExecutionFact::Message(AgentMessage::Model(Message::User(_)))
            ) {
                self.entered.add_permits(1);
                self.release.acquire().await.unwrap().forget();
            }
            Ok(())
        })
    }
}

#[tokio::test]
async fn cancellation_awaits_an_inflight_commit_before_returning() {
    let (options, adapter) = setup(vec![text("unused")]);
    let (entered, release) = (
        Arc::new(tokio::sync::Semaphore::new(0)),
        Arc::new(tokio::sync::Semaphore::new(0)),
    );
    let mut agent = Agent::new(options).unwrap();
    let owner = Arc::new(BlockingOwner {
        entered: entered.clone(),
        release: release.clone(),
    });
    let cancellation = CancellationToken::new();
    let token = cancellation.clone();
    let task = tokio::spawn(async move {
        let result = agent
            .prompt(vec![user("go")])
            .execution_sink(owner)
            .cancellation(token)
            .await;
        (agent, result)
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), entered.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    cancellation.cancel();
    assert!(!task.is_finished());
    release.add_permits(1);
    let (agent, result) = tokio::time::timeout(std::time::Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.unwrap().outcome, rpi_agent::LoopOutcome::Cancelled);
    assert_eq!(agent.state().context().messages(), [user("go")]);
    assert_eq!(adapter.calls(), 0);
}

#[derive(Debug, Default)]
struct BatchFoldHooks {
    batch_invocations: AtomicUsize,
    seen_call_ids: Mutex<Vec<String>>,
}
impl AgentHooks for BatchFoldHooks {
    fn after_tool_call(
        &self,
        _: ToolCallContext,
        result: AgentToolResult,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<AgentToolResult, HookError>> {
        Box::pin(async move { Ok(AgentToolResult::text(format!("stage_a:{}", result.content))) })
    }

    fn after_tool_batch(
        &self,
        context: ToolBatchContext,
        results: Vec<AgentToolResult>,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<AgentToolResult>, HookError>> {
        self.batch_invocations.fetch_add(1, Ordering::SeqCst);
        *self.seen_call_ids.lock().unwrap() = context.calls.iter().map(|c| c.id.clone()).collect();
        Box::pin(async move {
            Ok(results
                .into_iter()
                .map(|mut res| {
                    res.content = format!("batch:{}", res.content);
                    res
                })
                .collect())
        })
    }
}

#[tokio::test]
async fn parallel_out_of_order_tools_commit_raw_realtime_fold_once_and_settle_final_in_call_order()
{
    let (options, _) = setup(vec![
        calls(
            &[
                ("call_1", "work", json!({"text":"slow_first"})),
                ("call_2", "work", json!({"text":"fast_second"})),
            ],
            StopReason::ToolUse,
        ),
        text("done"),
    ]);

    let both_started = Arc::new(tokio::sync::Barrier::new(2));
    let fast_committed_raw = Arc::new(tokio::sync::Semaphore::new(0));

    #[derive(Debug)]
    struct SignalingOwner {
        inner: Arc<Owner>,
        fast_committed_raw: Arc<tokio::sync::Semaphore>,
    }
    impl ExecutionSink for SignalingOwner {
        fn commit<'a>(
            &'a self,
            fact: ExecutionFact<'a>,
        ) -> BoxFuture<'a, Result<(), ExecutionCommitError>> {
            Box::pin(async move {
                let signal = matches!(
                    fact,
                    ExecutionFact::ToolResult {
                        call,
                        stage: ToolResultStage::Raw,
                        ..
                    } if call.id == "call_2"
                );
                self.inner.commit(fact).await?;
                if signal {
                    self.fast_committed_raw.add_permits(1);
                }
                Ok(())
            })
        }
    }

    let work = rpi_agent::RegisteredTool::from(tool("work", {
        let both_started = both_started.clone();
        let fast_committed_raw = fast_committed_raw.clone();
        move |call, _| {
            let both_started = both_started.clone();
            let fast_committed_raw = fast_committed_raw.clone();
            Box::pin(async move {
                both_started.wait().await;
                if call.id == "call_1" {
                    // Wait until call_2 has already finished AND committed its Raw fact!
                    fast_committed_raw.acquire().await.unwrap().forget();
                }
                Ok(AgentToolResult::text(
                    call.arguments["text"].as_str().unwrap(),
                ))
            })
        }
    }));

    let owner = Arc::new(Owner::default());
    let signaling_owner = Arc::new(SignalingOwner {
        inner: owner.clone(),
        fast_committed_raw,
    });
    let hooks = Arc::new(BatchFoldHooks::default());
    let observer = Arc::new(Observer {
        owner: Some(owner.clone()),
        fail_assistant: false,
        fail_end: false,
    });
    let recorder = Arc::new(Recorder::default());
    let mut events = Observers::default();
    events.0.push(observer);
    events.0.push(recorder.clone());

    let mut agent = Agent::new(AgentOptions {
        hooks: hooks.clone(),
        tools: vec![work],
        ..options
    })
    .unwrap();

    let result = agent
        .prompt(vec![user("go")])
        .execution_sink(signaling_owner)
        .events(&events)
        .cancellation(CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(hooks.batch_invocations.load(Ordering::SeqCst), 1);
    assert_eq!(
        *hooks.seen_call_ids.lock().unwrap(),
        vec!["call_1".to_owned(), "call_2".to_owned()]
    );

    let facts = owner.facts.lock().unwrap().clone();
    // Both tools start; Raw facts arrive out-of-order (`fast_second` before `slow_first`);
    // then Final + Message::ToolResult settle strictly in original `calls[0..N]` order!
    let raw_fast_pos = facts.iter().position(|f| f == "Raw:fast_second").unwrap();
    let raw_slow_pos = facts.iter().position(|f| f == "Raw:slow_first").unwrap();
    assert!(raw_fast_pos < raw_slow_pos);
    assert_eq!(
        &facts[raw_slow_pos + 1..],
        &[
            "Final:batch:stage_a:slow_first",
            "message:batch:stage_a:slow_first",
            "Final:batch:stage_a:fast_second",
            "message:batch:stage_a:fast_second",
            "assistant",
        ]
    );

    let end_events: Vec<(String, String)> = recorder
        .0
        .lock()
        .unwrap()
        .iter()
        .filter_map(|(event, _)| match event {
            AgentEvent::ToolExecutionEnd { call, result } => {
                Some((call.id.clone(), result.content.clone()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        end_events,
        vec![
            ("call_1".into(), "batch:stage_a:slow_first".into()),
            ("call_2".into(), "batch:stage_a:fast_second".into()),
        ]
    );

    let history_results = tool_results(&result.new_messages);
    assert_eq!(history_results.len(), 2);
    assert_eq!(history_results[0].tool_call_id, "call_1");
    assert_eq!(history_results[0].content, "batch:stage_a:slow_first");
    assert_eq!(history_results[1].tool_call_id, "call_2");
    assert_eq!(history_results[1].content, "batch:stage_a:fast_second");
}
