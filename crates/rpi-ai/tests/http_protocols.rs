//! Deterministic SDK behavior regression tests.
mod common;
use common::*;
use rpi_ai::{error::StreamErrorKind as K, message::*, provider::*, *};
use serde_json::{Value, json};
use std::sync::atomic::Ordering;
#[tokio::test]
async fn openai_chunked_utf8_interleaved_tools_and_usage_after_finish() {
    for split in [1, 7, 65536] {
        let mut mock = mock(
            200,
            "text/event-stream; charset=utf-8",
            include_str!("fixtures/openai.sse"),
            split,
        )
        .await;
        let (client, model) = setup(&mock.url, ApiKind::OpenAiChat);
        let mut stream = client
            .stream(
                &model,
                input(),
                RequestOptions::default(),
                RequestControl::default(),
            )
            .unwrap();
        assert_eq!(mock.calls.load(Ordering::SeqCst), 0);
        stream.next().await.unwrap().unwrap();
        assert_eq!(mock.calls.load(Ordering::SeqCst), 0);
        let message = stream.finish().await.unwrap();
        assert_eq!(mock.calls.load(Ordering::SeqCst), 1);
        assert_eq!(message.text(), "你好between");
        assert_eq!(message.stop_reason, StopReason::ToolUse);
        assert_eq!(message.content.len(), 4);
        assert!(
            matches!(&message.content[1], AssistantContent::ToolCall(t) if t.id == "call_b" && t.arguments["b"] == 2)
        );
        assert!(
            matches!(&message.content[2], AssistantContent::ToolCall(t) if t.id == "call_a" && t.arguments["a"] == 1)
        );
        assert_eq!(message.usage.total_tokens(), Some(15));
        assert_eq!(message.usage.cache_read_tokens, Some(2));
        assert_eq!(message.usage.reasoning_tokens, Some(1));
        let request = (&mut mock.request).await.unwrap();
        assert!(request.starts_with("POST /v1/chat/completions "));
        assert!(request.contains("authorization: Bearer fixture-secret"));
        let body: Value = serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(body["stream"], true);
        assert_eq!(body["stream_options"]["include_usage"], true);
        assert_eq!(body["messages"][0]["role"], "system");
    }
}
#[tokio::test]
async fn finish_reason_without_done_is_truncated_and_retains_closed_content() {
    let body = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"partial\"},\"finish_reason\":\"stop\"}]}\n\n";
    let mock = mock(200, "text/event-stream", body, 1).await;
    let (client, model) = setup(&mock.url, ApiKind::OpenAiChat);
    let CompleteError::Stream(error) = client
        .complete(
            &model,
            input(),
            RequestOptions::default(),
            RequestControl::default(),
        )
        .await
        .unwrap_err()
    else {
        panic!()
    };
    assert_eq!(error.kind(), K::Truncated);
    assert!(
        matches!(&error.partial().blocks[0].content, PartialBlockContent::Closed(AssistantContent::Text(t)) if t == "partial")
    );
}
#[tokio::test]
async fn http_and_sse_errors_are_bounded_and_keep_request_identity() {
    for (status, content_type, body, kind) in [
        (
            401,
            "application/json",
            "sensitive response".repeat(1000),
            K::Http,
        ),
        (200, "application/json", "{}".into(), K::Sse),
        (
            200,
            "text/event-stream",
            "data: {broken\n\n".into(),
            K::InvalidJson,
        ),
        (
            200,
            "text/event-stream",
            "data: {\"error\":{\"message\":\"failure\"}}\n\n".into(),
            K::Provider,
        ),
        (
            413,
            "application/json",
            "{\"error\":{\"message\":\"payload too large\"}}".into(),
            K::ContextOverflow,
        ),
        (
            400,
            "application/json",
            "{\"error\":{\"type\":\"invalid_request_error\",\"code\":\"context_length_exceeded\",\"message\":\"This model's maximum context length is 128000 tokens.\"}}".into(),
            K::ContextOverflow,
        ),
        (
            200,
            "text/event-stream",
            "data: {\"error\":{\"type\":\"invalid_request_error\",\"message\":\"prompt is too long: 205000 tokens > 200000 maximum\"}}\n\n".into(),
            K::ContextOverflow,
        ),
        (
            200,
            "text/event-stream",
            "data: [DONE]\n\n".into(),
            K::Protocol,
        ),
    ] {
        let mock = mock(status, content_type, &body, 11).await;
        let (client, model) = setup(&mock.url, ApiKind::OpenAiChat);
        let CompleteError::Stream(error) = client
            .complete(
                &model,
                input(),
                RequestOptions::default(),
                RequestControl::default(),
            )
            .await
            .unwrap_err()
        else {
            panic!()
        };
        assert_eq!(error.kind(), kind);
        assert_eq!(error.request_id(), Some("fixture-request"));
        assert!(!error.to_string().contains("sensitive"));
        assert!(!error.to_string().contains("fixture-secret"));
        if status == 401 {
            assert_eq!(error.status(), Some(401));
            assert!(error.diagnostic().unwrap().len() <= 4096);
        }
    }
}
#[tokio::test]
async fn hard_http_event_and_response_limits_fail_without_success() {
    for (event_limit, total_limit) in [(16, 4096), (4096, 16)] {
        let mock = mock(
            200,
            "text/event-stream",
            &format!("data: {}\n\n", "x".repeat(100)),
            1,
        )
        .await;
        let model = Model::new("test", "test", ApiKind::OpenAiChat);
        let client = Client::builder()
            .provider(ProviderOptions::new("test", &mock.url, Auth::None))
            .resource_limits(ResourceLimits {
                max_sse_event_bytes: event_limit,
                max_response_bytes: total_limit,
                ..Default::default()
            })
            .build()
            .unwrap();
        let CompleteError::Stream(error) = client
            .complete(
                &model,
                input(),
                RequestOptions::default(),
                RequestControl::default(),
            )
            .await
            .unwrap_err()
        else {
            panic!()
        };
        assert_eq!(error.kind(), K::ResourceLimit);
    }
}
fn anthropic_events() -> Vec<Value> {
    vec![
        json!({"type":"message_start","message":{"role":"assistant","content":[],"usage":{"input_tokens":3,"cache_read_input_tokens":2,"cache_creation_input_tokens":1,"output_tokens":0}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"thought"}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"signed"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"content_block_start","index":1,"content_block":{"type":"redacted_thinking","data":"opaque"}}),
        json!({"type":"content_block_stop","index":1}),
        json!({"type":"content_block_start","index":2,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":2,"delta":{"type":"text_delta","text":"你好"}}),
        json!({"type":"content_block_stop","index":2}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":4}}),
        json!({"type":"message_stop"}),
    ]
}
#[tokio::test]
async fn anthropic_thinking_signatures_redacted_blocks_and_usage_replay() {
    let mock = mock(200, "text/event-stream", &sse(&anthropic_events()), 1).await;
    let (client, model) = setup(&mock.url, ApiKind::AnthropicMessages);
    let message = client
        .complete(
            &model,
            input(),
            RequestOptions::default(),
            RequestControl::default(),
        )
        .await
        .unwrap();
    assert_eq!(message.text(), "你好");
    assert_eq!(message.usage.input_tokens, Some(6));
    assert_eq!(message.usage.output_tokens, Some(4));
    assert!(
        matches!(&message.content[0], AssistantContent::Thinking(t) if t.replay == Some(ReplayMetadata::AnthropicSignature("signed".into())))
    );
    assert_eq!(
        message.content[1],
        AssistantContent::RedactedThinking(ReplayMetadata::AnthropicRedacted("opaque".into()))
    );
    // Same canonical endpoint is required for replay, so build a second request on the same mock URL
    // using a scripted adapter to inspect the transformed view without another server request.
    let target = rpi_ai::transform::ResolvedModel {
        model: model.clone(),
        origin: message.origin.clone(),
    };
    let view =
        rpi_ai::transform::transform_messages(&[Message::Assistant(message.clone())], &target)
            .unwrap();
    assert_eq!(view.messages, [Message::Assistant(message)]);
    assert_eq!(view.report.thinking_retained_count, 2);
    assert_eq!(view.report.thinking_stripped_count, 0);
}

#[tokio::test]
async fn anthropic_omitted_cache_usage_fields_still_report_input_tokens() {
    let events = vec![
        json!({"type":"message_start","message":{"role":"assistant","content":[],"usage":{"input_tokens":42,"output_tokens":0}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":"ok"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":8}}),
        json!({"type":"message_stop"}),
    ];
    let mock = mock(200, "text/event-stream", &sse(&events), 64).await;
    let (client, model) = setup(&mock.url, ApiKind::AnthropicMessages);
    let message = client
        .complete(
            &model,
            input(),
            RequestOptions::default(),
            RequestControl::default(),
        )
        .await
        .unwrap();
    assert_eq!(message.usage.input_tokens, Some(42));
    assert_eq!(message.usage.output_tokens, Some(8));
    assert_eq!(message.usage.cache_read_tokens, None);
    assert_eq!(message.usage.cache_write_tokens, None);
    assert_eq!(message.usage.total_tokens(), Some(50));
}
#[tokio::test]
async fn anthropic_empty_tool_arguments_and_fragmented_arguments() {
    for arguments in [None, Some("{\"value\":1}"), Some("[1]")] {
        let mut events = vec![
            anthropic_events()[0].clone(),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"call_1","name":"echo","input":{}}}),
        ];
        if let Some(arguments) = arguments {
            for fragment in arguments.as_bytes().chunks(2) {
                events.push(json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":std::str::from_utf8(fragment).unwrap()}}));
            }
        }
        events.extend([json!({"type":"content_block_stop","index":0}), json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":3}}), json!({"type":"message_stop"})]);
        let mock = mock(200, "text/event-stream", &sse(&events), 3).await;
        let (client, model) = setup(&mock.url, ApiKind::AnthropicMessages);
        let result = client
            .complete(
                &model,
                input(),
                RequestOptions::default(),
                RequestControl::default(),
            )
            .await;
        if arguments == Some("[1]") {
            let CompleteError::Stream(error) = result.unwrap_err() else {
                panic!()
            };
            assert_eq!(error.kind(), K::InvalidJson);
        } else {
            let message = result.unwrap();
            assert_eq!(message.stop_reason, StopReason::ToolUse);
            let AssistantContent::ToolCall(t) = &message.content[0] else {
                panic!()
            };
            assert_eq!(t.arguments.len(), usize::from(arguments.is_some()));
        }
    }
}
#[tokio::test]
async fn anthropic_rejects_unclosed_blocks_missing_reason_and_bad_lifecycles() {
    let source = anthropic_events();
    let cases = vec![
        vec![
            source[0].clone(),
            source[1].clone(),
            json!({"type":"message_stop"}),
        ],
        vec![source[0].clone(), json!({"type":"message_stop"})],
        vec![source[0].clone(), source[0].clone()],
        vec![source[0].clone(), source[2].clone()],
        vec![
            source[0].clone(),
            source[1].clone(),
            source[4].clone(),
            source[2].clone(),
        ],
        source[..source.len() - 1].to_vec(),
    ];
    for events in cases {
        let mock = mock(200, "text/event-stream", &sse(&events), 7).await;
        let (client, model) = setup(&mock.url, ApiKind::AnthropicMessages);
        assert!(
            client
                .complete(
                    &model,
                    input(),
                    RequestOptions::default(),
                    RequestControl::default()
                )
                .await
                .is_err()
        );
    }
}
#[tokio::test]
async fn typed_compatibility_controls_payload_without_endpoint_name_inference() {
    let mut mock = mock(200, "text/event-stream", "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n", 3).await;
    let (client, mut model) = setup(&mock.url, ApiKind::OpenAiChat);
    model.compatibility = Compatibility::OpenAiChat(OpenAiChatCompatibility {
        stream_usage: StreamUsageMode::Omit,
        max_tokens_field: MaxTokensField::MaxCompletionTokens,
        system_role: SystemRole::Developer,
    });
    client
        .complete(
            &model,
            input(),
            RequestOptions {
                max_tokens: Some(32),
                ..Default::default()
            },
            RequestControl::default(),
        )
        .await
        .unwrap();
    let request = (&mut mock.request).await.unwrap();
    let body: Value = serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert!(body.get("stream_options").is_none());
    assert!(body.get("max_tokens").is_none());
    assert_eq!(body["max_completion_tokens"], 32);
    assert_eq!(body["messages"][0]["role"], "developer");
}
#[tokio::test]
async fn openai_reasoning_content_streams_thinking_blocks_and_usage() {
    let sse_body = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"reasoning_content\":\"first \"},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"second\"},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"final answer\"},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":9,\"completion_tokens_details\":{\"reasoning_tokens\":6}}}\n\n",
        "data: [DONE]\n\n",
    );
    let mut mock = mock(200, "text/event-stream; charset=utf-8", sse_body, 13).await;
    let (client, mut model) = setup(&mock.url, ApiKind::OpenAiChat);
    model.capabilities.reasoning = true;
    let mut stream = client
        .stream(
            &model,
            input(),
            RequestOptions {
                reasoning: Some(ReasoningLevel::Medium),
                ..Default::default()
            },
            RequestControl::default(),
        )
        .unwrap();
    let mut observed = Vec::new();
    while let Some(event) = stream.next().await {
        observed.push(event.unwrap());
    }
    let message = stream.finish().await.unwrap();
    assert!(observed.iter().any(|e| matches!(
        e,
        StreamEvent::BlockStart {
            index: 0,
            kind: BlockKind::Thinking
        }
    )));
    assert!(observed.iter().any(|e| matches!(
        e,
        StreamEvent::BlockDelta {
            index: 0,
            delta: ContentDelta::Thinking(text)
        } if text == "first "
    )));
    assert!(observed.iter().any(|e| matches!(
        e,
        StreamEvent::BlockEnd {
            index: 0,
            block: AssistantContent::Thinking(thinking)
        } if thinking.text == "first second" && thinking.replay.is_none()
    )));
    assert_eq!(message.content.len(), 2);
    assert_eq!(
        message.content[0],
        AssistantContent::Thinking(ThinkingContent {
            text: "first second".into(),
            replay: None,
        })
    );
    assert_eq!(
        message.content[1],
        AssistantContent::Text("final answer".into())
    );
    assert_eq!(message.usage.reasoning_tokens, Some(6));
    assert_eq!(message.usage.total_tokens(), Some(21));
    let request = (&mut mock.request).await.unwrap();
    let body: Value = serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(body["reasoning_effort"], "medium");
}
#[tokio::test]
async fn anthropic_reasoning_maps_thinking_budget_and_rejects_invalid_constraints() {
    for (level, expected_budget) in [
        (ReasoningLevel::Low, 1_024),
        (ReasoningLevel::Medium, 4_096),
        (ReasoningLevel::High, 16_384),
    ] {
        let mut mock = mock(200, "text/event-stream", &sse(&anthropic_events()), 17).await;
        let (client, mut model) = setup(&mock.url, ApiKind::AnthropicMessages);
        model.capabilities.reasoning = true;
        model.max_output_tokens = Some(expected_budget + 2_048);
        let message = client
            .complete(
                &model,
                input(),
                RequestOptions {
                    reasoning: Some(level),
                    temperature: Some(1.0),
                    ..Default::default()
                },
                RequestControl::default(),
            )
            .await
            .unwrap();
        assert_eq!(message.text(), "你好");
        let request = (&mut mock.request).await.unwrap();
        let body: Value = serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(
            body["thinking"],
            json!({"type": "enabled", "budget_tokens": expected_budget})
        );
        assert_eq!(body["max_tokens"], expected_budget + 2_048);
    }

    let (client, mut model) = setup("http://127.0.0.1:1/v1", ApiKind::AnthropicMessages);
    model.max_output_tokens = Some(32_768);
    // Model without reasoning capability is rejected synchronously as Unsupported.
    assert!(matches!(
        client.stream(
            &model,
            input(),
            RequestOptions {
                reasoning: Some(ReasoningLevel::Low),
                ..Default::default()
            },
            RequestControl::default(),
        ),
        Err(RequestError::Unsupported(_))
    ));

    model.capabilities.reasoning = true;
    // max_tokens <= budget_tokens is rejected as Invalid.
    assert!(matches!(
        client.stream(
            &model,
            input(),
            RequestOptions {
                max_tokens: Some(1_024),
                reasoning: Some(ReasoningLevel::Low),
                ..Default::default()
            },
            RequestControl::default(),
        ),
        Err(RequestError::Invalid(_))
    ));
    // temperature != 1.0 is rejected as Invalid when Anthropic thinking is enabled.
    assert!(matches!(
        client.stream(
            &model,
            input(),
            RequestOptions {
                max_tokens: Some(4_096),
                reasoning: Some(ReasoningLevel::Low),
                temperature: Some(0.5),
                ..Default::default()
            },
            RequestControl::default(),
        ),
        Err(RequestError::Invalid(_))
    ));
}
