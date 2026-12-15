//! Run decisions preserve step lifecycles, selected inputs, usage accounting and retry boundaries.
mod common;
use common::*;
use rpi_agent::{
    Agent, AgentErrorKind, AgentEvent, AgentHandle, AgentHooks, AgentOptions, AgentState,
    BoxFuture, CancellationToken, EventSink, HookError, LoopOutcome, ModelRetryContext,
    ModelRetryDecision, NextStepUpdate, RequestContext, RequestUpdate, StepContext, StepDecision,
    StepOutcome, SubscriberError,
};
use rpi_ai::{
    StopReason, StreamErrorKind, Usage, api::scripted::ScriptStep, error::GenerationError,
    stream::AdapterEvent,
};
use serde_json::json;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

fn failed_draft() -> Vec<ScriptStep> {
    let mut script = calls(
        &[("draft", "echo", json!({"text":"discard"}))],
        StopReason::ToolUse,
    );
    script.pop();
    script.push(ScriptStep::Error(GenerationError::new(
        StreamErrorKind::Truncated,
    )));
    script
}

fn lifecycle(recorder: &Recorder) -> Vec<&'static str> {
    recorder
        .0
        .lock()
        .unwrap()
        .iter()
        .filter_map(|(event, _)| match event {
            AgentEvent::RunStart => Some("run start"),
            AgentEvent::StepStart { .. } => Some("step start"),
            AgentEvent::StepEnd { .. } => Some("step end"),
            AgentEvent::StepRetry { .. } => Some("retry"),
            AgentEvent::RunEnd(_) => Some("run end"),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn invalid_prompt_never_starts_a_run_or_changes_state() {
    let (options, adapter) = setup(vec![text("done")]);
    let mut agent = Agent::new(options).unwrap();
    agent
        .prompt(vec![user("go")])
        .cancellation(CancellationToken::new())
        .await
        .unwrap();
    let history = agent.state().context().messages().to_vec();
    let handle = agent.handle();
    handle.steer(user("pending steering"));
    handle.follow_up(user("pending follow-up"));
    let recorder = Arc::new(Recorder::default());
    let mut events = Observers::default();
    events.0.push(recorder.clone());
    let error = agent
        .prompt(Vec::<rpi_agent::AgentMessage>::new())
        .events(&events)
        .await
        .unwrap_err();
    assert!(matches!(error.kind(), AgentErrorKind::Invalid(_)));
    assert!(recorder.0.lock().unwrap().is_empty());
    assert_eq!(agent.state().context().messages(), history);
    assert!(!agent.state().is_running());
    assert!(agent.state().error().is_none());
    assert_eq!(adapter.calls(), 1);
    assert_eq!(handle.pending().steering_len(), 1);
    assert_eq!(handle.pending().follow_up_len(), 1);
}

struct SteerAtStart(AgentHandle);
impl EventSink for SteerAtStart {
    fn on_event<'a>(
        &'a self,
        event: &'a AgentEvent,
        _: &'a AgentState,
    ) -> BoxFuture<'a, Result<(), SubscriberError>> {
        if matches!(event, AgentEvent::RunStart) {
            self.0.steer(user("at start"));
        }
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn prompt_appends_start_event_steering_and_defers_follow_up_until_a_later_step() {
    let (options, adapter) = setup(vec![text("first"), text("second")]);
    let mut agent = Agent::new(options).unwrap();
    let handle = agent.handle();
    handle.follow_up(user("later"));
    let mut events = Observers::default();
    events.0.push(Arc::new(SteerAtStart(handle)));
    let recorder = Arc::new(Recorder::default());
    events.0.push(recorder.clone());
    let result = agent
        .prompt(vec![user("go")])
        .cancellation(CancellationToken::new())
        .events(&events)
        .await
        .unwrap();
    assert_eq!(result.step_count, 2);
    let requests = adapter.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        user_texts(&requests[0].context.messages),
        ["go", "at start"]
    );
    assert_eq!(
        user_texts(&requests[1].context.messages),
        ["go", "at start", "later"]
    );
    assert_eq!(
        lifecycle(&recorder),
        [
            "run start",
            "step start",
            "step end",
            "step start",
            "step end",
            "run end"
        ]
    );
}

#[derive(Debug, Default)]
struct RetryHooks {
    retries: Mutex<Vec<(usize, usize)>>,
    next: AtomicUsize,
    enqueue_on_failure: Option<AgentHandle>,
}
impl AgentHooks for RetryHooks {
    fn retry_model(
        &self,
        context: ModelRetryContext,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<ModelRetryDecision, HookError>> {
        self.retries
            .lock()
            .unwrap()
            .push((context.step_index, context.retries));
        let decision = if context.retries < 2 {
            ModelRetryDecision::Retry
        } else {
            ModelRetryDecision::Stop
        };
        Box::pin(async move { Ok(decision) })
    }
    fn finish_step(
        &self,
        context: StepContext,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<StepDecision, HookError>> {
        if matches!(context.outcome, StepOutcome::Failed(_))
            && self.retries.lock().unwrap().is_empty()
            && let Some(handle) = &self.enqueue_on_failure
        {
            handle.steer(user("steering"));
            handle.follow_up(user("follow-up"));
        }
        Box::pin(async { Ok(StepDecision::Default) })
    }
    fn prepare_next_step(
        &self,
        _: StepContext,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<NextStepUpdate, HookError>> {
        self.next.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(NextStepUpdate::default()) })
    }
}

#[tokio::test]
async fn retries_keep_step_index_without_repeating_inputs_or_consuming_queues() {
    let (options, adapter) = setup(vec![
        failed_draft(),
        failed_draft(),
        text("recovered"),
        text("steered"),
        text("followed"),
    ]);
    let mut agent = Agent::new(AgentOptions {
        tools: vec![echo()],
        ..options
    })
    .unwrap();
    let handle = agent.handle();
    let hooks = Arc::new(RetryHooks {
        enqueue_on_failure: Some(handle.clone()),
        ..Default::default()
    });
    let recorder = Recorder::default();
    let result = agent
        .prompt(vec![user("go")])
        .hooks(hooks.clone())
        .cancellation(CancellationToken::new())
        .events(&recorder)
        .await
        .unwrap();
    assert_eq!(result.outcome, LoopOutcome::Completed);
    assert_eq!(result.step_count, 3);
    assert_eq!(*hooks.retries.lock().unwrap(), [(1, 0), (1, 1)]);
    assert_eq!(hooks.next.load(Ordering::SeqCst), 2);
    assert!(
        tool_results(&result.new_messages).is_empty(),
        "draft tool calls must never execute"
    );
    let requests = adapter.requests();
    assert_eq!(requests.len(), 5);
    for request in &requests[..3] {
        assert_eq!(user_texts(&request.context.messages), ["go"]);
        assert_eq!(request.context.messages.len(), 1);
    }
    assert_eq!(
        user_texts(&requests[3].context.messages),
        ["go", "steering"]
    );
    assert_eq!(
        user_texts(&requests[4].context.messages),
        ["go", "steering", "follow-up"]
    );
    assert_eq!(
        lifecycle(&recorder),
        [
            "run start",
            "step start",
            "step end",
            "retry",
            "step start",
            "step end",
            "retry",
            "step start",
            "step end",
            "step start",
            "step end",
            "step start",
            "step end",
            "run end",
        ]
    );
    let step_events: Vec<_> = recorder
        .0
        .lock()
        .unwrap()
        .iter()
        .filter_map(|(event, _)| match event {
            AgentEvent::StepStart { step_index } => Some(("start", *step_index, 0)),
            AgentEvent::StepEnd { step_index, .. } => Some(("end", *step_index, 0)),
            AgentEvent::StepRetry {
                step_index,
                attempt,
                ..
            } => Some(("retry", *step_index, *attempt)),
            _ => None,
        })
        .collect();
    assert_eq!(
        step_events,
        [
            ("start", 1, 0),
            ("end", 1, 0),
            ("retry", 1, 1),
            ("start", 1, 0),
            ("end", 1, 0),
            ("retry", 1, 2),
            ("start", 1, 0),
            ("end", 1, 0),
            ("start", 2, 0),
            ("end", 2, 0),
            ("start", 3, 0),
            ("end", 3, 0),
        ]
    );
}

#[tokio::test]
async fn successful_tool_step_resets_retry_count_and_is_never_replayed() {
    let (options, adapter) = setup(vec![
        failed_draft(),
        calls(
            &[("accepted", "echo", json!({"text":"execute once"}))],
            StopReason::ToolUse,
        ),
        failed_draft(),
        text("done"),
    ]);
    let hooks = Arc::new(RetryHooks::default());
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
    assert_eq!(result.step_count, 2);
    assert_eq!(*hooks.retries.lock().unwrap(), [(1, 0), (2, 0)]);
    assert_eq!(hooks.next.load(Ordering::SeqCst), 1);
    let results = tool_results(&result.new_messages);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].tool_call_id, "accepted");
    let requests = adapter.requests();
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[2].context.messages, requests[3].context.messages);
}

