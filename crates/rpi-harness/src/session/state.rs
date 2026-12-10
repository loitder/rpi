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
    pub pending_approvals: BTreeMap<rpi_protocol::ApprovalId, rpi_protocol::ApprovalRequest>,
    approval_ids: BTreeSet<rpi_protocol::ApprovalId>,
    permissions: BTreeMap<u64, (RunId, EntryId, String, rpi_protocol::ApprovalOutcome)>,
    consumed_permissions: BTreeSet<u64>,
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
            pending_approvals: BTreeMap::new(),
            approval_ids: BTreeSet::new(),
            permissions: BTreeMap::new(),
            consumed_permissions: BTreeSet::new(),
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
    pub fn was_started(&self, run_id: RunId, call_id: &str) -> bool {
        self.started_tools.contains(&(run_id, call_id.to_owned()))
    }
    pub fn declared_call(
        &self,
        run_id: RunId,
        call: &rpi_ai::ToolCall,
    ) -> Result<EntryId, SessionError> {
        let projection = self.projection();
        let declared = projection
            .messages
            .iter()
            .zip(&projection.sources)
            .rev()
            .find_map(|(message, id)| match message {
                AgentMessage::Model(Message::Assistant(assistant)) => Some((assistant, *id)),
                _ => None,
            });
        if self.active == Some(run_id) && projection::pending_calls(&projection.messages)?.contains(&call.id)
            && let Some((assistant, id)) = declared
            && assistant.content.iter().any(|content| matches!(content, rpi_ai::AssistantContent::ToolCall(candidate) if candidate == call)) {
                return Ok(id);
            }
        Err(SessionError::Invalid(
            "no matching committed pending assistant call".into(),
        ))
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
            Fact::ApprovalRequested { request } => {
                let projection = self.projection();
                let call = projection
                    .messages
                    .iter()
                    .rev()
                    .find_map(|message| match message {
                        AgentMessage::Model(Message::Assistant(assistant)) => Some(
                            assistant
                                .content
                                .iter()
                                .filter_map(|content| match content {
                                    rpi_ai::AssistantContent::ToolCall(call) => Some(call),
                                    _ => None,
                                })
                                .collect::<Vec<_>>(),
                        ),
                        _ => None,
                    })
                    .unwrap_or_default()
                    .into_iter()
                    .find(|call| call.id == request.call_id)
                    .cloned()
                    .ok_or_else(|| invalid("approval has no committed call"))?;
                if request.session_id != self.session_id
                    || request.cwd.as_os_str().is_empty()
                    || request.name != call.name
                    || self.declared_call(request.run_id, &call)? != request.entry_id
                    || self.approval_ids.contains(&request.request_id)
                    || self.pending_approvals.values().any(|p| {
                        p.run_id == request.run_id
                            && p.entry_id == request.entry_id
                            && p.call_id == request.call_id
                    })
                    || self.was_started(request.run_id, &request.call_id)
                    || self
                        .final_tools
                        .contains(&(request.run_id, request.call_id.clone()))
                {
                    return Err(invalid("invalid or duplicate approval request"));
                }
            }
            Fact::PermissionDecided {
                run_id,
                entry_id,
                call_id,
                request_id,
                outcome,
                scope,
                ..
            } => {
                if self.active != Some(*run_id)
                    || !self.tool_executions.iter().any(|tool| {
                        tool.run_id == *run_id
                            && tool.entry_id == *entry_id
                            && tool.call_id == *call_id
                            && !tool.started
                            && tool.result.is_none()
                    })
                    || self.permissions.values().any(|(run, entry, call, _)| {
                        run == run_id && entry == entry_id && call == call_id
                    })
                {
                    return Err(invalid("permission decision has no undecided pending call"));
                }
                if let Some(id) = request_id {
                    let pending = self
                        .pending_approvals
                        .get(id)
                        .ok_or_else(|| invalid("approval already resolved or unknown"))?;
                    if pending.run_id != *run_id
                        || pending.entry_id != *entry_id
                        || pending.call_id != *call_id
                        || (scope.is_some() && scope != &pending.session_scope)
                    {
                        return Err(invalid("approval decision differs from pending request"));
                    }
                } else if self.pending_approvals.values().any(|p| {
                    p.run_id == *run_id && p.entry_id == *entry_id && p.call_id == *call_id
                }) {
                    return Err(invalid("pending approval requires request identity"));
                }
                if scope.is_some() && *outcome != rpi_protocol::ApprovalOutcome::Allowed {
                    return Err(invalid("only allow decisions can grant scope"));
                }
            }
            Fact::ToolStarted {
                run_id,
                call,
                authorization_seq,
            } => {
                let entry_id = self.declared_call(*run_id, call)?;
                if self.permissions.get(authorization_seq)
                    != Some(&(
                        *run_id,
                        entry_id,
                        call.id.clone(),
                        rpi_protocol::ApprovalOutcome::Allowed,
                    ))
                    || self.consumed_permissions.contains(authorization_seq)
                {
                    return Err(invalid(
                        "tool start requires an unconsumed matching allow decision",
                    ));
                }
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
                    || !self.pending_approvals.is_empty()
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
            Fact::ApprovalRequested { mut request } => {
                if let Some(entry) = self
                    .tree
                    .entries
                    .iter()
                    .find(|entry| entry.id == request.entry_id)
                    && let AgentMessage::Model(Message::Assistant(assistant)) = &entry.message
                    && let Some(call) = assistant
                        .content
                        .iter()
                        .filter_map(|content| match content {
                            rpi_ai::AssistantContent::ToolCall(call) => Some(call),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .into_iter()
                        .find(|call| call.id == request.call_id)
                {
                    request.arguments = call.arguments.clone();
                }
                self.approval_ids.insert(request.request_id.clone());
                self.pending_approvals
                    .insert(request.request_id.clone(), request);
            }
            Fact::PermissionDecided {
                run_id,
                entry_id,
                call_id,
                request_id,
                outcome,
                ..
            } => {
                if let Some(id) = request_id {
                    self.pending_approvals.remove(&id);
                }
                self.permissions
                    .insert(self.record_seq, (run_id, entry_id, call_id, outcome));
            }
            Fact::ToolStarted {
                run_id,
                call,
                authorization_seq,
            } => {
                self.consumed_permissions.insert(authorization_seq);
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
