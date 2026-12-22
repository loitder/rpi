//! Configuration, preflight validation and deterministic model handoff contracts.
use rpi_ai::{
    message::*,
    provider::*,
    transform::{ResolvedModel, transform_messages},
    usage::Usage,
    *,
};
use serde_json::json;
fn model() -> Model {
    let mut m = Model::new("local", "model", ApiKind::AnthropicMessages);
    m.capabilities = ModelCapabilities {
        image_input: true,
        tool_calling: true,
        reasoning: false,
    };
    m.max_output_tokens = Some(128);
    m
}
fn origin(model: &Model) -> MessageOrigin {
    MessageOrigin {
        provider: model.key.provider.clone(),
        api: model.api,
        model: model.key.id.clone(),
        endpoint: "http://localhost/v1".into(),
    }
}
fn target() -> ResolvedModel {
    let model = model();
    ResolvedModel {
        origin: origin(&model),
        model,
    }
}
fn assistant(blocks: Vec<AssistantContent>) -> Message {
    Message::Assistant(AssistantMessage {
        origin: target().origin,
        content: blocks,
        usage: Usage::default(),
        stop_reason: StopReason::ToolUse,
    })
}
fn call(id: &str) -> AssistantContent {
    AssistantContent::ToolCall(ToolCall {
        id: id.into(),
        name: "echo".into(),
        arguments: Default::default(),
    })
}
fn result(id: &str) -> Message {
    Message::ToolResult(ToolResultMessage {
        tool_call_id: id.into(),
        content: format!("result:{id}"),
        is_error: false,
    })
}
fn input() -> Context {
    Context {
        messages: vec![Message::User(UserMessage {
            content: vec![UserContent::Text("hello".into())],
        })],
        ..Default::default()
    }
}
#[test]
fn handoff_strips_thinking_retains_visible_content_reorders_results_without_mutation() {
    let history = vec![
        assistant(vec![
            AssistantContent::Thinking(ThinkingContent {
                text: "thinking".into(),
                replay: Some(ReplayMetadata::AnthropicSignature("sig".into())),
            }),
            AssistantContent::RedactedThinking(ReplayMetadata::AnthropicRedacted("secret".into())),
            AssistantContent::Text("visible".into()),
            call("bad id"),
            call("good_id"),
        ]),
        result("good_id"),
        result("bad id"),
    ];
    let saved = history.clone();
    let same = transform_messages(&history, &target()).unwrap();
    assert_eq!(same.report.thinking_retained_count, 2);
    assert_eq!(same.report.thinking_stripped_count, 0);
    assert_eq!(same.report.remapped_call_ids, 1);
    assert_eq!(same.report.dropped_empty_assistants, 0);
    let Message::Assistant(same_assistant) = &same.messages[0] else {
        panic!()
    };
    let Message::Assistant(original_assistant) = &history[0] else {
        panic!()
    };
    assert_eq!(same_assistant.content[..3], original_assistant.content[..3]);
    let Message::ToolResult(first_result) = &same.messages[1] else {
        panic!()
    };
    assert_eq!(first_result.content, "result:bad id");
    assert_eq!(history, saved);
    let mut target = target();
    target.origin.endpoint = "https://different/v1".into();
    let converted = transform_messages(&history, &target).unwrap();
    assert_eq!(converted.report.thinking_retained_count, 0);
    assert_eq!(converted.report.thinking_stripped_count, 2);
    assert_eq!(converted.report.remapped_call_ids, 1);
    assert_eq!(converted.report.dropped_empty_assistants, 0);
    assert_eq!(history, saved);
    assert_eq!(converted, transform_messages(&history, &target).unwrap());
    let second = transform_messages(&converted.messages, &target).unwrap();
    assert_eq!(second.messages, converted.messages);
    assert_eq!(second.report.remapped_call_ids, 0);
    assert_eq!(second.report.thinking_stripped_count, 0);
    assert_eq!(second.report.dropped_empty_assistants, 0);
    let Message::Assistant(a) = &converted.messages[0] else {
        panic!()
    };
    assert_eq!(a.content.len(), 3);
    let Message::Assistant(original) = &history[0] else {
        panic!()
    };
    assert_eq!(a.origin, original.origin);
    assert_eq!(a.text(), "visible");
    let AssistantContent::ToolCall(call) = &a.content[1] else {
        panic!()
    };
    let Message::ToolResult(result) = &converted.messages[1] else {
        panic!()
    };
    assert_eq!(call.id, result.tool_call_id);
    assert_ne!(call.id, "bad id");
    assert!(call.id.len() <= 64);
}
#[test]
fn every_origin_component_and_metadata_tag_controls_replay() {
    let message = assistant(vec![
        AssistantContent::Thinking(ThinkingContent {
            text: String::new(),
            replay: Some(ReplayMetadata::AnthropicSignature("sig".into())),
        }),
        AssistantContent::RedactedThinking(ReplayMetadata::AnthropicRedacted("opaque".into())),
    ]);
    assert_eq!(
        transform_messages(std::slice::from_ref(&message), &target())
            .unwrap()
            .messages,
        std::slice::from_ref(&message)
    );
    for component in ["provider", "api", "model", "endpoint"] {
        let mut t = target();
        match component {
            "provider" => t.origin.provider = "other".into(),
            "api" => {
                t.origin.api = ApiKind::OpenAiChat;
                t.model.api = ApiKind::OpenAiChat;
            }
            "model" => t.origin.model = "other".into(),
            _ => t.origin.endpoint = "http://other/v1".into(),
        }
        let out = transform_messages(std::slice::from_ref(&message), &t).unwrap();
        assert!(out.messages.is_empty());
        assert_eq!(out.report.thinking_stripped_count, 2);
        assert_eq!(out.report.dropped_empty_assistants, 1);
    }
    let wrong = assistant(vec![AssistantContent::Thinking(ThinkingContent {
        text: "thought".into(),
        replay: Some(ReplayMetadata::AnthropicRedacted("invalid tag".into())),
    })]);
    let wrong_out = transform_messages(&[wrong], &target()).unwrap();
    assert!(wrong_out.messages.is_empty());
    assert_eq!(wrong_out.report.thinking_stripped_count, 1);
    assert_eq!(wrong_out.report.dropped_empty_assistants, 1);
}
#[test]
fn id_normalization_reserves_valid_ids_and_resolves_collisions_deterministically() {
    let history = vec![
        assistant(vec![call("bad id"), call("bad-id"), call("good_id")]),
        result("bad id"),
        result("bad-id"),
        result("good_id"),
    ];
    let normalized = transform_messages(&history, &target()).unwrap();
    assert_eq!(normalized.report.remapped_call_ids, 2);
    let Message::Assistant(a) = &normalized.messages[0] else {
        panic!()
    };
    let AssistantContent::ToolCall(first) = &a.content[0] else {
        panic!()
    };
    let colliding = first.id.clone();
    let history = vec![
        assistant(vec![call("bad id"), call(&colliding), call("good_id")]),
        result("good_id"),
        result(&colliding),
        result("bad id"),
    ];
    let normalized = transform_messages(&history, &target()).unwrap();
    assert_eq!(normalized.report.remapped_call_ids, 1);
    let Message::Assistant(a) = &normalized.messages[0] else {
        panic!()
    };
    let AssistantContent::ToolCall(first) = &a.content[0] else {
        panic!()
    };
    let AssistantContent::ToolCall(second) = &a.content[1] else {
        panic!()
    };
    assert_ne!(first.id, second.id);
    assert_eq!(second.id, colliding);
    assert!(first.id.len() <= 64);
}

