//! Projection from `rpi-session` [`SessionState`] + [`ArtifactStore`] to `rpi-agent` model context.

use crate::{SessionError, session::input::stored_parts_to_user_content};
use rpi_agent::AgentMessage;
use rpi_ai::{
    ApiKind, AssistantContent, AssistantMessage, Message, StopReason, ToolCall, ToolResultMessage,
    UserContent, UserMessage,
    message::{MessageOrigin, ReplayMetadata, ThinkingContent},
};
use rpi_protocol::ItemId;
use rpi_session::{ArtifactStore, AssistantBlock, HistoryNode, NodeKind, SessionState};
use serde::{Deserialize, Serialize};

/// Converts an `rpi-ai` [`rpi_ai::Usage`] snapshot into a protocol [`rpi_protocol::Usage`].
#[must_use]
pub(crate) fn protocol_usage(usage: &rpi_ai::Usage) -> rpi_protocol::Usage {
    rpi_protocol::Usage {
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        cache_read_tokens: usage.cache_read_tokens,
        cache_write_tokens: usage.cache_write_tokens,
        reasoning_tokens: usage.reasoning_tokens,
        total_tokens: usage.total_tokens(),
    }
}

/// Converts [`ApiKind`] into its canonical string dialect stored in `ModelOrigin.api`.
#[must_use]
pub(crate) fn api_kind_to_str(api: ApiKind) -> &'static str {
    match api {
        ApiKind::OpenAiChat => "openai-chat",
        ApiKind::AnthropicMessages => "anthropic-messages",
    }
}

/// Parses a stored `ModelOrigin.api` string back into [`ApiKind`].
#[must_use]
fn parse_api_kind(raw: &str) -> ApiKind {
    match raw {
        "anthropic-messages" | "AnthropicMessages" => ApiKind::AnthropicMessages,
        _ => ApiKind::OpenAiChat,
    }
}

/// Effective active history with a source node ID for every projected `rpi-agent` message.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContextProjection {
    /// Effective loaded system instruction; reloaded when opening a session.
    #[serde(default)]
    pub system_prompt: Option<String>,
    /// Current executable tool declarations, without implementation or credentials.
    #[serde(default)]
    pub tools: Vec<rpi_ai::Tool>,
    /// Loaded ancestor instructions with their source paths and contents.
    #[serde(default)]
    pub instructions: Vec<crate::InstructionSource>,
    /// Messages to give the agent, in chronological ancestor order.
    pub messages: Vec<AgentMessage>,
    /// Original [`HistoryNode::id`] for each element of [`Self::messages`].
    pub sources: Vec<ItemId>,
    /// Active branch head node ID used to construct this projection.
    pub head: Option<ItemId>,
}

/// Compares two committed `AgentMessage` sequences for semantic equality, ignoring ephemeral
/// provider telemetry (`AssistantMessage::usage`) which lives on `StepCompleted` rather than
/// conversation tree nodes.
#[must_use]
pub(crate) fn same_committed_messages(left: &[AgentMessage], right: &[AgentMessage]) -> bool {
    left.len() == right.len()
        && left.iter().zip(right.iter()).all(|(a, b)| match (a, b) {
            (
                AgentMessage::Model(Message::Assistant(lhs)),
                AgentMessage::Model(Message::Assistant(rhs)),
            ) => {
                lhs.origin == rhs.origin
                    && lhs.content == rhs.content
                    && lhs.stop_reason == rhs.stop_reason
            }
            _ => a == b,
        })
}

/// Projects `state`'s effective active branch (post-compaction and post-pruning) into an
/// `rpi-agent` [`ContextProjection`].
///
/// # Errors
/// Returns [`SessionError`] if a referenced image artifact cannot be read back from `artifacts`.
pub(crate) fn project_state(
    state: &SessionState,
    artifacts: &ArtifactStore,
) -> Result<ContextProjection, SessionError> {
    let effective = state.effective_active_nodes();
    let prunes = state.effective_prunes();
    let mut messages = Vec::with_capacity(effective.len());
    let mut sources = Vec::with_capacity(effective.len());
    for node in effective {
        let message = node_to_agent_message(node, artifacts, prunes.get(&node.id).copied())?;
        messages.push(message);
        sources.push(node.id.clone());
    }
    Ok(ContextProjection {
        messages,
        sources,
        head: state.tree().head().cloned(),
        ..ContextProjection::default()
    })
}

fn node_to_agent_message(
    node: &HistoryNode,
    artifacts: &ArtifactStore,
    pruned: Option<&rpi_session::PruneTarget>,
) -> Result<AgentMessage, SessionError> {
    match &node.kind {
        NodeKind::User(user) => {
            let content = stored_parts_to_user_content(&user.parts, artifacts)?;
            Ok(Message::User(UserMessage { content }).into())
        }
        NodeKind::Assistant(assistant) => {
            let mut has_tool_calls = false;
            let content = assistant
                .content
                .iter()
                .map(|block| match block {
                    AssistantBlock::Text { text } => AssistantContent::Text(text.clone()),
                    AssistantBlock::Thinking {
                        thinking,
                        signature,
                    } => AssistantContent::Thinking(ThinkingContent {
                        text: thinking.clone(),
                        replay: signature.clone().map(ReplayMetadata::AnthropicSignature),
                    }),
                    AssistantBlock::RedactedThinking { data } => {
                        AssistantContent::RedactedThinking(ReplayMetadata::AnthropicRedacted(
                            data.clone(),
                        ))
                    }
                    AssistantBlock::ToolCall {
                        id,
                        name,
                        arguments,
                    } => {
                        has_tool_calls = true;
                        AssistantContent::ToolCall(ToolCall {
                            id: id.clone(),
                            name: name.clone(),
                            arguments: arguments.as_object().cloned().unwrap_or_default(),
                        })
                    }
                })
                .collect();
            let stop_reason = if has_tool_calls {
                StopReason::ToolUse
            } else {
                StopReason::Stop
            };
            Ok(Message::Assistant(AssistantMessage {
                origin: MessageOrigin {
                    provider: assistant.origin.provider.clone(),
                    api: parse_api_kind(&assistant.origin.api),
                    model: assistant.origin.model.clone(),
                    endpoint: assistant.origin.endpoint.clone().unwrap_or_default(),
                },
                content,
                usage: rpi_ai::Usage::default(),
                stop_reason,
            })
            .into())
        }
        NodeKind::ToolResult(result) => {
            let content = if let Some(target) = pruned {
                if let Some(art_id) = &target.artifact_id {
                    format!(
                        "[pruned: tool `{}` output folded; full output in artifact `{art_id}`]",
                        result.tool_name
                    )
                } else {
                    format!("[pruned: tool `{}` output folded]", result.tool_name)
                }
            } else {
                result.content.clone()
            };
            Ok(Message::ToolResult(ToolResultMessage {
                tool_call_id: result.call_id.clone(),
                content,
                is_error: result.is_error,
            })
            .into())
        }
        NodeKind::Compaction(compaction) => Ok(Message::User(UserMessage {
            content: vec![UserContent::Text(format!(
                "Earlier conversation summary:\n{}",
                compaction.summary
            ))],
        })
        .into()),
    }
}
