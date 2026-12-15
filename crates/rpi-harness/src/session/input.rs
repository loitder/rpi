use crate::SessionError;
use rpi_agent::AgentMessage;
use rpi_ai::{Message, UserContent, UserMessage};
use rpi_protocol::{ContentPart, Input, InputDelivery};
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InputEnvelope {
    input_id: u64,
    delivery: InputDelivery,
    input: Input,
}

/// Validates a protocol [`Input`] and maps supported content parts to `rpi-ai` [`UserContent`].
///
/// # Errors
/// Returns [`SessionError::BlankInput`] if empty/whitespace-only, or [`SessionError::InvalidInput`]
/// for unsupported content part types (such as `file` or `custom` or URI-only images).
pub(crate) fn validate_and_convert_input(input: &Input) -> Result<Vec<UserContent>, SessionError> {
    if input.is_blank() {
        return Err(SessionError::BlankInput);
    }
    let mut converted = Vec::with_capacity(input.parts().len());
    for part in input.parts() {
        match part {
            ContentPart::Text { text } => {
                converted.push(UserContent::Text(text.clone()));
            }
            ContentPart::Image {
                uri,
                data,
                media_type,
            } => {
                if media_type.trim().is_empty() {
                    return Err(SessionError::InvalidInput(
                        "image content part requires a non-empty mediaType".into(),
                    ));
                }
                match data {
                    Some(encoded) if !encoded.is_empty() => {
                        converted.push(UserContent::Image {
                            mime_type: media_type.clone(),
                            data: encoded.clone(),
                        });
                    }
                    _ => {
                        let detail = if uri.is_some() {
                            "image content parts with URI references are not yet supported; supply inline base64 `data`"
                        } else {
                            "image content part requires non-empty inline base64 `data`"
                        };
                        return Err(SessionError::InvalidInput(detail.into()));
                    }
                }
            }
            ContentPart::File { .. } => {
                return Err(SessionError::InvalidInput(
                    "file content parts are not supported as direct model input".into(),
                ));
            }
            ContentPart::Custom { kind, .. } => {
                return Err(SessionError::InvalidInput(format!(
                    "custom content part `{kind}` is not supported as direct model input"
                )));
            }
            _ => {
                return Err(SessionError::InvalidInput(
                    "unsupported content part type".into(),
                ));
            }
        }
    }
    Ok(converted)
}

pub(crate) fn user_content_to_parts(content: &[UserContent]) -> Vec<ContentPart> {
    content
        .iter()
        .map(|part| match part {
            UserContent::Text(text) => ContentPart::Text { text: text.clone() },
            UserContent::Image { mime_type, data } => ContentPart::Image {
                uri: None,
                data: Some(data.clone()),
                media_type: mime_type.clone(),
            },
        })
        .collect()
}

pub(crate) fn input_message(input_id: u64, delivery: InputDelivery, input: Input) -> AgentMessage {
    AgentMessage::Custom {
        kind: "rpi.input".into(),
        data: serde_json::to_value(InputEnvelope {
            input_id,
            delivery,
            input,
        })
        .expect("input envelope serialization cannot fail"),
    }
}

pub(crate) fn decode_input(
    message: AgentMessage,
) -> Result<(AgentMessage, Option<u64>, Option<InputDelivery>), SessionError> {
    match message {
        AgentMessage::Custom { kind, data } if kind == "rpi.input" => {
            let envelope: InputEnvelope = serde_json::from_value(data).map_err(|error| {
                SessionError::InvalidInput(format!("invalid input envelope: {error}"))
            })?;
            let content = validate_and_convert_input(&envelope.input)?;
            Ok((
                Message::User(UserMessage { content }).into(),
                Some(envelope.input_id),
                Some(envelope.delivery),
            ))
        }
        message => Ok((message, None, None)),
    }
}

/// Removes the internal correlation transport from every external view.
pub(crate) fn plain_message(message: AgentMessage) -> AgentMessage {
    decode_input(message).map_or_else(
        |error| AgentMessage::Custom {
            kind: "rpi.invalid_input".into(),
            data: serde_json::json!({"error": error.to_string()}),
        },
        |(message, _, _)| message,
    )
}

pub(crate) fn plain_messages(messages: Vec<AgentMessage>) -> Vec<AgentMessage> {
    messages.into_iter().map(plain_message).collect()
}
