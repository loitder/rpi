//! Public request construction, persistent state and run-local dependency contracts.
mod common;
use common::*;
use rpi_agent::{
    Agent, AgentContext, AgentErrorKind, AgentEvent, AgentHooks, AgentInput, AgentMessage,
    AgentOptions, AgentState, AgentToolResult, BoxFuture, CancellationToken, DynamicTool,
    EventSink, ExecutionCommitError, ExecutionFact, ExecutionSink, HookError, LoopOutcome,
    RegisteredTool, RequestContext, RequestUpdate, SubscriberError, Tool, ToolContext, ToolError,
};
use rpi_ai::{CacheHints, StopReason, SystemBlock};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use std::{
    future::IntoFuture,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

#[derive(Debug, Default)]
struct Preparation {
    calls: AtomicUsize,
    max_tokens: Option<u64>,
}
impl AgentHooks for Preparation {
    fn prepare_request(
        &self,
        mut context: RequestContext,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<RequestUpdate, HookError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(max_tokens) = self.max_tokens {
            context.options.max_tokens = Some(max_tokens);
        }
        Box::pin(async move {
            Ok(RequestUpdate {
                options: Some(context.options),
                ..RequestUpdate::default()
            })
        })
    }
}

#[derive(Debug, Default)]
struct Owner {
    facts: AtomicUsize,
    reject: bool,
}
impl ExecutionSink for Owner {
    fn commit<'a>(
        &'a self,
        _: ExecutionFact<'a>,
    ) -> BoxFuture<'a, Result<(), ExecutionCommitError>> {
        self.facts.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            if self.reject {
                Err(ExecutionCommitError::new("rejected this run"))
            } else {
                Ok(())
            }
        })
    }
}

#[tokio::test]
async fn unpolled_requests_do_not_touch_history_queues_callbacks_or_the_model() {
    let (options, adapter) = setup(vec![text("unused")]);
    let hooks = Arc::new(Preparation::default());
    let owner = Arc::new(Owner::default());
    let recorder = Arc::new(Recorder::default());
    let observers = Observers(vec![recorder.clone()]);
    let mut agent = Agent::new(AgentOptions {
        hooks: hooks.clone(),
        ..options
    })
    .unwrap();
    let control = agent.handle();
    control.steer(user("steering"));
    control.follow_up(user("follow-up"));

    drop(
        agent
            .prompt("discarded")
            .events(&observers)
            .execution_sink(owner.clone()),
    );
    drop(
        agent
            .prompt("also discarded")
            .events(&observers)
            .execution_sink(owner.clone())
            .into_future(),
    );

    assert!(agent.state().context().messages().is_empty());
    assert!(!agent.state().is_running());
    assert!(agent.state().error().is_none());
    assert_eq!(control.pending().steering_len(), 1);
    assert_eq!(control.pending().follow_up_len(), 1);
    assert_eq!(hooks.calls.load(Ordering::SeqCst), 0);
    assert_eq!(owner.facts.load(Ordering::SeqCst), 0);
    assert!(recorder.0.lock().unwrap().is_empty());
    assert_eq!(adapter.calls(), 0);
}

#[tokio::test]
async fn run_dependencies_expire_but_explicit_hook_updates_and_history_persist() {
    let (options, adapter) = setup(vec![text("first"), text("second")]);
    let defaults = Arc::new(Preparation::default());
    let override_hook = Arc::new(Preparation {
        max_tokens: Some(17),
        ..Default::default()
    });
    let owner = Arc::new(Owner::default());
    let recorder = Recorder::default();
    let cancellation = CancellationToken::new();
    let mut agent = Agent::new(AgentOptions {
        hooks: defaults.clone(),
        ..options
    })
    .unwrap();

    agent
        .prompt("one")
        .cancellation(cancellation.clone())
        .events(&recorder)
        .execution_sink(owner.clone())
        .hooks(override_hook.clone())
        .await
        .unwrap();
    let notifications = recorder.0.lock().unwrap().len();
    let facts = owner.facts.load(Ordering::SeqCst);
    assert!(facts > 0);
    assert_eq!(defaults.calls.load(Ordering::SeqCst), 0);
    cancellation.cancel();

    let result = agent.prompt("two").await.unwrap();
    assert_eq!(result.outcome, LoopOutcome::Completed);
    assert_eq!(defaults.calls.load(Ordering::SeqCst), 1);
    assert_eq!(override_hook.calls.load(Ordering::SeqCst), 1);
    assert_eq!(owner.facts.load(Ordering::SeqCst), facts);
    assert_eq!(recorder.0.lock().unwrap().len(), notifications);
    assert_eq!(agent.state().options().max_tokens, Some(17));
    let requests = adapter.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].options.max_tokens, Some(17));
    assert_eq!(user_texts(&requests[1].context.messages), ["one", "two"]);
}

