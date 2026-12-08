use crate::SessionError;
use rpi_agent::AgentMessage;
use rpi_ai::{AssistantContent, Message, UserContent, UserMessage};
use rpi_protocol::{EntryId, RunId};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// An immutable conversation node; navigation never rolls back external effects.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionEntry {
    /// Session-wide unique node identity.
    pub id: EntryId,
    /// Previous node on this conversation path.
    pub parent_id: Option<EntryId>,
    /// Complete application or model message.
    pub message: AgentMessage,
    /// Execution that produced the entry; absent for imported entries.
    pub run_id: Option<RunId>,
    /// Durable input identity when this node materializes accepted input.
    pub input_id: Option<u64>,
}

/// Full immutable history plus the current continuation position.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionTree {
    /// Nodes in append order, including inactive branches.
    pub entries: Vec<SessionEntry>,
    /// Last node in the active path, or the empty root.
    pub cursor: Option<EntryId>,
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
    pub sources: Vec<EntryId>,
    /// Continuation position used to construct this view.
    pub cursor: Option<EntryId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Summary {
    pub text: String,
    pub retained_from: EntryId,
    pub summarized_through: EntryId,
}

impl SessionTree {
    /// Resolves an ancestor path, rejecting missing nodes, cycles and invalid IDs.
    ///
    /// # Errors
    /// Fails if the requested cursor does not identify a valid tree path.
    pub fn project(&self, cursor: Option<EntryId>) -> Result<ContextProjection, SessionError> {
        let by_id: BTreeMap<_, _> = self.entries.iter().map(|entry| (entry.id, entry)).collect();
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
            let entry = by_id.get(&id).ok_or_else(|| {
                SessionError::Invalid(format!("conversation entry {id} does not exist"))
            })?;
            path.push(*entry);
            next = entry.parent_id;
        }
        path.reverse();
        let mut projected = ContextProjection {
            cursor,
            ..ContextProjection::default()
        };
        for entry in path {
            if let AgentMessage::Custom { kind, data } = &entry.message
                && kind == "rpi.summary"
            {
                let summary: Summary = serde_json::from_value(data.clone())
                    .map_err(|error| SessionError::Invalid(format!("invalid summary: {error}")))?;
                let retained = projected
                    .sources
                    .iter()
                    .position(|id| *id == summary.retained_from)
                    .ok_or_else(|| {
                        SessionError::Invalid(
                            "summary retention node is outside active projection".into(),
                        )
                    })?;
                if summary.text.trim().is_empty()
                    || retained == 0
                    || projected.sources[retained - 1] != summary.summarized_through
                    || !pending_calls(&projected.messages[..retained])?.is_empty()
                {
                    return Err(SessionError::Invalid(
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
                let mut sources = vec![entry.id];
                sources.extend(projected.sources.drain(retained..));
                projected.messages = messages;
                projected.sources = sources;
            } else {
                projected.messages.push(entry.message.clone());
                projected.sources.push(entry.id);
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