#[test]
fn cross_step_duplicate_call_ids_are_remapped_deterministically_and_idempotently() {
    // First discover the remapped ID that step 1 would generate for "call_0" so we can ALSO
    // place it in step 2 as a valid first-occurrence ID and prove zero cross-step collision!
    let probe_history = vec![
        assistant(vec![call("call_0")]),
        result("call_0"),
        assistant(vec![call("call_0")]),
        result("call_0"),
    ];
    let probe = transform_messages(&probe_history, &target()).unwrap();
    assert_eq!(probe.report.remapped_call_ids, 1);
    let Message::Assistant(step1_assistant) = &probe.messages[2] else {
        panic!()
    };
    let AssistantContent::ToolCall(step1_probe_call) = &step1_assistant.content[0] else {
        panic!()
    };
    let would_collide = step1_probe_call.id.clone();

    let history = vec![
        assistant(vec![call("call_0")]),
        Message::ToolResult(ToolResultMessage {
            tool_call_id: "call_0".into(),
            content: "step0_result".into(),
            is_error: false,
        }),
        assistant(vec![call("call_0")]),
        Message::ToolResult(ToolResultMessage {
            tool_call_id: "call_0".into(),
            content: "step1_result".into(),
            is_error: false,
        }),
        assistant(vec![call(&would_collide)]),
        Message::ToolResult(ToolResultMessage {
            tool_call_id: would_collide.clone(),
            content: "step2_result".into(),
            is_error: false,
        }),
    ];

    let first = transform_messages(&history, &target()).unwrap();
    assert_eq!(first.report.remapped_call_ids, 1);

    let extract = |assistant_idx: usize, result_idx: usize| -> (String, String, String) {
        let Message::Assistant(a) = &first.messages[assistant_idx] else {
            panic!()
        };
        let AssistantContent::ToolCall(c) = &a.content[0] else {
            panic!()
        };
        let Message::ToolResult(r) = &first.messages[result_idx] else {
            panic!()
        };
        assert_eq!(c.id, r.tool_call_id);
        (c.id.clone(), r.tool_call_id.clone(), r.content.clone())
    };

    let (id0, _, content0) = extract(0, 1);
    let (id1, _, content1) = extract(2, 3);
    let (id2, _, content2) = extract(4, 5);

    assert_eq!(id0, "call_0");
    assert_eq!(content0, "step0_result");
    assert_ne!(id1, "call_0");
    assert_ne!(id1, would_collide);
    assert_eq!(content1, "step1_result");
    assert_eq!(id2, would_collide);
    assert_eq!(content2, "step2_result");

    // Strict idempotency on second pass
    let second = transform_messages(&first.messages, &target()).unwrap();
    assert_eq!(second.messages, first.messages);
    assert_eq!(second.report.remapped_call_ids, 0);
    assert_eq!(second.report.thinking_stripped_count, 0);
    assert_eq!(second.report.dropped_empty_assistants, 0);
}
#[test]
fn tool_history_rejects_duplicates_orphans_missing_results_and_interrupted_groups() {
    let cases = vec![
        vec![result("x")],
        vec![assistant(vec![call("x")])],
        vec![assistant(vec![call("x"), call("x")]), result("x")],
        vec![assistant(vec![call("x")]), result("x"), result("x")],
        vec![
            assistant(vec![call("x")]),
            input().messages.remove(0),
            result("x"),
        ],
        vec![assistant(vec![call("x")]), assistant(vec![]), result("x")],
    ];
    for history in cases {
        assert!(matches!(
            transform_messages(&history, &target()),
            Err(RequestError::ToolHistory(_))
        ));
    }
}
#[test]
fn image_capability_and_tool_history_capability_are_checked() {
    let image = Message::User(UserMessage {
        content: vec![UserContent::Image {
            mime_type: "image/png".into(),
            data: "YQ==".into(),
        }],
    });
    let mut t = target();
    assert!(transform_messages(std::slice::from_ref(&image), &t).is_ok());
    t.model.capabilities.image_input = false;
    assert!(matches!(
        transform_messages(&[image], &t),
        Err(RequestError::Unsupported(_))
    ));
    t.model.capabilities.tool_calling = false;
    assert!(transform_messages(&[assistant(vec![call("a")]), result("a")], &t).is_err());
}
#[test]
fn registry_validates_urls_headers_duplicate_keys_and_compatibility() {
    for url in [
        "not a url",
        "ftp://localhost/v1",
        "http://user:pass@localhost/v1",
        "http://localhost/v1?q=secret",
        "http://localhost/v1#fragment",
    ] {
        assert!(
            Client::builder()
                .provider(ProviderOptions::new("local", url, Auth::None))
                .build()
                .is_err()
        );
    }
    let provider = ProviderOptions::new("local", "http://localhost/v1/", Auth::None);
    assert!(matches!(
        Client::builder()
            .provider(provider.clone())
            .provider(provider.clone())
            .build(),
        Err(ConfigError::Duplicate(_))
    ));
    assert!(Client::builder().model(model()).build().is_err());
    assert!(
        Client::builder()
            .provider(provider.clone())
            .model(model())
            .model(model())
            .build()
            .is_err()
    );
    let mut invalid = provider.clone();
    invalid.headers.insert("bad\nname".into(), "value".into());
    assert!(Client::builder().provider(invalid).build().is_err());
    let mut invalid = model();
    invalid.compatibility = Compatibility::OpenAiChat(Default::default());
    assert!(
        Client::builder()
            .provider(provider.clone())
            .model(invalid)
            .build()
            .is_err()
    );
    let mut other = model();
    other.key.provider = "other".into();
    let client = Client::builder()
        .provider(provider)
        .provider(ProviderOptions::new("other", "http://other/v1", Auth::None))
        .model(model())
        .model(other)
        .build()
        .unwrap();
    assert!(client.model("local", "model").is_ok());
    assert!(client.model("other", "model").is_ok());
    assert!(client.model("missing", "model").is_err());
}
#[test]
fn debug_and_errors_redact_credentials_and_header_values() {
    let secret = Secret::new("secret-value");
    assert!(!format!("{secret:?}").contains("secret-value"));
    let mut provider = ProviderOptions::new(
        "local",
        "http://user:secret-value@localhost/v1",
        Auth::Bearer(secret),
    );
    provider
        .headers
        .insert("x-private".into(), "header-secret".into());
    let mut builder = Client::builder();
    builder.provider(provider);
    let debug = format!("{builder:?}");
    assert!(!debug.contains("secret-value"));
    assert!(!debug.contains("header-secret"));
    let error = builder.build().unwrap_err();
    assert!(!format!("{error:?}").contains("secret-value"));
}
#[test]
fn request_preflight_is_synchronous_and_rejects_unsupported_choices() {
    let client = Client::builder()
        .provider(ProviderOptions::new(
            "local",
            "http://localhost/v1",
            Auth::None,
        ))
        .build()
        .unwrap();
    let model = model();
    for options in [
        RequestOptions {
            temperature: Some(f32::NAN),
            ..Default::default()
        },
        RequestOptions {
            temperature: Some(1.1),
            ..Default::default()
        },
        RequestOptions {
            max_tokens: Some(0),
            ..Default::default()
        },
        RequestOptions {
            max_tokens: Some(129),
            ..Default::default()
        },
        RequestOptions {
            reasoning: Some(ReasoningLevel::High),
            ..Default::default()
        },
        RequestOptions {
            tool_choice: Some(ToolChoice::Required),
            ..Default::default()
        },
        RequestOptions {
            tool_choice: Some(ToolChoice::Named("absent".into())),
            ..Default::default()
        },
    ] {
        assert!(
            client
                .stream(&model, input(), options, RequestControl::default())
                .is_err()
        );
    }
    let mut model = model;
    model.max_output_tokens = None;
    assert!(
        client
            .stream(
                &model,
                input(),
                RequestOptions::default(),
                RequestControl::default()
            )
            .is_err()
    );
    let mut context = input();
    let tool = Tool {
        name: "echo".into(),
        description: String::new(),
        parameters: json!({"type":"object"}),
    };
    context.tools = vec![tool.clone(), tool];
    assert!(
        client
            .stream(
                &self::model(),
                context,
                RequestOptions::default(),
                RequestControl::default()
            )
            .is_err()
    );
}
#[test]
fn serializable_domain_roundtrip_and_unknown_usage_total() {
    let message = assistant(vec![
        call("one"),
        AssistantContent::Thinking(ThinkingContent {
            text: "x".into(),
            replay: Some(ReplayMetadata::AnthropicSignature("signature".into())),
        }),
    ]);
    let json = serde_json::to_string(&message).unwrap();
    assert_eq!(serde_json::from_str::<Message>(&json).unwrap(), message);
    assert_eq!(Usage::default().total_tokens(), None);
    assert_eq!(
        Usage {
            input_tokens: Some(u64::MAX),
            output_tokens: Some(1),
            ..Default::default()
        }
        .total_tokens(),
        None
    );
}
