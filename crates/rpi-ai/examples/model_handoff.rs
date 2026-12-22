//! Deterministic handoff removes source-only thinking and preserves tool links.
use rpi_ai::{
    message::{MessageOrigin, ReplayMetadata, ThinkingContent},
    transform::{ResolvedModel, transform_messages},
    usage::Usage,
    *,
};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let source = MessageOrigin {
        provider: "source".into(),
        api: ApiKind::AnthropicMessages,
        model: "first".into(),
        endpoint: "https://source.example/v1".into(),
    };
    let history = vec![
        Message::Assistant(AssistantMessage {
            origin: source,
            content: vec![
                AssistantContent::Thinking(ThinkingContent {
                    text: "source thinking".into(),
                    replay: Some(ReplayMetadata::AnthropicSignature(
                        "opaque signature".into(),
                    )),
                }),
                AssistantContent::Text("visible".into()),
                AssistantContent::ToolCall(ToolCall {
                    id: "source:id".into(),
                    name: "echo".into(),
                    arguments: Default::default(),
                }),
            ],
            usage: Usage::default(),
            stop_reason: StopReason::ToolUse,
        }),
        Message::ToolResult(ToolResultMessage {
            tool_call_id: "source:id".into(),
            content: "result".into(),
            is_error: false,
        }),
    ];
    let mut model = Model::new("target", "second", ApiKind::OpenAiChat);
    model.capabilities.tool_calling = true;
    let target = ResolvedModel {
        origin: MessageOrigin {
            provider: "target".into(),
            api: model.api,
            model: "second".into(),
            endpoint: "https://target.example/v1".into(),
        },
        model,
    };
    let view = transform_messages(&history, &target)?;
    let second = transform_messages(&view.messages, &target)?;
    assert_eq!(view.messages, second.messages);
    assert_eq!(second.report.remapped_call_ids, 0);
    assert_eq!(second.report.thinking_stripped_count, 0);
    println!("{}", serde_json::to_string_pretty(&view.messages)?);
    Ok(())
}
