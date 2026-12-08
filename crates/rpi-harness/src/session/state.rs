//! Validated session facts, independent of storage and the execution loop.
use super::{
    input::{decode_input, input_message},
    record::Fact,
    view::ToolExecutionView,
};
use crate::{ContextProjection, SessionEntry, SessionError, SessionTree, projection};
use rpi_agent::AgentMessage;
use rpi_ai::{Message, ToolResultMessage, UserContent};
use rpi_protocol::{EntryId, PromptInput, RunId, RunResult, SessionId};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq)]
pub(super) struct InputState {
    pub(super) run_id: RunId,
    id: u64,
    pub(super) input: PromptInput,
    pub(super) consumed: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct RunState {
    started: bool,
    result: Option<RunResult>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SessionState {
    pub session_id: SessionId,
    pub record_seq: u64,
    pub tree: SessionTree,
    pub last_run: Option<RunResult>,
    runs: BTreeMap<RunId, RunState>,
    pub(super) inputs: Vec<InputState>,
    pub(super) tools: BTreeMap<(RunId, String), ToolResultMessage>,
    started_tools: BTreeSet<(RunId, String)>,
    raw_tools: BTreeSet<(RunId, String)>,
    final_tools: BTreeSet<(RunId, String)>,
    tool_executions: Vec<ToolExecutionView>,
    pub active: Option<RunId>,
}

impl SessionState {
    pub fn new(session_id: SessionId) -> Self {
        Self {
            session_id,
            record_seq: 0,
            tree: SessionTree::default(),
            last_run: None,
            runs: BTreeMap::new(),
            inputs: Vec::new(),
            tools: BTreeMap::new(),
            active: None,
            started_tools: BTreeSet::new(),
            raw_tools: BTreeSet::new(),
            final_tools: BTreeSet::new(),
            tool_executions: Vec::new(),
        }
    }

    pub fn next_run_id(&self) -> Result<RunId, SessionError> {
        self.runs
            .last_key_value()
            .map_or(Some(1), |(id, _)| id.0.checked_add(1))
            .map(RunId)
            .ok_or_else(|| SessionError::Invalid("run sequence exhausted".into()))
    }

    pub fn projection(&self) -> ContextProjection {
        self.tree
            .project(self.tree.cursor)
            .expect("validated session tree")
    }
    pub fn tool_executions(&self, sources: &[EntryId]) -> Vec<ToolExecutionView> {
        let sources: BTreeSet<_> = sources.iter().copied().collect();
        self.tool_executions
            .iter()
            .filter(|tool| sources.contains(&tool.entry_id))
            .cloned()
            .collect()
    }

    fn tool_execution(&mut self, run_id: RunId, call_id: &str) -> &mut ToolExecutionView {
        self.tool_executions
            .iter_mut()
            .rev()
            .find(|tool| tool.run_id == run_id && tool.call_id == call_id)
            .expect("validated tool fact has a declaring assistant entry")
    }
    pub fn result(&self, run_id: RunId) -> Option<&RunResult> {
        self.runs.get(&run_id).and_then(|run| run.result.as_ref())
    }
    pub fn has_run(&self, run_id: RunId) -> bool {
        self.runs.contains_key(&run_id)
    }
    pub fn message_fact(&self, message: AgentMessage) -> Result<Fact, SessionError> {
        let (message, input_id) = decode_input(message)?;
        let id = EntryId(
            self.tree
                .entries
                .last()
                .map_or(Some(1), |entry| entry.id.0.checked_add(1))
                .ok_or_else(|| SessionError::Invalid("entry sequence exhausted".into()))?,
        );
        Ok(Fact::Entry {
            entry: SessionEntry {
                id,
                parent_id: self.tree.cursor,
                message,
                run_id: self.active,
                input_id,
            },
        })
    }
    pub fn validate(&self, fact: &Fact) -> Result<(), SessionError> {
        let invalid = |reason: &str| SessionError::Invalid(reason.into());
        match fact {
            Fact::Header { session_id, .. } => {
                if self.record_seq != 0 || session_id.0.parse::<SessionId>().is_err() {
                    return Err(invalid("invalid or duplicate session header"));
                }
            }
            Fact::RunAccepted { run_id, input } => {
                if self.active.is_some()
                    || *run_id != self.next_run_id()?
                    || input.text.trim().is_empty()
                {
                    return Err(invalid("invalid run acceptance"));
                }
                if !projection::pending_calls(&self.projection().messages)?.is_empty() {
                    return Err(invalid("unpaired tool calls before new run"));
                }
            }
            Fact::RunStarted { run_id } => {
                if self.active != Some(*run_id)
                    || self
                        .runs
                        .get(run_id)
                        .is_none_or(|run| run.started || run.result.is_some())
                {
                    return Err(invalid("invalid run start"));
                }
            }
            Fact::InputQueued { run_id, input, .. } => {
                if self.active != Some(*run_id) || input.text.trim().is_empty() {
                    return Err(invalid("input does not belong to active run"));
                }
            }
            Fact::Entry { entry } => {
                if matches!(&entry.message, AgentMessage::Custom {kind, ..} if kind == "rpi.input")
                {
                    return Err(invalid(
                        "input transport envelopes must not be persisted as conversation entries",
                    ));
                }
                let expected = self
                    .tree
                    .entries
                    .last()
                    .map_or(Some(1), |entry| entry.id.0.checked_add(1))
                    .ok_or_else(|| invalid("entry sequence exhausted"))?;
                if entry.id.0 != expected
                    || entry.parent_id != self.tree.cursor
                    || entry.run_id != self.active
                {
                    return Err(invalid("entry identity, parent or run mismatch"));
                }
                if matches!(entry.message, AgentMessage::Model(_)) && entry.run_id.is_none() {
                    return Err(invalid("model entries require an active run"));
                }
                if let Some(run_id) = entry.run_id
                    && self.runs.get(&run_id).is_none_or(|run| !run.started)
                {
                    return Err(invalid("entry before run started"));
                }
                if let Some(id) = entry.input_id {
                    let input = self
                        .inputs
                        .iter()
                        .find(|input| input.id == id && !input.consumed)
                        .ok_or_else(|| invalid("missing or duplicate input materialization"))?;
                    if entry.run_id != Some(input.run_id)
                        || user_text(&entry.message).as_deref() != Some(&input.input.text)
                    {
                        return Err(invalid("materialized input differs from acceptance"));
                    }
                }
                let mut messages = self.projection().messages;
                messages.push(entry.message.clone());
                projection::pending_calls(&messages)?;
                let mut tree = self.tree.clone();
                tree.cursor = Some(entry.id);
                tree.entries.push(entry.clone());
                tree.project(tree.cursor)?;
            }
            Fact::CursorMoved { cursor } => {
                if self.active.is_some()
                    || !projection::pending_calls(&self.tree.project(*cursor)?.messages)?.is_empty()
                {
                    return Err(invalid("cursor must be idle at a complete tool boundary"));
                }
            }
            Fact::ToolStarted { run_id, call } => {
                let key = (*run_id, call.id.clone());
                let projection = self.projection();
                let committed = projection.messages.iter().rev().find_map(|message| match message {
                    AgentMessage::Model(Message::Assistant(assistant)) => Some(assistant), _ => None,
                }).is_some_and(|assistant| assistant.content.iter().any(|content| matches!(content, rpi_ai::AssistantContent::ToolCall(candidate) if candidate == call)));
                if self.active != Some(*run_id)
                    || !projection::pending_calls(&projection.messages)?.contains(&call.id)
                    || !committed
                    || self.started_tools.contains(&key)
                    || self.final_tools.contains(&key)
                {
                    return Err(invalid(
                        "duplicate tool start or no matching committed assistant call",
                    ));
                }
            }
            Fact::ToolSettled {
                run_id,
                call_id,
                final_result,
                ..
            } => {
                if self.active != Some(*run_id)
                    || !projection::pending_calls(&self.projection().messages)?.contains(call_id)
                {
                    return Err(invalid("tool settlement without pending call"));
                }
                let key = (*run_id, call_id.clone());
                if (*final_result && self.final_tools.contains(&key))
                    || (!*final_result
                        && (!self.started_tools.contains(&key) || self.raw_tools.contains(&key)))
                {
                    return Err(invalid(
                        "duplicate tool settlement or raw settlement without execution",
                    ));
                }
            }
            Fact::RunSettled { result } => {
                if self.active != Some(result.run_id)
                    || !projection::pending_calls(&self.projection().messages)?.is_empty()
                {
                    return Err(invalid("invalid run settlement or incomplete tool batch"));
                }
            }
        }
        Ok(())
    }

    pub fn apply(&mut self, fact: Fact) {
        match fact {
            Fact::Header { session_id, .. } => self.session_id = session_id,
            Fact::RunAccepted { run_id, input } => {
                self.active = Some(run_id);
                self.runs.insert(
                    run_id,
                    RunState {
                        started: false,
                        result: None,
                    },
                );
                self.inputs.push(InputState {
                    run_id,
                    id: self.record_seq,
                    input,
                    consumed: false,
                });
            }
            Fact::RunStarted { run_id } => {
                self.runs.get_mut(&run_id).expect("validated run").started = true
            }
            Fact::InputQueued { run_id, input, .. } => self.inputs.push(InputState {
                run_id,
                id: self.record_seq,
                input,
                consumed: false,
            }),
            Fact::Entry { entry } => {
                if let Some(input_id) = entry.input_id {
                    self.inputs
                        .iter_mut()
                        .find(|input| input.id == input_id)
                        .expect("validated input")
                        .consumed = true;
                }
                self.tree.cursor = Some(entry.id);
                if let AgentMessage::Model(Message::Assistant(assistant)) = &entry.message {
                    for content in &assistant.content {
                        if let rpi_ai::AssistantContent::ToolCall(call) = content {
                            self.tool_executions.push(ToolExecutionView {
                                entry_id: entry.id,
                                run_id: entry.run_id.expect("assistant entries require run"),
                                call_id: call.id.clone(),
                                record_seq: self.record_seq,
                                started: false,
                                result: None,
                                details: None,
                            });
                            self.tools.remove(&(
                                entry.run_id.expect("assistant entries require run"),
                                call.id.clone(),
                            ));
                            let key = (
                                entry.run_id.expect("assistant entries require run"),
                                call.id.clone(),
                            );
                            self.started_tools.remove(&key);
                            self.raw_tools.remove(&key);
                            self.final_tools.remove(&key);
                        }
                    }
                }
                self.tree.entries.push(entry);
            }
            Fact::CursorMoved { cursor } => self.tree.cursor = cursor,
            Fact::ToolStarted { run_id, call } => {
                self.tool_execution(run_id, &call.id).started = true;
                self.started_tools.insert((run_id, call.id));
            }
            Fact::ToolSettled {
                run_id,
                call_id,
                content,
                is_error,
                details,
                final_result: true,
            } => {
                let result = ToolResultMessage {
                    tool_call_id: call_id.clone(),
                    content,
                    is_error,
                };
                let tool = self.tool_execution(run_id, &call_id);
                tool.result = Some(result.clone());
                tool.details = details;
                self.final_tools.insert((run_id, call_id.clone()));
                self.tools.insert((run_id, call_id), result);
            }
            Fact::ToolSettled {
                run_id,
                call_id,
                final_result: false,
                ..
            } => {
                self.raw_tools.insert((run_id, call_id));
            }
            Fact::RunSettled { result } => {
                self.runs
                    .get_mut(&result.run_id)
                    .expect("validated run")
                    .result = Some(result.clone());
                self.last_run = Some(result);
                self.active = None;
            }
        }
    }

    pub fn input(&self, run_id: RunId) -> Result<AgentMessage, SessionError> {
        if self.active != Some(run_id) || self.runs.get(&run_id).is_none_or(|run| run.started) {
            return Err(SessionError::Invalid(
                "run is not accepted and awaiting execution".into(),
            ));
        }
        let input = self
            .inputs
            .iter()
            .find(|input| input.run_id == run_id)
            .expect("accepted input");
        Ok(input_message(input.id, input.input.clone()))
    }

    pub fn unconsumed_inputs(&self) -> Vec<PromptInput> {
        self.inputs
            .iter()
            .filter(|input| !input.consumed)
            .map(|input| input.input.clone())
            .collect()
    }
}

fn user_text(message: &AgentMessage) -> Option<String> {
    match message {
        AgentMessage::Model(Message::User(user)) => Some(
            user.content
                .iter()
                .filter_map(|content| match content {
                    UserContent::Text(text) => Some(text.as_str()),
                    _ => None,
                })
                .collect(),
        ),
        _ => None,
    }
}
