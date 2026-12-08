//! Offline two-request tool loop: the application alone executes the tool.
use rpi_ai::{
    api::scripted::{ScriptStep, ScriptedAdapter},
    stream::AdapterEvent as E,
    *,
};
use serde_json::json;
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let first = vec![
        E::BlockStart {
            index: 0,
            kind: BlockKind::ToolCall,
        },
        E::BlockDelta {
            index: 0,
            delta: ContentDelta::ToolCall {
                id: "call_1".into(),
                name: "echo".into(),
                arguments: "{\"text\":\"hello\"}".into(),
            },
        },
        E::BlockEnd {
            index: 0,
            replay: None,
        },
        E::Done {
            reason: StopReason::ToolUse,
        },
    ];
    let second = vec![
        E::BlockStart {
            index: 0,
            kind: BlockKind::Text,
        },
        E::BlockDelta {
            index: 0,
            delta: ContentDelta::Text("tool returned: hello".into()),
        },
        E::BlockEnd {
            index: 0,
            replay: None,
        },
        E::Done {
            reason: StopReason::Stop,
        },
    ];
    let adapter = ScriptedAdapter::new(
        ApiKind::OpenAiChat,
        vec![first, second]
            .into_iter()
            .map(|events| events.into_iter().map(ScriptStep::Event).collect())
            .collect(),
    );
    let mut model = Model::new("offline", "scripted", ApiKind::OpenAiChat);
    model.capabilities.tool_calling = true;
    let client = Client::builder()
        .provider(ProviderOptions::new(
            "offline",
            "http://localhost/v1",
            Auth::None,
        ))
        .model(model.clone())
        .adapter(adapter.clone())
        .build()?;
    let mut context = Context {
        messages: vec![Message::User(UserMessage {
            content: vec![UserContent::Text("echo hello".into())],
        })],
        tools: vec![Tool {
            name: "echo".into(),
            description: "Return supplied text".into(),
            parameters: json!({"type":"object","properties":{"text":{"type":"string"}},"required":["text"]}),
        }],
        ..Default::default()
    };
    let first = client
        .complete(
            &model,
            context.clone(),
            RequestOptions::default(),
            RequestControl::default(),
        )
        .await?;
    if first.stop_reason != StopReason::ToolUse {
        return Err("expected tool use".into());
    }
    let Some(AssistantContent::ToolCall(call)) = first.content.first() else {
        return Err("expected a complete tool call".into());
    };
    // Application-owned validation and execution; raw fragments are never executed.
    if call.name != "echo" {
        return Err("unknown tool".into());
    }
    let text = call
        .arguments
        .get("text")
        .and_then(serde_json::Value::as_str)
        .ok_or("text must be a string")?;
    let result = ToolResultMessage {
        tool_call_id: call.id.clone(),
        content: text.into(),
        is_error: false,
    };
    context
        .messages
        .extend([Message::Assistant(first), Message::ToolResult(result)]);
    let second = client
        .complete(
            &model,
            context,
            RequestOptions::default(),
            RequestControl::default(),
        )
        .await?;
    println!("{}", second.text());
    assert_eq!(adapter.calls(), 2);
    Ok(())
}