#[derive(Debug, Clone, Copy)]
enum PreparationBoundary {
    Request,
    Next,
}

#[derive(Debug, Clone, Copy)]
enum PreparationExit {
    Fail,
    Cancel,
    CancelAndFail,
}

#[derive(Debug)]
struct PreparationHooks {
    boundary: PreparationBoundary,
    exit: PreparationExit,
    finishes: AtomicUsize,
}
impl PreparationHooks {
    fn prepare(&self, cancellation: CancellationToken) -> Result<(), HookError> {
        if matches!(
            self.exit,
            PreparationExit::Cancel | PreparationExit::CancelAndFail
        ) {
            cancellation.cancel();
        }
        match self.exit {
            PreparationExit::Fail | PreparationExit::CancelAndFail => {
                Err(HookError::new("preparation failed"))
            }
            PreparationExit::Cancel => Ok(()),
        }
    }
}
impl AgentHooks for PreparationHooks {
    fn prepare_request(
        &self,
        _: RequestContext,
        cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<RequestUpdate, HookError>> {
        Box::pin(async move {
            if matches!(self.boundary, PreparationBoundary::Request) {
                self.prepare(cancellation)?;
            }
            Ok(RequestUpdate::default())
        })
    }
    fn prepare_next_step(
        &self,
        _: StepContext,
        cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<NextStepUpdate, HookError>> {
        Box::pin(async move {
            self.prepare(cancellation)?;
            Ok(NextStepUpdate::default())
        })
    }
    fn finish_step(
        &self,
        _: StepContext,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<StepDecision, HookError>> {
        self.finishes.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(StepDecision::Continue) })
    }
}

#[tokio::test]
async fn preparation_exits_only_finish_steps_that_have_started() {
    for boundary in [PreparationBoundary::Request, PreparationBoundary::Next] {
        for exit in [
            PreparationExit::Fail,
            PreparationExit::Cancel,
            PreparationExit::CancelAndFail,
        ] {
            let (options, adapter) = setup(vec![text("first")]);
            let hooks = Arc::new(PreparationHooks {
                boundary,
                exit,
                finishes: AtomicUsize::new(0),
            });
            let mut agent = Agent::new(AgentOptions {
                hooks: hooks.clone(),
                ..options
            })
            .unwrap();
            let recorder = Arc::new(Recorder::default());
            let mut events = Observers::default();
            events.0.push(recorder.clone());
            let result = agent
                .prompt(vec![user("go")])
                .cancellation(CancellationToken::new())
                .events(&events)
                .await;
            let cancelled = matches!(exit, PreparationExit::Cancel)
                || matches!(
                    (boundary, exit),
                    (PreparationBoundary::Request, PreparationExit::CancelAndFail)
                );
            if cancelled {
                let run = result.unwrap();
                assert_eq!(run.outcome, LoopOutcome::Cancelled, "{boundary:?} {exit:?}");
                assert_eq!(run.step_count, 1, "{boundary:?} {exit:?}");
            } else {
                assert!(
                    matches!(result.unwrap_err().kind(), AgentErrorKind::Hook(_)),
                    "{boundary:?} {exit:?}"
                );
            }
            assert_eq!(
                adapter.calls(),
                usize::from(matches!(boundary, PreparationBoundary::Next))
            );
            assert_eq!(hooks.finishes.load(Ordering::SeqCst), 1);
            assert_eq!(
                lifecycle(&recorder),
                ["run start", "step start", "step end", "run end"]
            );
            assert!(!agent.state().is_running());
        }
    }
}

#[tokio::test]
async fn cancellation_before_first_step_has_only_a_run_lifecycle() {
    let (options, adapter) = setup(vec![]);
    let mut agent = Agent::new(options).unwrap();
    let handle = agent.handle();
    handle.steer(user("initial steering"));
    handle.follow_up(user("later"));
    let recorder = Arc::new(Recorder::default());
    let mut events = Observers::default();
    events.0.push(recorder.clone());
    let token = CancellationToken::new();
    token.cancel();
    let result = agent
        .prompt(vec![user("go")])
        .cancellation(token)
        .events(&events)
        .await
        .unwrap();
    assert_eq!(result.outcome, LoopOutcome::Cancelled);
    assert_eq!(result.step_count, 0);
    assert_eq!(result.usage, Usage::default());
    assert!(result.new_messages.is_empty());
    assert_eq!(adapter.calls(), 0);
    assert_eq!(lifecycle(&recorder), ["run start", "run end"]);
    assert_eq!(handle.pending().steering_len(), 0);
    assert_eq!(handle.pending().follow_up_len(), 1);
}

#[derive(Debug)]
struct RetryExit(PreparationExit);
impl AgentHooks for RetryExit {
    fn retry_model(
        &self,
        _: ModelRetryContext,
        cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<ModelRetryDecision, HookError>> {
        cancellation.cancel();
        Box::pin(async move {
            match self.0 {
                PreparationExit::Cancel => Ok(ModelRetryDecision::Stop),
                _ => Err(HookError::new("retry hook failed")
                    .with_source(std::io::Error::other("policy unavailable"))),
            }
        })
    }
}

#[tokio::test]
async fn retry_hook_failure_precedes_cancellation_but_success_observes_cancellation_first() {
    for exit in [PreparationExit::Cancel, PreparationExit::CancelAndFail] {
        let (options, adapter) = setup(vec![failed_draft()]);
        let mut agent = Agent::new(AgentOptions {
            hooks: Arc::new(RetryExit(exit)),
            ..options
        })
        .unwrap();
        let handle = agent.handle();
        handle.follow_up(user("later"));
        let recorder = Arc::new(Recorder::default());
        let mut events = Observers::default();
        events.0.push(recorder.clone());
        let result = agent
            .prompt(vec![user("go")])
            .cancellation(CancellationToken::new())
            .events(&events)
            .await;
        match exit {
            PreparationExit::Cancel => assert_eq!(result.unwrap().outcome, LoopOutcome::Cancelled),
            _ => {
                let error = result.unwrap_err();
                let AgentErrorKind::Hook(error) = error.kind() else {
                    panic!("expected retry hook failure");
                };
                assert_eq!(
                    std::error::Error::source(error).unwrap().to_string(),
                    "policy unavailable"
                );
            }
        }
        assert_eq!(adapter.calls(), 1);
        assert_eq!(handle.pending().follow_up_len(), 1);
        assert_eq!(
            lifecycle(&recorder),
            ["run start", "step start", "step end", "run end"]
        );
    }
}

#[derive(Debug)]
struct SelectedSteering {
    handle: AgentHandle,
    finishes: AtomicUsize,
    preparations: AtomicUsize,
}
impl AgentHooks for SelectedSteering {
    fn finish_step(
        &self,
        _: StepContext,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<StepDecision, HookError>> {
        if self.finishes.fetch_add(1, Ordering::SeqCst) == 0 {
            self.handle.steer(user("selected"));
        }
        Box::pin(async { Ok(StepDecision::Default) })
    }
    fn prepare_next_step(
        &self,
        _: StepContext,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<NextStepUpdate, HookError>> {
        if self.preparations.fetch_add(1, Ordering::SeqCst) == 0 {
            self.handle.steer(user("late"));
        }
        Box::pin(async { Ok(NextStepUpdate::default()) })
    }
}

#[tokio::test]
async fn selected_steering_is_carried_into_preparation_without_a_second_queue_read() {
    let (options, adapter) = setup(vec![text("first"), text("second"), text("third")]);
    let mut agent = Agent::new(options).unwrap();
    let handle = agent.handle();
    let hooks = Arc::new(SelectedSteering {
        handle: handle.clone(),
        finishes: AtomicUsize::new(0),
        preparations: AtomicUsize::new(0),
    });
    agent
        .prompt(vec![user("go")])
        .hooks(hooks)
        .cancellation(CancellationToken::new())
        .events(&())
        .await
        .unwrap();
    let requests = adapter.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(
        user_texts(&requests[1].context.messages),
        ["go", "selected"]
    );
    assert_eq!(
        user_texts(&requests[2].context.messages),
        ["go", "selected", "late"]
    );
}

#[tokio::test]
async fn multi_step_run_tracks_step_indices_and_accumulates_usage_matching_step_ends() {
    let mut step1 = calls(
        &[("c1", "echo", json!({"text": "hi"}))],
        StopReason::ToolUse,
    );
    step1.insert(
        step1.len() - 1,
        ScriptStep::Event(AdapterEvent::Usage(Usage {
            input_tokens: Some(100),
            output_tokens: Some(25),
            cache_read_tokens: Some(10),
            cache_write_tokens: None,
            reasoning_tokens: Some(8),
        })),
    );
    let mut step2 = text("final answer");
    step2.insert(
        step2.len() - 1,
        ScriptStep::Event(AdapterEvent::Usage(Usage {
            input_tokens: Some(140),
            output_tokens: Some(30),
            cache_read_tokens: Some(20),
            cache_write_tokens: None,
            reasoning_tokens: None,
        })),
    );

    let (options, _) = setup(vec![step1, step2]);
    let mut agent = Agent::new(AgentOptions {
        tools: vec![echo()],
        ..options
    })
    .unwrap();
    let recorder = Recorder::default();
    let result = agent
        .prompt(vec![user("go")])
        .cancellation(CancellationToken::new())
        .events(&recorder)
        .await
        .unwrap();

    assert_eq!(result.outcome, LoopOutcome::Completed);
    assert_eq!(result.step_count, 2);

    let mut expected_usage = Usage::default();
    let mut completed_steps = Vec::new();
    for (event, _) in recorder.0.lock().unwrap().iter() {
        if let AgentEvent::StepEnd {
            step_index,
            outcome: StepOutcome::Completed { assistant, .. },
        } = event
        {
            completed_steps.push(*step_index);
            expected_usage.accumulate(&assistant.usage);
        }
    }
    assert_eq!(completed_steps, [1, 2]);
    assert_eq!(result.usage, expected_usage);
    assert_eq!(
        result.usage,
        Usage {
            input_tokens: Some(240),
            output_tokens: Some(55),
            cache_read_tokens: Some(30),
            cache_write_tokens: None,
            reasoning_tokens: Some(8),
        }
    );
}
