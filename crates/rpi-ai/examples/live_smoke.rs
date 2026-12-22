//! Explicit online acceptance check: streamed text and an application-owned tool round trip.
mod common;

use rpi_ai::{
    AssistantContent, ContentDelta, Context, Message, ModelCapabilities, RequestControl,
    RequestOptions, StopReason, StreamEvent, SystemBlock, Tool, ToolChoice, ToolResultMessage,
    UserContent, UserMessage,
};
use serde_json::json;
use std::{
    io::Write,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn control() -> RequestControl {
    RequestControl {
        timeout: Some(Duration::from_secs(90)),
        ..Default::default()
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (client, model) = common::configured_client(ModelCapabilities {
        tool_calling: true,
        ..Default::default()
    })?;
    let options = RequestOptions {
        max_tokens: model.max_output_tokens,
        ..Default::default()
    };
    let started = Instant::now();
    let mut stream = client.stream(&model, common::input(), options.clone(), control())?;
    let mut text = String::new();
    let mut text_deltas = 0;
    let mut first_text = None;
    let mut done = false;
    while let Some(event) = stream.next().await {
        match event? {
            StreamEvent::BlockDelta {
                delta: ContentDelta::Text(delta),
                ..
            } if !delta.is_empty() => {
                first_text.get_or_insert_with(|| started.elapsed());
                text_deltas += 1;
                text.push_str(&delta);
                print!("{delta}");
                std::io::stdout().flush()?;
            }
            StreamEvent::Done { reason } => {
                if done || reason != StopReason::Stop {
                    return Err("text stream must finish exactly once with Stop".into());
                }
                done = true;
            }
            _ => {}
        }
    }
    let response = stream.finish().await?;
    if !done || text.trim().is_empty() || response.text() != text {
        return Err("streamed text and complete response must match and be nonempty".into());
    }
    println!(
        "\nPASS stream: deltas={text_deltas}, first_text={first_text:?}, elapsed={:?}, stop={:?}, usage={:?}",
        started.elapsed(),
        response.stop_reason,
        response.usage
    );

    let mut context = Context {
        system: vec![SystemBlock::new(
            "Call echo once with text rpi-ai. After receiving its result, reply with exactly the complete tool result, without quotes or explanation.",
        )],
        messages: vec![Message::User(UserMessage {
            content: vec![UserContent::Text("Run the echo check now.".into())],
        })],
        tools: vec![Tool {
            name: "echo".into(),
            description: "Echo the supplied text with a runtime-generated receipt.".into(),
            parameters: json!({
                "type": "object",
                "properties": {"text": {"type": "string"}},
                "required": ["text"],
                "additionalProperties": false
            }),
        }],
        ..Default::default()
    };
    let started = Instant::now();
    let first = client
        .complete(
            &model,
            context.clone(),
            RequestOptions {
                tool_choice: Some(ToolChoice::Named("echo".into())),
                ..options.clone()
            },
            control(),
        )
        .await?;
    if first.stop_reason != StopReason::ToolUse {
        return Err("expected ToolUse before executing the tool".into());
    }
    let calls: Vec<_> = first
        .content
        .iter()
        .filter_map(|block| match block {
            AssistantContent::ToolCall(call) => Some(call),
            _ => None,
        })
        .collect();
    let [call] = calls.as_slice() else {
        return Err("expected exactly one tool invocation".into());
    };
    if call.name != "echo"
        || call.arguments.len() != 1
        || call.arguments.get("text").and_then(|v| v.as_str()) != Some("rpi-ai")
    {
        return Err("unexpected tool name or arguments".into());
    }
    // Create the receipt only after validation, so the model must read the tool result.
    let receipt = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let expected = format!("rpi-ai:{receipt}");
    let result = ToolResultMessage {
        tool_call_id: call.id.clone(),
        content: expected.clone(),
        is_error: false,
    };
    println!(
        "PASS tool call: name={}, arguments={:?}, elapsed={:?}, stop={:?}, usage={:?}",
        call.name,
        call.arguments,
        started.elapsed(),
        first.stop_reason,
        first.usage
    );
    context
        .messages
        .extend([Message::Assistant(first), Message::ToolResult(result)]);
    let started = Instant::now();
    let second = client
        .complete(
            &model,
            context,
            RequestOptions {
                tool_choice: Some(ToolChoice::None),
                ..options
            },
            control(),
        )
        .await?;
    if second.stop_reason != StopReason::Stop || second.text().trim() != expected {
        return Err("final response must reproduce the runtime tool receipt exactly".into());
    }
    println!(
        "PASS tool result: text={}, elapsed={:?}, stop={:?}, usage={:?}",
        second.text(),
        started.elapsed(),
        second.stop_reason,
        second.usage
    );
    println!("PASS live smoke: streamed text and two-request tool round trip");
    Ok(())
}
