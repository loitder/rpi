//! A deterministic two-request agent/tool loop with no network access.
use rpi_agent::{
    Agent, AgentOptions, AgentToolResult, BoxFuture, ExecutionCommitError, ExecutionFact,
    ExecutionSink, RegisteredTool, Tool, ToolContext, ToolError,
};
use rpi_ai::{
    ApiKind, Auth, BlockKind, Client, ContentDelta, Message, Model, ProviderOptions, StopReason,
    api::scripted::{ScriptStep, ScriptedAdapter},
    stream::AdapterEvent,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

/// Demonstrates the awaited ownership interface without persisting data.
/// A durable host must synchronize its record before returning success here.
#[derive(Debug)]
struct ExecutionAudit;
impl ExecutionSink for ExecutionAudit {
    fn commit<'a>(
        &'a self,
        fact: ExecutionFact<'a>,
    ) -> BoxFuture<'a, Result<(), ExecutionCommitError>> {
        Box::pin(async move {
            eprintln!("accepted execution fact: {fact:?}");
            Ok(())
        })
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EchoParams {
    /// Text to return unchanged.
    text: String,
}
#[derive(Debug)]
struct Echo;
impl Tool for Echo {
    type Params = EchoParams;
    fn name(&self) -> &str {
        "echo"
    }
    fn description(&self) -> &str {
        "Return the supplied text"
    }
    fn execute(
        &self,
        params: EchoParams,
        cx: ToolContext,
    ) -> BoxFuture<'_, Result<AgentToolResult, ToolError>> {
        Box::pin(async move {
            cx.on_update.send(json!({"status":"echoing"})).await?;
            Ok(AgentToolResult::text(params.text))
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
        .provider(ProviderOptions::new(
            "offline",
            "http://localhost/v1",
            Auth::None,
        ))
        .model(model.clone())
        .adapter(adapter)
        .build()?;
    let mut agent = Agent::new(AgentOptions {
        tools: vec![RegisteredTool::new(Echo)],
        ..AgentOptions::new(client, model)
    })?;
    let result = agent
        .prompt("echo hello")
        .execution_sink(Arc::new(ExecutionAudit))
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
