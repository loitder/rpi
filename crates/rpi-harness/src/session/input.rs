use crate::SessionError;
use rpi_agent::AgentMessage;
use rpi_ai::{Message, UserContent, UserMessage};
use rpi_protocol::PromptInput;
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InputEnvelope {
    input_id: u64,
    text: String,
}

pub(crate) fn input_message(input_id: u64, input: PromptInput) -> AgentMessage {
    AgentMessage::Custom {
        kind: "rpi.input".into(),
        data: serde_json::json!({"input_id":input_id,"text":input.text}),
    }
}

pub(crate) fn decode_input(
    message: AgentMessage,
) -> Result<(AgentMessage, Option<u64>), SessionError> {
    match message {
        AgentMessage::Custom { kind, data } if kind == "rpi.input" => {
            let envelope: InputEnvelope = serde_json::from_value(data).map_err(|error| {
                SessionError::Invalid(format!("invalid input envelope: {error}"))
            })?;
            Ok((
                Message::User(UserMessage {
                    content: vec![UserContent::Text(envelope.text)],
                })
                .into(),
                Some(envelope.input_id),
            ))
        }
        message => Ok((message, None)),
    }
}

/// Removes the internal correlation transport from every external view.
pub(crate) fn plain_message(message: AgentMessage) -> AgentMessage {
    decode_input(message).map_or_else(
        |error| AgentMessage::Custom {
            kind: "rpi.invalid_input".into(),
            data: serde_json::json!({"error":error.to_string()}),
        },
        |(message, _)| message,
    )
}

pub(crate) fn plain_messages(messages: Vec<AgentMessage>) -> Vec<AgentMessage> {
    messages.into_iter().map(plain_message).collect()
}
