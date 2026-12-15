use crate::SessionError;
use rpi_agent::AgentMessage;
use rpi_ai::{AssistantContent, Message, UserContent, UserMessage};
use rpi_protocol::{
    ApprovalId, ApprovalOutcome, InputDelivery, ItemId, RunId, Timestamp, ToolOrigin,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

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

/// An immutable conversation tree node; checkout never rolls back external effects.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionEntry {
    /// Session-wide unique node identity (`itm_*`).
    pub id: ItemId,
    /// Previous node on this conversation path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<ItemId>,
    /// Complete lossless application or model message.
    pub message: AgentMessage,
    /// Execution run that produced this entry; absent for imported or forked entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    /// One-based step index within the run, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_index: Option<usize>,
    /// Delivery channel for user messages (`prompt`, `steer`, `follow_up`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<InputDelivery>,
    /// Durable input correlation sequence when this node materializes accepted input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_id: Option<u64>,
    /// Ordered item IDs assigned to projected protocol [`rpi_protocol::Item`]s of this entry.
    ///
    /// Empty for `ToolResult` entries (which merge into their preceding `ToolCall` item).
    #[serde(default)]
    pub item_ids: Vec<ItemId>,
    /// Trusted provenance for each tool call block inside an `AssistantMessage`, keyed by `call_id`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tool_origins: BTreeMap<String, ToolOrigin>,
    /// Optional application-only tool metadata persisted on `ToolResult` entries (for fork fidelity).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_details: Option<serde_json::Value>,
    /// Optional approval identity persisted on `ToolResult` entries (for fork fidelity).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<ApprovalId>,
    /// Optional approval outcome persisted on `ToolResult` entries (for fork fidelity).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_outcome: Option<ApprovalOutcome>,
    /// UTC creation timestamp.
    pub created_at: Timestamp,
}

/// Full immutable history plus the current continuation position.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionTree {
    /// Nodes in append order, including inactive branches.
    pub entries: Vec<SessionEntry>,
    /// Last node in the active path, or `None` for the empty root.
    pub cursor: Option<ItemId>,
}

/// Effective active history with a source node for every projected message.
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
    /// Messages to give the agent, in ancestor order.
    pub messages: Vec<AgentMessage>,
    /// Original entry identity for each element of `messages`.
    pub sources: Vec<ItemId>,
    /// Continuation position used to construct this view.
    pub cursor: Option<ItemId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Summary {
    pub text: String,
    pub retained_from: ItemId,
    pub retained_from_item_id: ItemId,
    pub summarized_through: ItemId,
}

impl SessionTree {
    /// Walks the ancestor chain ending at `cursor` in chronological (root-to-leaf) order.
    ///
    /// # Errors
    /// Rejects duplicate entry IDs, cycles, or missing nodes.
    pub fn active_entries(
        &self,
        cursor: Option<&ItemId>,
    ) -> Result<Vec<&SessionEntry>, SessionError> {
        let by_id: BTreeMap<_, _> = self
            .entries
            .iter()
            .map(|entry| (&entry.id, entry))
            .collect();
        if by_id.len() != self.entries.len() {
            return Err(SessionError::Invalid("duplicate tree entry id".into()));
        }
        let mut visited = BTreeSet::new();
        let mut path = Vec::new();
        let mut next = cursor;
        while let Some(id) = next {
            if !visited.insert(id) {
                return Err(SessionError::Invalid(
                    "conversation tree contains a cycle".into(),
                ));
            }
            let entry = by_id
                .get(id)
                .ok_or_else(|| SessionError::UnknownItem(id.clone()))?;
            path.push(*entry);
            next = entry.parent_id.as_ref();
        }
        path.reverse();
        Ok(path)
    }

    /// Resolves an ancestor path into model context, rejecting missing nodes, cycles and invalid IDs.
    ///
    /// # Errors
    /// Fails if the requested cursor does not identify a valid tree path.
    pub fn project(&self, cursor: Option<&ItemId>) -> Result<ContextProjection, SessionError> {
        let path = self.active_entries(cursor)?;
        let mut projected = ContextProjection {
            cursor: cursor.cloned(),
            ..ContextProjection::default()
        };
        for entry in path {
            if let AgentMessage::Custom { kind, data } = &entry.message
                && kind == "rpi.summary"
            {
                let summary: Summary = serde_json::from_value(data.clone()).map_err(|error| {
                    SessionError::InvalidCompactionBoundary(format!("invalid summary: {error}"))
                })?;
                let retained = projected
                    .sources
                    .iter()
                    .position(|id| id == &summary.retained_from)
                    .ok_or_else(|| {
                        SessionError::InvalidCompactionBoundary(
                            "summary retention node is outside active projection".into(),
                        )
                    })?;
                if summary.text.trim().is_empty()
                    || retained == 0
                    || projected.sources[retained - 1] != summary.summarized_through
                    || !pending_calls(&projected.messages[..retained])?.is_empty()
                {
                    return Err(SessionError::InvalidCompactionBoundary(
                        "invalid summary text or retention boundary".into(),
                    ));
                }
                let mut messages = vec![
                    Message::User(UserMessage {
                        content: vec![UserContent::Text(format!(
                            "Earlier conversation summary:\n{}",
                            summary.text
                        ))],
                    })
                    .into(),
                ];
                messages.extend(projected.messages.drain(retained..));
                let mut sources = vec![entry.id.clone()];
                sources.extend(projected.sources.drain(retained..));
                projected.messages = messages;
                projected.sources = sources;
            } else {
                projected.messages.push(entry.message.clone());
                projected.sources.push(entry.id.clone());
            }
        }
        Ok(projected)
    }
}

/// Validates all tool boundaries; returns calls still awaiting results.
pub(crate) fn pending_calls(messages: &[AgentMessage]) -> Result<Vec<String>, SessionError> {
    let mut pending = Vec::new();
    for message in messages {
        match message {
            AgentMessage::Model(Message::Assistant(assistant)) => {
                if !pending.is_empty() {
                    return Err(SessionError::Invalid(
                        "assistant before pending tools settled".into(),
                    ));
                }
                for content in &assistant.content {
                    if let AssistantContent::ToolCall(call) = content {
                        if call.id.is_empty() || pending.contains(&call.id) {
                            return Err(SessionError::Invalid(
                                "empty or duplicate tool call id".into(),
                            ));
                        }
                        pending.push(call.id.clone());
                    }
                }
            }
            AgentMessage::Model(Message::ToolResult(result)) => {
                if pending.first() != Some(&result.tool_call_id) {
                    return Err(SessionError::Invalid(
                        "tool results must match call order".into(),
                    ));
                }
                pending.remove(0);
            }
            AgentMessage::Model(Message::User(_)) if !pending.is_empty() => {
                return Err(SessionError::Invalid(
                    "user input splits a tool batch".into(),
                ));
            }
            _ => {}
        }
    }
    Ok(pending)
}