#[tokio::test]
async fn rejected_owner_does_not_poison_the_next_run_or_its_default_sink() {
    let (options, adapter) = setup(vec![text("accepted")]);
    let owner = Arc::new(Owner {
        reject: true,
        ..Default::default()
    });
    let mut agent = Agent::new(options).unwrap();
    let error = agent
        .prompt("rejected")
        .execution_sink(owner.clone())
        .await
        .unwrap_err();
    assert!(matches!(error.kind(), AgentErrorKind::Commit(_)));
    assert!(error.new_messages().is_empty());
    assert!(!agent.state().is_running());
    assert!(agent.state().error().is_some());

    let result = agent.prompt("accepted").await.unwrap();
    assert_eq!(result.outcome, LoopOutcome::Completed);
    assert_eq!(owner.facts.load(Ordering::SeqCst), 1);
    assert_eq!(adapter.calls(), 1);
    assert_eq!(
        user_texts(&adapter.requests()[0].context.messages),
        ["accepted"]
    );
    assert!(agent.state().error().is_none());
}

struct RejectEvents;
impl EventSink for RejectEvents {
    fn on_event<'a>(
        &'a self,
        _: &'a AgentEvent,
        _: &'a AgentState,
    ) -> BoxFuture<'a, Result<(), SubscriberError>> {
        Box::pin(async { Err(SubscriberError::new("rejected this run")) })
    }
}

#[tokio::test]
async fn observer_failure_is_scoped_to_the_request() {
    let (options, adapter) = setup(vec![text("accepted")]);
    let mut agent = Agent::new(options).unwrap();
    let error = agent
        .prompt("rejected")
        .events(&RejectEvents)
        .await
        .unwrap_err();
    assert!(matches!(error.kind(), AgentErrorKind::Subscriber(_)));
    assert!(agent.state().context().messages().is_empty());
    assert!(!agent.state().is_running());
    agent.prompt("accepted").await.unwrap();
    assert_eq!(adapter.calls(), 1);
    assert!(agent.state().error().is_none());
}

#[tokio::test]
async fn strings_messages_and_batches_share_the_same_history_and_preserve_order() {
    let (options, adapter) = setup(vec![text("reply"); 5]);
    let mut agent = Agent::new(options).unwrap();
    let custom = AgentMessage::Custom {
        kind: "metadata".into(),
        data: json!({"key": 1}),
    };
    let AgentMessage::Model(model_message) = user("three") else {
        unreachable!()
    };
    let inputs: Vec<AgentInput> = vec![
        "one".into(),
        String::from("two").into(),
        model_message.into(),
        user("four").into(),
        vec![custom.clone(), user("five")].into(),
    ];
    for (index, input) in inputs.into_iter().enumerate() {
        let result = agent.prompt(input).await.unwrap();
        assert_eq!(result.new_messages.len(), if index == 4 { 3 } else { 2 });
    }
    let requests = adapter.requests();
    assert_eq!(
        user_texts(&requests[4].context.messages),
        ["one", "two", "three", "four", "five"]
    );
    assert_eq!(agent.state().context().messages()[8], custom);
    assert_eq!(agent.state().context().messages()[9], user("five"));
}

#[derive(Debug, Deserialize, JsonSchema)]
struct EchoParams {
    text: String,
}
#[derive(Debug)]
struct TypedEcho;
impl Tool for TypedEcho {
    type Params = EchoParams;
    fn name(&self) -> &str {
        "typed_echo"
    }
    fn description(&self) -> &str {
        "Echo typed text"
    }
    fn execute(
        &self,
        params: EchoParams,
        _: ToolContext,
    ) -> BoxFuture<'_, Result<AgentToolResult, ToolError>> {
        Box::pin(async move { Ok(AgentToolResult::text(params.text)) })
    }
}

