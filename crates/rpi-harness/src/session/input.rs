//! Input validation, image externalization via `ArtifactStore`, and internal queue correlation.

use crate::SessionError;
use base64::Engine as _;
use rpi_agent::AgentMessage;
use rpi_ai::{Message, UserContent, UserMessage};
use rpi_protocol::{ContentPart, Input, InputDelivery};
use rpi_session::{ArtifactStore, StoredPart};
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InputEnvelope {
    input_id: String,
    delivery: InputDelivery,
    parts: Vec<StoredPart>,
    user_content: Vec<UserContent>,
}

/// Validates a protocol [`Input`], externalizes inline base64 images into `artifacts`, and returns
/// durable [`StoredPart`]s (never writing inline base64 into `events.jsonl`).
///
/// # Errors
/// Returns [`SessionError::BlankInput`] if empty/whitespace-only, [`SessionError::InvalidInput`]
/// for unsupported parts or invalid base64, or [`SessionError::Store`] on artifact storage error.
pub(crate) fn validate_and_store_input(
    input: &Input,
    artifacts: &ArtifactStore,
) -> Result<(Vec<StoredPart>, Vec<UserContent>), SessionError> {
    if input.is_blank() {
        return Err(SessionError::BlankInput);
    }
    let mut stored = Vec::with_capacity(input.parts().len());
    let mut user_content = Vec::with_capacity(input.parts().len());
    for part in input.parts() {
        match part {
            ContentPart::Text { text } => {
                stored.push(StoredPart::Text { text: text.clone() });
                user_content.push(UserContent::Text(text.clone()));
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
                        let raw = base64::engine::general_purpose::STANDARD
                            .decode(encoded.trim())
                            .map_err(|err| {
                                SessionError::InvalidInput(format!(
                                    "image content part contains invalid base64 data: {err}"
                                ))
                            })?;
                        let art = artifacts.write_image(media_type, &raw)?;
                        stored.push(StoredPart::Image {
                            artifact_id: art.id,
                            media_type: art.media_type.clone(),
                            bytes: art.bytes,
                        });
                        user_content.push(UserContent::Image {
                            mime_type: art.media_type,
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
    Ok((stored, user_content))
}

/// Converts persisted [`StoredPart`]s back into `rpi-ai` [`UserContent`] for model inference,
/// loading externalized images from `artifacts`.
///
/// # Errors
/// Returns [`SessionError::Store`] if a referenced image artifact cannot be read.
pub(crate) fn stored_parts_to_user_content(
    parts: &[StoredPart],
    artifacts: &ArtifactStore,
) -> Result<Vec<UserContent>, SessionError> {
    let mut out = Vec::with_capacity(parts.len());
    for part in parts {
        match part {
            StoredPart::Text { text } => out.push(UserContent::Text(text.clone())),
            StoredPart::Image {
                artifact_id,
                media_type,
                ..
            } => {
                let blob = artifacts.read_bytes(artifact_id)?;
                let encoded = base64::engine::general_purpose::STANDARD.encode(&blob.bytes);
                out.push(UserContent::Image {
                    mime_type: media_type.clone(),
                    data: encoded,
                });
            }
            StoredPart::File { path, .. } => {
                out.push(UserContent::Text(format!("[file: {path}]")));
            }
        }
    }
    Ok(out)
}

pub(crate) fn stored_parts_to_protocol_input(parts: &[StoredPart]) -> Input {
    let content = parts
        .iter()
        .map(|part| match part {
            StoredPart::Text { text } => ContentPart::Text { text: text.clone() },
            StoredPart::Image {
                artifact_id,
                media_type,
                ..
            } => ContentPart::Image {
                uri: Some(format!("artifact://{artifact_id}")),
                data: None,
                media_type: media_type.clone(),
            },
            StoredPart::File { path, media_type } => ContentPart::File {
                path: Some(path.clone()),
                uri: None,
                media_type: media_type.clone(),
                name: None,
            },
        })
        .collect();
    Input::new(content)
}

pub(crate) fn input_message(
    input_id: String,
    delivery: InputDelivery,
    parts: Vec<StoredPart>,
    user_content: Vec<UserContent>,
) -> AgentMessage {
    AgentMessage::Custom {
        kind: "rpi.input".into(),
        data: serde_json::to_value(InputEnvelope {
            input_id,
            delivery,
            parts,
            user_content,
        })
        .expect("input envelope serialization cannot fail"),
    }
}

pub(crate) struct DecodedInput {
    pub input_id: String,
    pub delivery: InputDelivery,
    pub parts: Vec<StoredPart>,
    pub user_content: Vec<UserContent>,
}

pub(crate) fn decode_input_envelope(
    message: AgentMessage,
) -> Result<Result<DecodedInput, AgentMessage>, SessionError> {
    match message {
        AgentMessage::Custom { kind, data } if kind == "rpi.input" => {
            let envelope: InputEnvelope = serde_json::from_value(data).map_err(|error| {
                SessionError::InvalidInput(format!("invalid input envelope: {error}"))
            })?;
            Ok(Ok(DecodedInput {
                input_id: envelope.input_id,
                delivery: envelope.delivery,
                parts: envelope.parts,
                user_content: envelope.user_content,
            }))
        }
        other => Ok(Err(other)),
    }
}

/// Removes the internal correlation transport from every external view.
pub(crate) fn plain_message(message: AgentMessage) -> AgentMessage {
    match decode_input_envelope(message) {
        Ok(Ok(decoded)) => Message::User(UserMessage {
            content: decoded.user_content,
        })
        .into(),
        Ok(Err(other)) => other,
        Err(error) => AgentMessage::Custom {
            kind: "rpi.invalid_input".into(),
            data: serde_json::json!({"error": error.to_string()}),
        },
    }
}

pub(crate) fn plain_messages(messages: Vec<AgentMessage>) -> Vec<AgentMessage> {
    messages.into_iter().map(plain_message).collect()
}
