use rpi_agent::{
    AgentEvent, AgentMessage, AgentOptions, AgentState, AgentToolResult, BoxFuture, DynamicTool,
    EventSink, RegisteredTool, SubscriberError, ToolContext, ToolError, ToolExecutionMode,
};
use rpi_ai::{
    ApiKind, Auth, BlockKind, Client, ContentDelta, Message, Model, ProviderOptions, StopReason,
    Tool, ToolCall, UserContent, UserMessage,
    api::scripted::{ScriptStep, ScriptedAdapter},
    stream::AdapterEvent,
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

pub fn user(text: &str) -> AgentMessage {
    Message::User(UserMessage {
        content: vec![UserContent::Text(text.into())],
    })
    .into()
}
pub fn text(text: &str) -> Vec<ScriptStep> {
    vec![
        AdapterEvent::BlockStart {
            index: 0,
            kind: BlockKind::Text,
        },
        AdapterEvent::BlockDelta {
            index: 0,
            delta: ContentDelta::Text(text.into()),
        },
        AdapterEvent::BlockEnd {
            index: 0,
            replay: None,
        },
        AdapterEvent::Done {
            reason: StopReason::Stop,
        },
    ]
    .into_iter()
    .map(ScriptStep::Event)
    .collect()
}
pub fn calls(calls: &[(&str, &str, Value)], reason: StopReason) -> Vec<ScriptStep> {
    let mut events = Vec::new();
    for (index, (id, name, args)) in calls.iter().enumerate() {
        events.extend([
            AdapterEvent::BlockStart {
                index,
                kind: BlockKind::ToolCall,
            },
            AdapterEvent::BlockDelta {
                index,
                delta: ContentDelta::ToolCall {
                    id: (*id).into(),
                    name: (*name).into(),
                    arguments: args.to_string(),
                },
            },
            AdapterEvent::BlockEnd {
                index,
                replay: None,
            },
        ]);
    }
    events.push(AdapterEvent::Done { reason });
    events.into_iter().map(ScriptStep::Event).collect()
}
pub fn setup(scripts: Vec<Vec<ScriptStep>>) -> (AgentOptions, ScriptedAdapter) {
    let adapter = ScriptedAdapter::new(ApiKind::OpenAiChat, scripts);
    let mut model = Model::new("offline", "test", ApiKind::OpenAiChat);
    model.capabilities.tool_calling = true;
    let client = Client::builder()
        .provider(ProviderOptions::new(
            "offline",
            "http://localhost/v1",
            Auth::None,
        ))
        .model(model.clone())
        .adapter(adapter.clone())
        .build()
        .unwrap();
    (AgentOptions::new(client, model), adapter)
}
type Execute = dyn Fn(ToolCall, ToolContext) -> BoxFuture<'static, Result<AgentToolResult, ToolError>>
    + Send
    + Sync;
pub struct TestTool {
    pub declaration: Tool,
    pub mode: Option<ToolExecutionMode>,
    run: Arc<Execute>,
}
impl std::fmt::Debug for TestTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestTool")
            .field("declaration", &self.declaration)
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}
impl From<TestTool> for RegisteredTool {
    fn from(tool: TestTool) -> Self {
        let mut dynamic = DynamicTool::new(tool.declaration, move |call, context| {
            (tool.run)(call, context)
        });
        if let Some(mode) = tool.mode {
            dynamic = dynamic.with_execution_mode(mode);
        }
        dynamic.into()
    }
}
pub fn tool(
    name: &str,
    run: impl Fn(ToolCall, ToolContext) -> BoxFuture<'static, Result<AgentToolResult, ToolError>>
    + Send
    + Sync
    + 'static,
) -> TestTool {
    TestTool {
        declaration: Tool {
            name: name.into(),
            description: "test tool".into(),
            parameters: json!({"type":"object","properties":{"text":{"type":"string"}},"required":["text"],"additionalProperties":false}),
        },
        mode: None,
        run: Arc::new(run),
    }
}
pub fn echo() -> RegisteredTool {
    RegisteredTool::from(tool("echo", |call, _| {
        Box::pin(async move {
            Ok(AgentToolResult::text(
                call.arguments["text"].as_str().unwrap(),
            ))
        })
    }))
}
#[derive(Debug, Default)]
pub struct Recorder(pub Mutex<Vec<(AgentEvent, AgentState)>>);
impl EventSink for Recorder {
    fn on_event<'a>(
        &'a self,
        event: &'a AgentEvent,
        state: &'a AgentState,
    ) -> BoxFuture<'a, Result<(), SubscriberError>> {
        Box::pin(async move {
            self.0.lock().unwrap().push((event.clone(), state.clone()));
            Ok(())
        })
    }
}
pub fn tool_results(messages: &[AgentMessage]) -> Vec<&rpi_ai::ToolResultMessage> {
    messages
        .iter()
        .filter_map(|m| match m {
            AgentMessage::Model(Message::ToolResult(result)) => Some(result),
            _ => None,
        })
        .collect()
}
pub fn user_texts(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .filter_map(|m| match m {
            Message::User(u) => Some(
                u.content
                    .iter()
                    .filter_map(|c| match c {
                        UserContent::Text(t) => Some(t.as_str()),
                        _ => None,
                    })
                    .collect(),
            ),
            _ => None,
        })
        .collect()
}

#[derive(Default)]
pub struct Observers(pub Vec<Arc<dyn EventSink>>);
impl EventSink for Observers {
    fn on_event<'a>(
        &'a self,
        event: &'a AgentEvent,
        state: &'a AgentState,
    ) -> BoxFuture<'a, Result<(), SubscriberError>> {
        Box::pin(async move {
            for observer in &self.0 {
                observer.on_event(event, state).await?;
            }
            Ok(())
        })
    }
}