#[tokio::test]
async fn options_register_typed_and_dynamic_tools_and_reject_duplicates_at_construction() {
    let (options, adapter) = setup(vec![
        calls(
            &[
                ("typed", "typed_echo", json!({"text":"first"})),
                ("dynamic", "dynamic_echo", json!({"text":"second"})),
            ],
            StopReason::ToolUse,
        ),
        text("done"),
    ]);
    let dynamic = DynamicTool::new(
        rpi_ai::Tool {
            name: "dynamic_echo".into(),
            description: "Echo dynamic text".into(),
            parameters: json!({"type":"object","properties":{"text":{"type":"string"}},"required":["text"]}),
        },
        |call, _| {
            Box::pin(async move {
                Ok(AgentToolResult::text(
                    call.arguments["text"].as_str().unwrap(),
                ))
            })
        },
    );
    let mut agent = Agent::new(AgentOptions {
        system: vec![SystemBlock::new("configured").with_cache_breakpoint(true)],
        cache: CacheHints {
            cache_breakpoints: true,
            prompt_cache_key: Some("rpi:test".into()),
            anthropic_context_editing: None,
        },
        tools: vec![
            RegisteredTool::new(TypedEcho),
            RegisteredTool::from(dynamic),
        ],
        ..options
    })
    .unwrap();
    assert_eq!(adapter.calls(), 0);
    let result = agent.prompt("go").await.unwrap();
    let results = tool_results(&result.new_messages);
    assert_eq!(results.len(), 2);
    assert_eq!(results[0].content, "first");
    assert_eq!(results[1].content, "second");
    assert_eq!(
        adapter.requests()[0].context.system,
        vec![SystemBlock::new("configured").with_cache_breakpoint(true)]
    );
    assert_eq!(
        adapter.requests()[0]
            .context
            .cache
            .prompt_cache_key
            .as_deref(),
        Some("rpi:test")
    );

    let (options, adapter) = setup(vec![]);
    assert!(
        Agent::new(AgentOptions {
            tools: vec![
                RegisteredTool::new(TypedEcho),
                RegisteredTool::new(TypedEcho)
            ],
            ..options
        })
        .is_err()
    );
    assert_eq!(adapter.calls(), 0);
    let (options, _) = setup(vec![]);
    assert!(
        Agent::new(AgentOptions {
            tools: vec![echo(), echo()],
            ..options
        })
        .is_err()
    );
}

#[tokio::test]
async fn replacing_context_synchronizes_the_next_request_without_reemitting_old_history() {
    let (options, adapter) = setup(vec![text("first"), text("second"), text("third")]);
    let mut agent = Agent::new(AgentOptions {
        system: vec![SystemBlock::new("old")],
        ..options
    })
    .unwrap();
    agent.prompt("old question").await.unwrap();
    agent
        .replace_context(
            AgentContext::new()
                .with_system(vec![
                    SystemBlock::new("base"),
                    SystemBlock::new("skills").with_cache_breakpoint(true),
                ])
                .with_cache_hints(CacheHints {
                    cache_breakpoints: true,
                    prompt_cache_key: Some("rpi:replaced".into()),
                    anthropic_context_editing: None,
                })
                .with_messages(vec![user("restored")]),
        )
        .unwrap();
    let recorder = Recorder::default();
    let result = agent
        .prompt("new question")
        .events(&recorder)
        .await
        .unwrap();
    assert_eq!(result.new_messages.len(), 2);
    let requests = adapter.requests();
    assert_eq!(
        user_texts(&requests[1].context.messages),
        ["restored", "new question"]
    );
    assert_eq!(
        requests[1].context.system,
        vec![
            SystemBlock::new("base"),
            SystemBlock::new("skills").with_cache_breakpoint(true),
        ]
    );
    assert_eq!(
        requests[1].context.cache.prompt_cache_key.as_deref(),
        Some("rpi:replaced")
    );
    let restored = user("restored");
    assert!(
        recorder
            .0
            .lock()
            .unwrap()
            .iter()
            .all(|(event, _)| !matches!(event,
                AgentEvent::MessageEnd(message) if message == &restored
            ))
    );

    agent.set_system(vec![SystemBlock::new("mutated")]);
    agent.set_cache_hints(CacheHints {
        cache_breakpoints: false,
        prompt_cache_key: Some("rpi:mutated".into()),
        anthropic_context_editing: None,
    });
    agent.prompt("third question").await.unwrap();
    let requests = adapter.requests();
    assert_eq!(
        requests[2].context.system,
        vec![SystemBlock::new("mutated")]
    );
    assert_eq!(
        requests[2].context.cache.prompt_cache_key.as_deref(),
        Some("rpi:mutated")
    );
}

#[test]
fn requests_and_their_execution_futures_are_send() {
    fn assert_send<T: Send>(_: T) {}
    let (options, _) = setup(vec![]);
    let mut agent = Agent::new(options).unwrap();
    assert_send(agent.prompt("not started"));
    assert_send(agent.prompt("also not started").into_future());
}
