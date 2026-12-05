//! A deterministic two-request agent/tool loop with no network access.
use rpi_agent::{
    Agent, AgentContext, AgentLoopConfig, AgentTool, AgentToolResult, BoxFuture, CancellationToken,
    ToolContext, ToolError,
};
use rpi_ai::{
    ApiKind, Auth, BlockKind, Client, ContentDelta, Message, Model, ProviderConfig, StopReason,
    Tool, ToolCall, UserContent, UserMessage,
    api::scripted::{ScriptStep, ScriptedAdapter},
    stream::AdapterEvent,
};
use serde_json::json;
use std::sync::Arc;

#[derive(Debug)]
struct Echo(Tool);
impl AgentTool for Echo {
    fn declaration(&self) -> &Tool {
        &self.0
    }
    fn execute(
        &self,
        call: ToolCall,
        cx: ToolContext,
    ) -> BoxFuture<'_, Result<AgentToolResult, ToolError>> {
        Box::pin(async move {
            cx.on_update.send(json!({"status":"echoing"})).await?;
            let text = call.arguments["text"]
                .as_str()
                .ok_or_else(|| ToolError::new("text must be a string"))?;
            Ok(AgentToolResult::text(text))
        })
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let first = vec![
        AdapterEvent::BlockStart {
            index: 0,
            kind: BlockKind::ToolCall,
        },
        AdapterEvent::BlockDelta {
            index: 0,
            delta: ContentDelta::ToolCall {
                id: "echo_1".into(),
                name: "echo".into(),
                arguments: json!({"text":"hello"}).to_string(),
            },
        },
        AdapterEvent::BlockEnd {
            index: 0,
            replay: None,
        },
        AdapterEvent::Done {
            reason: StopReason::ToolUse,
        },
    ];
    let second = vec![
        AdapterEvent::BlockStart {
            index: 0,
            kind: BlockKind::Text,
        },
        AdapterEvent::BlockDelta {
            index: 0,
            delta: ContentDelta::Text("tool returned: hello".into()),
        },
        AdapterEvent::BlockEnd {
            index: 0,
            replay: None,
        },
        AdapterEvent::Done {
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
        .provider(ProviderConfig::new(
            "offline",
            "http://localhost/v1",
            Auth::None,
        ))
        .model(model.clone())
        .adapter(adapter)
        .build()?;
    let context = AgentContext::new().with_tools(vec![Arc::new(Echo(Tool {
        name: "echo".into(), description: "Return the supplied text".into(),
        parameters: json!({"type":"object","properties":{"text":{"type":"string"}},"required":["text"],"additionalProperties":false}),
    }))])?;
    let mut agent = Agent::new(AgentLoopConfig::new(client, model)).with_context(context)?;
    let result = agent
        .prompt(
            vec![
                Message::User(UserMessage {
                    content: vec![UserContent::Text("echo hello".into())],
                })
                .into(),
            ],
            CancellationToken::new(),
        )
        .await?;
    for message in result.new_messages {
        if let rpi_agent::AgentMessage::Model(Message::Assistant(assistant)) = message
            && !assistant.text().is_empty()
        {
            println!("{}", assistant.text());
        }
    }
    Ok(())
}
