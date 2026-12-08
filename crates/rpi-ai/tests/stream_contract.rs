//! Deterministic SDK behavior regression tests.
#![cfg(feature = "test-util")]
use rpi_ai::{
    api::{
        EventStream,
        scripted::{ScriptStep as S, ScriptedAdapter},
    },
    error::{GenerationError, StreamErrorKind as K},
    message::*,
    stream::{AdapterEvent as E, ContentDelta as D},
    *,
};
use std::{sync::Arc, time::Duration};
fn origin() -> MessageOrigin {
    MessageOrigin {
        provider: "local".into(),
        api: ApiKind::OpenAiChat,
        model: "test".into(),
        endpoint: "http://localhost/v1".into(),
    }
}
fn input() -> Context {
    Context {
        messages: vec![Message::User(UserMessage {
            content: vec![UserContent::Text("hello".into())],
        })],
        ..Default::default()
    }
}
fn client(scripts: Vec<Vec<S>>) -> (Client, Model, ScriptedAdapter) {
    let adapter = ScriptedAdapter::new(ApiKind::OpenAiChat, scripts);
    let mut model = Model::new("local", "test", ApiKind::OpenAiChat);
    model.capabilities.tool_calling = true;
    let client = Client::builder()
        .provider(ProviderOptions::new(
            "local",
            "http://localhost/v1/",
            Auth::None,
        ))
        .model(model.clone())
        .adapter(adapter.clone())
        .build()
        .unwrap();
    (client, model, adapter)
}
fn text_events() -> Vec<S> {
    vec![
        S::Event(E::BlockStart {
            index: 0,
            kind: BlockKind::Text,
        }),
        S::Event(E::BlockDelta {
            index: 0,
            delta: D::Text("hello".into()),
        }),
        S::Event(E::BlockEnd {
            index: 0,
            replay: None,
        }),
        S::Event(E::Done {
            reason: StopReason::Stop,
        }),
    ]
}
fn raw(events: Vec<E>, limits: ResourceLimits) -> AssistantStream {
    let events: EventStream = Box::pin(futures::stream::iter(events.into_iter().map(Ok)));
    AssistantStream::new(origin(), events, RequestControl::default(), limits)
}
#[tokio::test]
async fn lazy_finish_and_all_consumption_modes_execute_once() {
    for read in [0, 1, 3, 5, 8] {
        let (client, model, script) = client(vec![text_events()]);
        let mut stream = client
            .stream(
                &model,
                input(),
                RequestOptions::default(),
                RequestControl::default(),
            )
            .unwrap();
        assert_eq!(script.calls(), 0);
        for _ in 0..read {
            stream.next().await;
        }
        drop(client);
        let message = stream.finish().await.unwrap();
        assert_eq!(message.text(), "hello");
        assert_eq!(message.origin, origin());
        assert_eq!(script.calls(), 1);
    }
}
#[tokio::test]
async fn failure_after_delta_preserves_raw_tool_fragments_and_finish_reuses_error() {
    let (client, model, script) = client(vec![vec![
        S::Event(E::BlockStart {
            index: 0,
            kind: BlockKind::ToolCall,
        }),
        S::Event(E::BlockDelta {
            index: 0,
            delta: D::ToolCall {
                id: "call".into(),
                name: "read".into(),
                arguments: "{\"p\":".into(),
            },
        }),
        S::Error(GenerationError::new(K::Http)),
    ]]);
    let mut stream = client
        .stream(
            &model,
            input(),
            RequestOptions::default(),
            RequestControl::default(),
        )
        .unwrap();
    let mut saved = None;
    while let Some(event) = stream.next().await {
        if let Err(error) = event {
            saved = Some(error);
        }
    }
    let saved = saved.unwrap();
    assert!(
        matches!(&saved.partial().blocks[0].content, PartialBlockContent::Open(DraftContent::ToolCall { arguments, .. }) if arguments == "{\"p\":")
    );
    let error = stream.finish().await.unwrap_err();
    assert_eq!(error.kind(), K::Http);
    assert_eq!(error.partial(), saved.partial());
    assert_eq!(script.calls(), 1);
}
#[tokio::test]
async fn validates_lifecycle_without_panics_or_false_success() {
    let start = E::BlockStart {
        index: 0,
        kind: BlockKind::Text,
    };
    let end = E::BlockEnd {
        index: 0,
        replay: None,
    };
    let delta = E::BlockDelta {
        index: 0,
        delta: D::Text("x".into()),
    };
    let done = E::Done {
        reason: StopReason::Stop,
    };
    let cases = vec![
        vec![E::Start { origin: origin() }],
        vec![delta.clone()],
        vec![start.clone(), start.clone()],
        vec![start.clone(), end.clone(), delta],
        vec![start.clone(), done.clone()],
        vec![E::BlockStart {
            index: 1,
            kind: BlockKind::Text,
        }],
        vec![
            start.clone(),
            E::BlockDelta {
                index: 0,
                delta: D::Thinking("x".into()),
            },
        ],
        vec![start.clone(), end.clone(), end],
        vec![start],
    ];
    for events in cases {
        assert!(
            raw(events, ResourceLimits::default())
                .finish()
                .await
                .is_err()
        );
    }
    let message = raw(
        vec![
            E::BlockStart {
                index: 0,
                kind: BlockKind::Text,
            },
            E::BlockEnd {
                index: 0,
                replay: None,
            },
            done,
        ],
        ResourceLimits::default(),
    )
    .finish()
    .await
    .unwrap();
    assert_eq!(message.content, [AssistantContent::Text(String::new())]);
}
#[tokio::test]
async fn interleaved_tools_and_usage_snapshots_keep_first_appearance_order() {
    let events = vec![
        E::BlockStart {
            index: 0,
            kind: BlockKind::ToolCall,
        },
        E::BlockStart {
            index: 1,
            kind: BlockKind::ToolCall,
        },
        E::BlockDelta {
            index: 1,
            delta: D::ToolCall {
                id: "b".into(),
                name: "tool".into(),
                arguments: "{\"b\":2}".into(),
            },
        },
        E::BlockDelta {
            index: 0,
            delta: D::ToolCall {
                id: "a".into(),
                name: "to".into(),
                arguments: "{".into(),
            },
        },
        E::BlockDelta {
            index: 0,
            delta: D::ToolCall {
                id: "".into(),
                name: "ol".into(),
                arguments: "\"a\":1}".into(),
            },
        },
        E::BlockEnd {
            index: 1,
            replay: None,
        },
        E::Usage(rpi_ai::usage::Usage {
            input_tokens: Some(4),
            ..Default::default()
        }),
        E::BlockEnd {
            index: 0,
            replay: None,
        },
        E::Usage(rpi_ai::usage::Usage {
            input_tokens: Some(5),
            output_tokens: Some(3),
            ..Default::default()
        }),
        E::Done {
            reason: StopReason::ToolUse,
        },
    ];
    let message = raw(events, ResourceLimits::default())
        .finish()
        .await
        .unwrap();
    let AssistantContent::ToolCall(a) = &message.content[0] else {
        panic!()
    };
    let AssistantContent::ToolCall(b) = &message.content[1] else {
        panic!()
    };
    assert_eq!(a.id, "a");
    assert_eq!(b.id, "b");
    assert_eq!(a.name, "tool");
    assert_eq!(a.arguments["a"], 1);
    assert_eq!(message.usage.total_tokens(), Some(8));
}
#[tokio::test]
async fn invalid_tool_json_remains_a_draft_including_on_length_stop() {
    for arguments in ["", "[]", "null", "1", "{bad", "\"x\""] {
        let events = vec![
            E::BlockStart {
                index: 0,
                kind: BlockKind::ToolCall,
            },
            E::BlockDelta {
                index: 0,
                delta: D::ToolCall {
                    id: "a".into(),
                    name: "tool".into(),
                    arguments: arguments.into(),
                },
            },
            E::BlockEnd {
                index: 0,
                replay: None,
            },
            E::Done {
                reason: StopReason::Length,
            },
        ];
        let error = raw(events, ResourceLimits::default())
            .finish()
            .await
            .unwrap_err();
        assert_eq!(error.kind(), K::InvalidJson);
        assert!(matches!(
            error.partial().blocks[0].content,
            PartialBlockContent::Open(_)
        ));
    }
}
#[tokio::test]
async fn cancellation_of_next_wait_does_not_reset_the_request_or_lose_events() {
    let barrier = Arc::new(tokio::sync::Notify::new());
    let mut steps = text_events();
    steps.insert(1, S::Barrier(barrier.clone()));
    let (client, model, script) = client(vec![steps]);
    let mut stream = client
        .stream(
            &model,
            input(),
            RequestOptions::default(),
            RequestControl::default(),
        )
        .unwrap();
    stream.next().await.unwrap().unwrap();
    stream.next().await.unwrap().unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(5), stream.next())
            .await
            .is_err()
    );
    barrier.notify_one();
    assert_eq!(stream.finish().await.unwrap().text(), "hello");
    assert_eq!(script.calls(), 1);
}
#[tokio::test]
async fn cancellation_and_timeout_are_distinct_and_terminal() {
    let (client, model, script) = client(vec![text_events()]);
    let control = RequestControl::default();
    control.cancellation.cancel();
    let mut stream = client
        .stream(&model, input(), RequestOptions::default(), control)
        .unwrap();
    assert!(matches!(
        stream.next().await.unwrap().unwrap(),
        StreamEvent::Start { .. }
    ));
    assert_eq!(
        stream.next().await.unwrap().unwrap_err().kind(),
        K::Cancelled
    );
    assert!(stream.next().await.is_none());
    assert_eq!(stream.finish().await.unwrap_err().kind(), K::Cancelled);
    assert_eq!(script.calls(), 0);
    let mut stream = client
        .stream(
            &model,
            input(),
            RequestOptions::default(),
            RequestControl {
                timeout: Some(Duration::from_millis(5)),
                ..Default::default()
            },
        )
        .unwrap();
    stream.next().await.unwrap().unwrap();
    tokio::time::sleep(Duration::from_millis(15)).await;
    assert_eq!(stream.finish().await.unwrap_err().kind(), K::Timeout);
    assert_eq!(script.calls(), 0);
    let barrier = Arc::new(tokio::sync::Notify::new());
    let (client, model, _) = self::client(vec![vec![S::Barrier(barrier)]]);
    let control = RequestControl::default();
    let token = control.cancellation.clone();
    let mut stream = client
        .stream(&model, input(), RequestOptions::default(), control)
        .unwrap();
    stream.next().await.unwrap().unwrap();
    let future = stream.next();
    let cancel = async {
        tokio::task::yield_now().await;
        token.cancel();
    };
    let (event, ()) = tokio::join!(future, cancel);
    assert_eq!(event.unwrap().unwrap_err().kind(), K::Cancelled);
}
#[tokio::test]
async fn resource_limits_preserve_last_accepted_content() {
    let events = vec![
        E::BlockStart {
            index: 0,
            kind: BlockKind::Text,
        },
        E::BlockDelta {
            index: 0,
            delta: D::Text("abcd".into()),
        },
    ];
    let error = raw(
        events,
        ResourceLimits {
            max_response_bytes: 3,
            ..Default::default()
        },
    )
    .finish()
    .await
    .unwrap_err();
    assert_eq!(error.kind(), K::ResourceLimit);
    assert!(
        matches!(&error.partial().blocks[0].content, PartialBlockContent::Open(DraftContent::Text { text }) if text.is_empty())
    );
    let error = raw(
        vec![
            E::BlockStart {
                index: 0,
                kind: BlockKind::Text,
            },
            E::BlockStart {
                index: 1,
                kind: BlockKind::Text,
            },
        ],
        ResourceLimits {
            max_blocks: 1,
            ..Default::default()
        },
    )
    .finish()
    .await
    .unwrap_err();
    assert_eq!(error.kind(), K::ResourceLimit);
    let error = raw(
        vec![
            E::BlockStart {
                index: 0,
                kind: BlockKind::ToolCall,
            },
            E::BlockDelta {
                index: 0,
                delta: D::ToolCall {
                    id: "a".into(),
                    name: "t".into(),
                    arguments: "{}".into(),
                },
            },
        ],
        ResourceLimits {
            max_tool_arguments_bytes: 1,
            ..Default::default()
        },
    )
    .finish()
    .await
    .unwrap_err();
    assert_eq!(error.kind(), K::ResourceLimit);
}
#[tokio::test]
async fn send_sync_and_offline_tool_loop() {
    fn send_sync<T: Send + Sync>() {}
    fn send<T: Send>(_: &T) {}
    send_sync::<Client>();
    send_sync::<StreamError>();
    send_sync::<ConfigError>();
    send_sync::<RequestError>();
    send_sync::<CompleteError>();
    let first = vec![
        S::Event(E::BlockStart {
            index: 0,
            kind: BlockKind::ToolCall,
        }),
        S::Event(E::BlockDelta {
            index: 0,
            delta: D::ToolCall {
                id: "call_1".into(),
                name: "echo".into(),
                arguments: "{\"value\":7}".into(),
            },
        }),
        S::Event(E::BlockEnd {
            index: 0,
            replay: None,
        }),
        S::Event(E::Done {
            reason: StopReason::ToolUse,
        }),
    ];
    let (client, model, script) = client(vec![first, text_events()]);
    let mut context = input();
    context.tools.push(Tool {
        name: "echo".into(),
        description: String::new(),
        parameters: serde_json::json!({"type":"object"}),
    });
    let future = client.complete(
        &model,
        context.clone(),
        RequestOptions::default(),
        RequestControl::default(),
    );
    send(&future);
    let first = future.await.unwrap();
    assert_eq!(first.stop_reason, StopReason::ToolUse);
    let AssistantContent::ToolCall(call) = &first.content[0] else {
        panic!()
    };
    let result = ToolResultMessage {
        tool_call_id: call.id.clone(),
        content: call.arguments["value"].to_string(),
        is_error: false,
    };
    context
        .messages
        .extend([Message::Assistant(first), Message::ToolResult(result)]);
    let stream = client
        .stream(
            &model,
            context,
            RequestOptions::default(),
            RequestControl::default(),
        )
        .unwrap();
    send(&stream);
    let future = stream.finish();
    send(&future);
    assert_eq!(future.await.unwrap().text(), "hello");
    assert_eq!(script.calls(), 2);
    assert_eq!(script.requests()[1].context.messages.len(), 3);
}
