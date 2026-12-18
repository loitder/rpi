//! Validated session facts and authoritative `rpi-protocol` projections,
//! shared by both the live Session Owner and the lock-free read-only `SessionStore`.
use super::{
    identity::{parse_item_number, parse_run_number, run_id_for_number},
    input::{decode_input, input_message, user_content_to_parts, validate_and_convert_input},
    record::Fact,
};
use crate::{ContextProjection, SessionEntry, SessionError, SessionTree, projection};
use rpi_agent::AgentMessage;
use rpi_ai::{AssistantContent, Message, ToolResultMessage};
use rpi_protocol::{
    ApiErrorBody, ApprovalId, ApprovalOutcome, ApprovalRequest, ApprovalStatus,
    ApprovalStatusFilter, ContentPart, Input, InputDelivery, Item, ItemId, ItemStatus,
    MessagePhase, RequiredAction, Run, RunId, RunStatus, Sequence, Session, SessionId,
    SessionModelRef, SessionStatus, SessionTreeNode, SessionTreeView, SortOrder, StepStatus,
    StepSummary, Timestamp, ToolOrigin, Usage,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

const AUTO_TITLE_MAX_CHARS: usize = 60;

fn derive_auto_title(input: &Input) -> Option<String> {
    let mut normalized = String::new();
    for part in input.parts() {
        if let ContentPart::Text { text } = part {
            for word in text.split_whitespace() {
                if !normalized.is_empty() {
                    normalized.push(' ');
                }
                normalized.push_str(word);
                if normalized.chars().count() > AUTO_TITLE_MAX_CHARS {
                    break;
                }
            }
            if normalized.chars().count() > AUTO_TITLE_MAX_CHARS {
                break;
            }
        }
    }
    if normalized.is_empty() {
        return None;
    }
    if normalized.chars().count() > AUTO_TITLE_MAX_CHARS {
        let mut truncated: String = normalized.chars().take(AUTO_TITLE_MAX_CHARS - 1).collect();
        let trimmed_len = truncated.trim_end().len();
        truncated.truncate(trimmed_len);
        truncated.push('…');
        Some(truncated)
    } else {
        Some(normalized)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct InputState {
    pub(super) run_id: RunId,
    pub(super) id: u64,
    pub(super) delivery: InputDelivery,
    pub(super) input: Input,
    pub(super) consumed: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RunState {
    pub id: RunId,
    pub max_steps: usize,
    pub created_at: Timestamp,
    pub started_at: Option<Timestamp>,
    pub current_step_index: Option<usize>,
    pub step_count: usize,
    pub steps: BTreeMap<usize, StepSummary>,
    pub usage: Usage,
    pub settled: Option<Run>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ToolCallRecord {
    pub entry_id: ItemId,
    pub run_id: Option<RunId>,
    pub item_id: ItemId,
    pub call_id: String,
    pub origin: ToolOrigin,
    pub started: bool,
    pub result: Option<ToolResultMessage>,
    pub details: Option<serde_json::Value>,
    pub approval_id: Option<ApprovalId>,
    pub approval_outcome: Option<ApprovalOutcome>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SessionState {
    pub session_id: SessionId,
    pub cwd: PathBuf,
    pub model: SessionModelRef,
    pub title: Option<String>,
    pub metadata: BTreeMap<String, String>,
    pub parent_session_id: Option<SessionId>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub archived_at: Option<Timestamp>,
    pub record_seq: Sequence,
    pub usage: Usage,
    pub tree: SessionTree,
    pub runs: BTreeMap<RunId, RunState>,
    pub run_order: Vec<RunId>,
    pub active: Option<RunId>,
    pub latest_run_id: Option<RunId>,
    pub(super) inputs: Vec<InputState>,
    pub(super) tools: BTreeMap<(RunId, String), ToolResultMessage>,
    started_tools: BTreeSet<(RunId, String)>,
    raw_tools: BTreeSet<(RunId, String)>,
    final_tools: BTreeSet<(RunId, String)>,
    call_records: BTreeMap<(ItemId, String), ToolCallRecord>,
    latest_call_entry: BTreeMap<String, ItemId>,
    pub pending_approvals: BTreeMap<ApprovalId, ApprovalRequest>,
    approvals: BTreeMap<ApprovalId, ApprovalRequest>,
    approval_order: Vec<ApprovalId>,
    approval_entry_ids: BTreeMap<ApprovalId, ItemId>,
    permissions: BTreeMap<Sequence, (RunId, ItemId, String, ApprovalOutcome)>,
    consumed_permissions: BTreeSet<Sequence>,
    next_run_num: u64,
    next_item_num: u64,
}

impl SessionState {
    pub fn new(session_id: SessionId, cwd: PathBuf, model: SessionModelRef) -> Self {
        let now = Timestamp::now_utc();
        Self {
            session_id,
            cwd,
            model,
            title: None,
            metadata: BTreeMap::new(),
            parent_session_id: None,
            created_at: now.clone(),
            updated_at: now,
            archived_at: None,
            record_seq: Sequence::ZERO,
            usage: Usage::default(),
            tree: SessionTree::default(),
            runs: BTreeMap::new(),
            run_order: Vec::new(),
            active: None,
            latest_run_id: None,
            inputs: Vec::new(),
            tools: BTreeMap::new(),
            started_tools: BTreeSet::new(),
            raw_tools: BTreeSet::new(),
            final_tools: BTreeSet::new(),
            call_records: BTreeMap::new(),
            latest_call_entry: BTreeMap::new(),
            pending_approvals: BTreeMap::new(),
            approvals: BTreeMap::new(),
            approval_order: Vec::new(),
            approval_entry_ids: BTreeMap::new(),
            permissions: BTreeMap::new(),
            consumed_permissions: BTreeSet::new(),
            next_run_num: 1,
            next_item_num: 1,
        }
    }

    pub fn next_run_id(&self) -> Result<RunId, SessionError> {
        if self.next_run_num == u64::MAX {
            return Err(SessionError::Invalid("run sequence exhausted".into()));
        }
        Ok(run_id_for_number(self.next_run_num))
    }

    pub fn next_item_num(&self) -> u64 {
        self.next_item_num
    }

    fn observe_item_id(&mut self, id: &ItemId) {
        if let Some(n) = parse_item_number(id)
            && n >= self.next_item_num
        {
            self.next_item_num = n.saturating_add(1);
        }
    }

    fn observe_run_id(&mut self, id: &RunId) {
        if let Some(n) = parse_run_number(id)
            && n >= self.next_run_num
        {
            self.next_run_num = n.saturating_add(1);
        }
    }

    pub fn projection(&self) -> ContextProjection {
        self.tree
            .project(self.tree.cursor.as_ref())
            .expect("validated session tree")
    }

    pub fn has_run(&self, run_id: &RunId) -> bool {
        self.runs.contains_key(run_id)
    }

    pub fn current_step_index(&self, run_id: &RunId) -> Option<usize> {
        self.runs.get(run_id).and_then(|run| run.current_step_index)
    }

    pub fn step_started(&self, run_id: &RunId, step_index: usize) -> bool {
        self.runs
            .get(run_id)
            .is_some_and(|run| run.steps.contains_key(&step_index))
    }

    pub fn unsettled_steps(&self, run_id: &RunId) -> Vec<StepSummary> {
        self.runs
            .get(run_id)
            .map(|run| {
                run.steps
                    .values()
                    .filter(|step| step.status == StepStatus::InProgress)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn settled_run(&self, run_id: &RunId) -> Option<&Run> {
        self.runs.get(run_id).and_then(|run| run.settled.as_ref())
    }

    pub fn run_snapshot(&self, run_id: &RunId, is_cancelling: bool) -> Option<Run> {
        let state = self.runs.get(run_id)?;
        if let Some(settled) = &state.settled {
            return Some(settled.clone());
        }
        let pending_for_run: Vec<ApprovalRequest> = self
            .pending_approvals
            .values()
            .filter(|req| &req.run_id == run_id)
            .cloned()
            .collect();
        let (status, required_action) = if is_cancelling && self.active.as_ref() == Some(run_id) {
            (RunStatus::Cancelling, None)
        } else if !pending_for_run.is_empty() {
            (
                RunStatus::RequiresAction,
                Some(RequiredAction::Approvals {
                    approvals: pending_for_run,
                }),
            )
        } else if state.started_at.is_some() {
            (RunStatus::InProgress, None)
        } else {
            (RunStatus::Queued, None)
        };
        Some(Run {
            id: state.id.clone(),
            session_id: self.session_id.clone(),
            status,
            max_steps: state.max_steps,
            step_count: state.step_count,
            current_step_index: state.current_step_index,
            required_action,
            output_text: None,
            incomplete_details: None,
            error: None,
            usage: state.usage,
            created_at: state.created_at.clone(),
            started_at: state.started_at.clone(),
            completed_at: None,
        })
    }

    pub fn latest_run(&self, is_cancelling: bool) -> Option<Run> {
        self.latest_run_id
            .as_ref()
            .and_then(|id| self.run_snapshot(id, is_cancelling))
    }

    pub fn all_runs(&self, order: SortOrder, is_cancelling: bool) -> Vec<Run> {
        let mut runs: Vec<Run> = self
            .run_order
            .iter()
            .filter_map(|id| self.run_snapshot(id, is_cancelling))
            .collect();
        if order == SortOrder::Desc {
            runs.reverse();
        }
        runs
    }

    pub fn run_steps(&self, run_id: &RunId) -> Result<Vec<StepSummary>, SessionError> {
        let run = self
            .runs
            .get(run_id)
            .ok_or_else(|| SessionError::UnknownRun(run_id.clone()))?;
        Ok(run.steps.values().cloned().collect())
    }

    pub fn inferred_persisted_status(&self) -> SessionStatus {
        if self.active.is_some() {
            if !self.pending_approvals.is_empty() {
                SessionStatus::RequiresAction
            } else {
                SessionStatus::Busy
            }
        } else {
            SessionStatus::Idle
        }
    }

    pub fn session_snapshot(
        &self,
        loaded: bool,
        status: SessionStatus,
        event_seq: Option<Sequence>,
        last_error: Option<ApiErrorBody>,
    ) -> Session {
        let effective_last_error = last_error.or_else(|| {
            self.latest_run_id
                .as_ref()
                .and_then(|id| self.runs.get(id))
                .and_then(|run| run.settled.as_ref())
                .and_then(|run| run.error.clone())
        });
        Session {
            id: self.session_id.clone(),
            title: self.title.clone(),
            cwd: self.cwd.display().to_string(),
            loaded,
            status,
            model: self.model.clone(),
            parent_session_id: self.parent_session_id.clone(),
            active_run_id: self.active.clone(),
            record_seq: self.record_seq,
            event_seq,
            usage: self.usage,
            metadata: self.metadata.clone(),
            last_error: effective_last_error,
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
            archived_at: self.archived_at.clone(),
        }
    }

    pub fn approvals_list(&self, filter: ApprovalStatusFilter) -> Vec<ApprovalRequest> {
        match filter {
            ApprovalStatusFilter::Pending => self.pending_approvals.values().cloned().collect(),
            ApprovalStatusFilter::All => self
                .approval_order
                .iter()
                .filter_map(|id| self.approvals.get(id).cloned())
                .collect(),
        }
    }

    pub fn approval_by_id(&self, id: &ApprovalId) -> Option<ApprovalRequest> {
        self.approvals.get(id).cloned()
    }

    pub fn approval_entry_id(&self, id: &ApprovalId) -> Option<&ItemId> {
        self.approval_entry_ids.get(id)
    }

    pub fn was_started(&self, run_id: &RunId, call_id: &str) -> bool {
        self.started_tools
            .contains(&(run_id.clone(), call_id.to_owned()))
    }

    pub fn tool_item_id(&self, entry_id: &ItemId, call_id: &str) -> Option<ItemId> {
        self.call_records
            .get(&(entry_id.clone(), call_id.to_owned()))
            .map(|rec| rec.item_id.clone())
    }

    pub fn latest_tool_call_record(
        &self,
        run_id: &RunId,
        call_id: &str,
    ) -> Option<&ToolCallRecord> {
        self.call_records
            .values()
            .rev()
            .find(|rec| rec.run_id.as_ref() == Some(run_id) && rec.call_id == call_id)
    }

    /// Projects a single `ToolCall` block into its authoritative [`Item::ToolCall`].
    pub fn build_tool_call_item(&self, entry_id: &ItemId, call_id: &str) -> Option<Item> {
        let entry = self.tree.entries.iter().find(|e| &e.id == entry_id)?;
        let AgentMessage::Model(Message::Assistant(assistant)) = &entry.message else {
            return None;
        };
        let (block_idx, call) = assistant
            .content
            .iter()
            .enumerate()
            .find_map(|(idx, block)| match block {
                AssistantContent::ToolCall(call) if call.id == call_id => Some((idx, call)),
                _ => None,
            })?;
        let item_id = entry
            .item_ids
            .get(block_idx)
            .cloned()
            .unwrap_or_else(|| entry.id.clone());
        Some(self.project_tool_call(entry, item_id, call))
    }

    fn project_tool_call(
        &self,
        entry: &SessionEntry,
        item_id: ItemId,
        call: &rpi_ai::ToolCall,
    ) -> Item {
        let record = self.call_records.get(&(entry.id.clone(), call.id.clone()));
        let origin = record
            .map(|r| r.origin.clone())
            .or_else(|| entry.tool_origins.get(&call.id).cloned())
            .unwrap_or(ToolOrigin::Dynamic);
        let pending_approval = self
            .pending_approvals
            .values()
            .find(|req| req.item_id == item_id && req.call_id == call.id);
        let approval_id = record
            .and_then(|r| r.approval_id.clone())
            .or_else(|| pending_approval.map(|req| req.id.clone()));
        let approval_outcome = record.and_then(|r| r.approval_outcome);
        let output = record.and_then(|r| {
            r.result
                .as_ref()
                .map(|res| vec![ContentPart::text(res.content.clone())])
        });
        let metadata = record
            .and_then(|r| r.details.as_ref())
            .map(|details| match details {
                serde_json::Value::Object(map) => map.clone(),
                other => {
                    let mut map = serde_json::Map::new();
                    map.insert("value".into(), other.clone());
                    map
                }
            });
        let is_error = record.and_then(|r| r.result.as_ref().map(|res| res.is_error));
        let status = if let Some(res) = record.and_then(|r| r.result.as_ref()) {
            match approval_outcome {
                Some(ApprovalOutcome::Denied) => ItemStatus::Denied,
                Some(ApprovalOutcome::Cancelled) => ItemStatus::Cancelled,
                _ if res.is_error => ItemStatus::Failed,
                _ => ItemStatus::Completed,
            }
        } else if pending_approval.is_some() {
            ItemStatus::AwaitingApproval
        } else {
            ItemStatus::InProgress
        };
        Item::ToolCall {
            id: item_id,
            session_id: self.session_id.clone(),
            run_id: entry.run_id.clone(),
            step_index: entry.step_index,
            status,
            call_id: call.id.clone(),
            tool_name: call.name.clone(),
            origin,
            arguments: call.arguments.clone(),
            output,
            metadata,
            is_error,
            approval_id,
            approval_outcome,
            created_at: entry.created_at.clone(),
        }
    }

    /// Projects a single committed [`SessionEntry`] into zero or more protocol [`Item`]s.
    pub fn project_entry_items(&self, entry: &SessionEntry) -> Vec<Item> {
        match &entry.message {
            AgentMessage::Model(Message::User(user)) => {
                let id = entry
                    .item_ids
                    .first()
                    .cloned()
                    .unwrap_or_else(|| entry.id.clone());
                vec![Item::UserMessage {
                    id,
                    session_id: self.session_id.clone(),
                    run_id: entry.run_id.clone(),
                    step_index: entry.step_index,
                    status: ItemStatus::Completed,
                    delivery: entry.delivery.unwrap_or(InputDelivery::Prompt),
                    content: user_content_to_parts(&user.content),
                    created_at: entry.created_at.clone(),
                }]
            }
            AgentMessage::Model(Message::Assistant(assistant)) => {
                let has_tool_calls = assistant
                    .content
                    .iter()
                    .any(|block| matches!(block, AssistantContent::ToolCall(_)));
                let phase = if has_tool_calls {
                    MessagePhase::Commentary
                } else {
                    MessagePhase::Final
                };
                let mut items = Vec::with_capacity(assistant.content.len());
                for (idx, block) in assistant.content.iter().enumerate() {
                    let id = entry
                        .item_ids
                        .get(idx)
                        .cloned()
                        .unwrap_or_else(|| entry.id.clone());
                    match block {
                        AssistantContent::Text(text) => {
                            items.push(Item::AssistantMessage {
                                id,
                                session_id: self.session_id.clone(),
                                run_id: entry.run_id.clone(),
                                step_index: entry.step_index,
                                status: ItemStatus::Completed,
                                phase,
                                content: vec![ContentPart::text(text.clone())],
                                created_at: entry.created_at.clone(),
                            });
                        }
                        AssistantContent::Thinking(thinking) => {
                            items.push(Item::Reasoning {
                                id,
                                session_id: self.session_id.clone(),
                                run_id: entry.run_id.clone(),
                                step_index: entry.step_index,
                                status: ItemStatus::Completed,
                                summary: None,
                                text: Some(thinking.text.clone()),
                                redacted: Some(false),
                                created_at: entry.created_at.clone(),
                            });
                        }
                        AssistantContent::RedactedThinking(_) => {
                            items.push(Item::Reasoning {
                                id,
                                session_id: self.session_id.clone(),
                                run_id: entry.run_id.clone(),
                                step_index: entry.step_index,
                                status: ItemStatus::Completed,
                                summary: None,
                                text: None,
                                redacted: Some(true),
                                created_at: entry.created_at.clone(),
                            });
                        }
                        AssistantContent::ToolCall(call) => {
                            items.push(self.project_tool_call(entry, id, call));
                        }
                    }
                }
                items
            }
            AgentMessage::Model(Message::ToolResult(_)) => Vec::new(),
            AgentMessage::Custom { kind, data } if kind == "rpi.summary" => {
                let id = entry
                    .item_ids
                    .first()
                    .cloned()
                    .unwrap_or_else(|| entry.id.clone());
                if let Ok(summary) = serde_json::from_value::<projection::Summary>(data.clone()) {
                    vec![Item::Compaction {
                        id,
                        session_id: self.session_id.clone(),
                        status: ItemStatus::Completed,
                        summary: summary.text,
                        retained_from_item_id: summary.retained_from_item_id,
                        created_at: entry.created_at.clone(),
                    }]
                } else {
                    vec![Item::Custom {
                        id,
                        session_id: self.session_id.clone(),
                        run_id: entry.run_id.clone(),
                        step_index: entry.step_index,
                        status: ItemStatus::Completed,
                        kind: kind.clone(),
                        data: data.clone(),
                        created_at: entry.created_at.clone(),
                    }]
                }
            }
            AgentMessage::Custom { kind, data } => {
                let id = entry
                    .item_ids
                    .first()
                    .cloned()
                    .unwrap_or_else(|| entry.id.clone());
                vec![Item::Custom {
                    id,
                    session_id: self.session_id.clone(),
                    run_id: entry.run_id.clone(),
                    step_index: entry.step_index,
                    status: ItemStatus::Completed,
                    kind: kind.clone(),
                    data: data.clone(),
                    created_at: entry.created_at.clone(),
                }]
            }
            _ => Vec::new(),
        }
    }

    /// Returns all protocol [`Item`]s on the active branch in chronological order.
    pub fn active_items(&self) -> Vec<Item> {
        let entries = self
            .tree
            .active_entries(self.tree.cursor.as_ref())
            .expect("validated session tree");
        let mut items = Vec::new();
        for entry in entries {
            items.extend(self.project_entry_items(entry));
        }
        items
    }

    /// Returns the public head [`ItemId`] of the currently checked-out branch, if non-empty.
    pub fn head_item_id(&self) -> Option<ItemId> {
        self.active_items().last().map(|item| item.id().clone())
    }

    /// Builds the protocol [`SessionTreeView`] covering all immutable branches.
    pub fn tree_view(&self, include_items: bool) -> SessionTreeView {
        let active_entry_ids: BTreeSet<ItemId> = self
            .tree
            .active_entries(self.tree.cursor.as_ref())
            .expect("validated session tree")
            .into_iter()
            .map(|entry| entry.id.clone())
            .collect();
        let mut entry_last_item: BTreeMap<ItemId, Option<ItemId>> = BTreeMap::new();
        let mut nodes = Vec::new();
        for entry in &self.tree.entries {
            let parent_last = entry
                .parent_id
                .as_ref()
                .and_then(|pid| entry_last_item.get(pid).cloned())
                .flatten();
            let items = self.project_entry_items(entry);
            let on_active_path = active_entry_ids.contains(&entry.id);
            if items.is_empty() {
                entry_last_item.insert(entry.id.clone(), parent_last);
                continue;
            }
            let mut prev_item_id = parent_last;
            for item in items {
                let item_id = item.id().clone();
                let node = SessionTreeNode {
                    item_id: item_id.clone(),
                    parent_item_id: prev_item_id.clone(),
                    item_type: item.item_type().to_owned(),
                    run_id: item.run_id().cloned(),
                    step_index: item.step_index(),
                    on_active_path,
                    created_at: item.created_at().clone(),
                    item: include_items.then_some(item),
                };
                nodes.push(node);
                prev_item_id = Some(item_id);
            }
            entry_last_item.insert(entry.id.clone(), prev_item_id);
        }
        let head_item_id = self
            .tree
            .cursor
            .as_ref()
            .and_then(|cursor| entry_last_item.get(cursor).cloned())
            .flatten();
        SessionTreeView {
            session_id: self.session_id.clone(),
            head_item_id,
            record_seq: self.record_seq,
            nodes,
        }
    }

    /// Resolves a public [`ItemId`] to the corresponding internal [`SessionEntry::id`] boundary
    /// for `checkout` or `fork`, automatically including closing `ToolResult` entries for a
    /// completed tool-call batch.
    pub fn resolve_boundary_entry(
        &self,
        item_id: Option<&ItemId>,
        require_active_path: bool,
    ) -> Result<Option<ItemId>, SessionError> {
        let Some(target_id) = item_id else {
            return Ok(None);
        };
        let active_entry_ids: BTreeSet<&ItemId> = self
            .tree
            .active_entries(self.tree.cursor.as_ref())?
            .into_iter()
            .map(|e| &e.id)
            .collect();

        // Find the entry owning this public ItemId.
        let owner_entry = self
            .tree
            .entries
            .iter()
            .find(|entry| {
                entry.item_ids.iter().any(|id| id == target_id)
                    || (entry.item_ids.is_empty() && &entry.id == target_id)
            })
            .ok_or_else(|| SessionError::UnknownItem(target_id.clone()))?;

        if require_active_path && !active_entry_ids.contains(&owner_entry.id) {
            return Err(SessionError::Invalid(format!(
                "item {target_id} is not on the active conversation path"
            )));
        }

        // For multi-item AssistantMessage entries, checkout/fork must point at the last item.
        if !owner_entry.item_ids.is_empty() && owner_entry.item_ids.last() != Some(target_id) {
            return Err(SessionError::Invalid(format!(
                "item {target_id} is not a complete message or tool-batch boundary"
            )));
        }

        // If the entry is an AssistantMessage with tool calls, advance across its matching
        // ToolResult entries so the resulting cursor sits at a complete tool boundary.
        let mut target_cursor = owner_entry.id.clone();
        if let AgentMessage::Model(Message::Assistant(assistant)) = &owner_entry.message {
            let expected_calls: Vec<&str> = assistant
                .content
                .iter()
                .filter_map(|block| match block {
                    AssistantContent::ToolCall(call) => Some(call.id.as_str()),
                    _ => None,
                })
                .collect();
            for call_id in expected_calls {
                // Find the child ToolResult entry matching call_id (prefer active path).
                let next_entry = self
                    .tree
                    .entries
                    .iter()
                    .filter(|e| {
                        e.parent_id.as_ref() == Some(&target_cursor)
                            && matches!(
                                &e.message,
                                AgentMessage::Model(Message::ToolResult(res))
                                    if res.tool_call_id == call_id
                            )
                    })
                    .max_by_key(|e| active_entry_ids.contains(&e.id))
                    .ok_or_else(|| {
                        SessionError::Invalid(
                            "cannot select an incomplete tool call batch boundary".into(),
                        )
                    })?;
                target_cursor = next_entry.id.clone();
            }
        }

        let projected = self.tree.project(Some(&target_cursor))?;
        if !projection::pending_calls(&projected.messages)?.is_empty() {
            return Err(SessionError::Invalid(
                "target item does not form a complete tool boundary".into(),
            ));
        }
        Ok(Some(target_cursor))
    }

    /// Resolves a compaction retention boundary `(projection_index, entry_id, item_id)`.
    pub fn resolve_compaction_boundary(
        &self,
        retained_from_item_id: Option<&ItemId>,
    ) -> Result<(usize, ItemId, ItemId), SessionError> {
        let projection = self.projection();
        if let Some(target_item_id) = retained_from_item_id {
            // Confirm item exists in tree at all (else 404 UnknownItem).
            let owner = self
                .tree
                .entries
                .iter()
                .find(|entry| {
                    entry.item_ids.iter().any(|id| id == target_item_id)
                        || &entry.id == target_item_id
                })
                .ok_or_else(|| SessionError::UnknownItem(target_item_id.clone()))?;

            // Must be the first projected item of its entry so we don't split an assistant message.
            if !owner.item_ids.is_empty() && owner.item_ids.first() != Some(target_item_id) {
                return Err(SessionError::InvalidCompactionBoundary(format!(
                    "item {target_item_id} is inside a multi-block assistant message"
                )));
            }
            let retained_idx = projection
                .sources
                .iter()
                .position(|id| id == &owner.id)
                .ok_or_else(|| {
                    SessionError::InvalidCompactionBoundary(
                        "retention item is outside the active context".into(),
                    )
                })?;
            if retained_idx == 0
                || !projection::pending_calls(&projection.messages[..retained_idx])?.is_empty()
            {
                return Err(SessionError::InvalidCompactionBoundary(
                    "summary must replace a nonempty complete prefix".into(),
                ));
            }
            let item_id = owner
                .item_ids
                .first()
                .cloned()
                .unwrap_or_else(|| owner.id.clone());
            return Ok((retained_idx, owner.id.clone(), item_id));
        }

        // Default boundary when caller omitted `retained_from_item_id`:
        // retain from the latest safe user message boundary (with at least 1 message before it).
        for idx in (1..projection.messages.len()).rev() {
            if matches!(
                projection.messages[idx],
                AgentMessage::Model(Message::User(_))
            ) && projection::pending_calls(&projection.messages[..idx])?.is_empty()
            {
                let entry_id = projection.sources[idx].clone();
                let item_id = self
                    .tree
                    .entries
                    .iter()
                    .find(|e| e.id == entry_id)
                    .and_then(|e| e.item_ids.first().cloned())
                    .unwrap_or_else(|| entry_id.clone());
                return Ok((idx, entry_id, item_id));
            }
        }
        // Fallback: any safe complete boundary > 0.
        for idx in (1..projection.messages.len()).rev() {
            if !matches!(
                projection.messages[idx],
                AgentMessage::Model(Message::ToolResult(_))
            ) && projection::pending_calls(&projection.messages[..idx])?.is_empty()
            {
                let entry_id = projection.sources[idx].clone();
                let item_id = self
                    .tree
                    .entries
                    .iter()
                    .find(|e| e.id == entry_id)
                    .and_then(|e| e.item_ids.first().cloned())
                    .unwrap_or_else(|| entry_id.clone());
                return Ok((idx, entry_id, item_id));
            }
        }
        Err(SessionError::InvalidCompactionBoundary(
            "no valid compaction boundary exists in the active conversation".into(),
        ))
    }

    /// Collects active-path entries up to inclusive `from_item` for `fork_session`.
    pub fn resolve_fork_entries(
        &self,
        from_item: Option<&ItemId>,
    ) -> Result<Vec<SessionEntry>, SessionError> {
        let cursor = match from_item {
            Some(item_id) => self.resolve_boundary_entry(Some(item_id), true)?,
            None => {
                if let Some(cursor) = &self.tree.cursor {
                    let projected = self.tree.project(Some(cursor))?;
                    if !projection::pending_calls(&projected.messages)?.is_empty() {
                        return Err(SessionError::Invalid(
                            "cannot fork a session with unsettled tool calls".into(),
                        ));
                    }
                    Some(cursor.clone())
                } else {
                    None
                }
            }
        };
        let entries = self.tree.active_entries(cursor.as_ref())?;
        let mut forked = Vec::with_capacity(entries.len());
        let mut current_assistant_entry: Option<ItemId> = None;
        for entry in entries {
            let mut cloned = entry.clone();
            cloned.run_id = None;
            cloned.step_index = None;
            cloned.input_id = None;
            match &entry.message {
                AgentMessage::Model(Message::Assistant(_)) => {
                    current_assistant_entry = Some(entry.id.clone());
                }
                AgentMessage::Model(Message::ToolResult(res)) => {
                    if let Some(assistant_id) = &current_assistant_entry
                        && let Some(rec) = self
                            .call_records
                            .get(&(assistant_id.clone(), res.tool_call_id.clone()))
                    {
                        if cloned.tool_details.is_none() {
                            cloned.tool_details = rec.details.clone();
                        }
                        if cloned.approval_id.is_none() {
                            cloned.approval_id = rec.approval_id.clone();
                        }
                        if cloned.approval_outcome.is_none() {
                            cloned.approval_outcome = rec.approval_outcome;
                        }
                    }
                }
                _ => {}
            }
            forked.push(cloned);
        }
        Ok(forked)
    }

    pub fn declared_call(
        &self,
        run_id: &RunId,
        call: &rpi_ai::ToolCall,
    ) -> Result<ItemId, SessionError> {
        let projection = self.projection();
        let declared = projection
            .messages
            .iter()
            .zip(&projection.sources)
            .rev()
            .find_map(|(message, id)| match message {
                AgentMessage::Model(Message::Assistant(assistant)) => Some((assistant, id.clone())),
                _ => None,
            });
        if self.active.as_ref() == Some(run_id)
            && projection::pending_calls(&projection.messages)?.contains(&call.id)
            && let Some((assistant, id)) = declared
            && assistant.content.iter().any(|content| {
                matches!(content, AssistantContent::ToolCall(candidate) if candidate == call)
            })
        {
            return Ok(id);
        }
        Err(SessionError::Invalid(
            "no matching committed pending assistant call".into(),
        ))
    }

    pub fn validate(&self, fact: &Fact) -> Result<(), SessionError> {
        let invalid = |reason: &str| SessionError::Invalid(reason.into());
        match fact {
            Fact::Header { .. } => {
                if self.record_seq != Sequence::ZERO {
                    return Err(invalid("duplicate session header"));
                }
            }
            Fact::SessionMetadataUpdated { .. } => {
                if self.record_seq == Sequence::ZERO {
                    return Err(invalid("metadata update before session header"));
                }
            }
            Fact::RunAccepted {
                run_id,
                input,
                max_steps,
                ..
            } => {
                if self.active.is_some() || *max_steps == 0 || self.runs.contains_key(run_id) {
                    return Err(invalid("invalid run acceptance"));
                }
                validate_and_convert_input(input)?;
                if !projection::pending_calls(&self.projection().messages)?.is_empty() {
                    return Err(invalid("unpaired tool calls before new run"));
                }
            }
            Fact::RunStarted { run_id, .. } => {
                if self.active.as_ref() != Some(run_id)
                    || self
                        .runs
                        .get(run_id)
                        .is_none_or(|run| run.started_at.is_some() || run.settled.is_some())
                {
                    return Err(invalid("invalid run start"));
                }
            }
            Fact::StepStarted {
                run_id, step_index, ..
            } => {
                if self.active.as_ref() != Some(run_id) || *step_index == 0 {
                    return Err(invalid("invalid step start"));
                }
                let run = self
                    .runs
                    .get(run_id)
                    .ok_or_else(|| invalid("unknown run for step start"))?;
                if run.started_at.is_none() || run.steps.contains_key(step_index) {
                    return Err(invalid("duplicate or premature step start"));
                }
            }
            Fact::StepCompleted { summary } => {
                if self.active.as_ref() != Some(&summary.run_id) {
                    return Err(invalid("step completion does not match active run"));
                }
                let run = self
                    .runs
                    .get(&summary.run_id)
                    .ok_or_else(|| invalid("unknown run for step completion"))?;
                if !run.steps.contains_key(&summary.step_index) {
                    return Err(invalid("step completion without matching step start"));
                }
            }
            Fact::InputQueued {
                run_id,
                input,
                delivery,
            } => {
                if self.active.as_ref() != Some(run_id) || matches!(delivery, InputDelivery::Prompt)
                {
                    return Err(invalid("input does not belong to active run"));
                }
                validate_and_convert_input(input)?;
            }
            Fact::Entry { entry } => {
                if matches!(&entry.message, AgentMessage::Custom { kind, .. } if kind == "rpi.input")
                {
                    return Err(invalid(
                        "input transport envelopes must not be persisted as conversation entries",
                    ));
                }
                if self
                    .tree
                    .entries
                    .iter()
                    .any(|existing| existing.id == entry.id)
                {
                    return Err(invalid("duplicate entry identity"));
                }
                if entry.parent_id != self.tree.cursor || entry.run_id != self.active {
                    return Err(invalid("entry parent or run mismatch"));
                }
                if matches!(entry.message, AgentMessage::Model(_))
                    && entry.run_id.is_none()
                    && self.parent_session_id.is_none()
                {
                    return Err(invalid("model entries require an active run"));
                }
                if let Some(run_id) = &entry.run_id
                    && self
                        .runs
                        .get(run_id)
                        .is_none_or(|run| run.started_at.is_none())
                {
                    return Err(invalid("entry before run started"));
                }
                if let Some(id) = entry.input_id {
                    let input = self
                        .inputs
                        .iter()
                        .find(|input| input.id == id && !input.consumed)
                        .ok_or_else(|| invalid("missing or duplicate input materialization"))?;
                    let expected_content = validate_and_convert_input(&input.input)?;
                    let matches_content = matches!(
                        &entry.message,
                        AgentMessage::Model(Message::User(user)) if user.content == expected_content
                    );
                    if entry.run_id.as_ref() != Some(&input.run_id) || !matches_content {
                        return Err(invalid("materialized input differs from acceptance"));
                    }
                }
                let mut messages = self.projection().messages;
                messages.push(entry.message.clone());
                projection::pending_calls(&messages)?;
                let mut tree = self.tree.clone();
                tree.cursor = Some(entry.id.clone());
                tree.entries.push(entry.clone());
                tree.project(tree.cursor.as_ref())?;
            }
            Fact::BranchSelected { head_entry_id } => {
                if self.active.is_some()
                    || !projection::pending_calls(
                        &self.tree.project(head_entry_id.as_ref())?.messages,
                    )?
                    .is_empty()
                {
                    return Err(invalid("checkout must be idle at a complete tool boundary"));
                }
            }
            Fact::ApprovalRequested { entry_id, request } => {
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
                                    AssistantContent::ToolCall(call) => Some(call),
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
                    || request.cwd.is_empty()
                    || request.tool_name != call.name
                    || &self.declared_call(&request.run_id, &call)? != entry_id
                    || self.approvals.contains_key(&request.id)
                    || self.pending_approvals.values().any(|p| {
                        p.run_id == request.run_id
                            && self.approval_entry_ids.get(&p.id) == Some(entry_id)
                            && p.call_id == request.call_id
                    })
                    || self.was_started(&request.run_id, &request.call_id)
                    || self
                        .final_tools
                        .contains(&(request.run_id.clone(), request.call_id.clone()))
                {
                    return Err(invalid("invalid or duplicate approval request"));
                }
            }
            Fact::PermissionDecided {
                run_id,
                entry_id,
                call_id,
                approval_id,
                outcome,
                scope,
                ..
            } => {
                let undecided_call = self
                    .call_records
                    .get(&(entry_id.clone(), call_id.clone()))
                    .is_some_and(|rec| {
                        rec.run_id.as_ref() == Some(run_id) && !rec.started && rec.result.is_none()
                    });
                if self.active.as_ref() != Some(run_id)
                    || !undecided_call
                    || self.permissions.values().any(|(run, entry, call, _)| {
                        run == run_id && entry == entry_id && call == call_id
                    })
                {
                    return Err(invalid("permission decision has no undecided pending call"));
                }
                if let Some(id) = approval_id {
                    let pending = self
                        .pending_approvals
                        .get(id)
                        .ok_or_else(|| invalid("approval already resolved or unknown"))?;
                    if &pending.run_id != run_id
                        || self.approval_entry_ids.get(id) != Some(entry_id)
                        || &pending.call_id != call_id
                        || (scope.is_some() && scope != &pending.session_scope)
                    {
                        return Err(invalid("approval decision differs from pending request"));
                    }
                } else if self.pending_approvals.values().any(|p| {
                    &p.run_id == run_id
                        && self.approval_entry_ids.get(&p.id) == Some(entry_id)
                        && &p.call_id == call_id
                }) {
                    return Err(invalid("pending approval requires request identity"));
                }
                if scope.is_some() && *outcome != ApprovalOutcome::Allowed {
                    return Err(invalid("only allow decisions can grant scope"));
                }
            }
            Fact::ToolStarted {
                run_id,
                call,
                authorization_seq,
            } => {
                let entry_id = self.declared_call(run_id, call)?;
                if self.permissions.get(authorization_seq)
                    != Some(&(
                        run_id.clone(),
                        entry_id,
                        call.id.clone(),
                        ApprovalOutcome::Allowed,
                    ))
                    || self.consumed_permissions.contains(authorization_seq)
                {
                    return Err(invalid(
                        "tool start requires an unconsumed matching allow decision",
                    ));
                }
                let key = (run_id.clone(), call.id.clone());
                let projection = self.projection();
                let committed = projection
                    .messages
                    .iter()
                    .rev()
                    .find_map(|message| match message {
                        AgentMessage::Model(Message::Assistant(assistant)) => Some(assistant),
                        _ => None,
                    })
                    .is_some_and(|assistant| {
                        assistant.content.iter().any(|content| {
                            matches!(content, AssistantContent::ToolCall(candidate) if candidate == call)
                        })
                    });
                if self.active.as_ref() != Some(run_id)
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
                if self.active.as_ref() != Some(run_id)
                    || !projection::pending_calls(&self.projection().messages)?.contains(call_id)
                {
                    return Err(invalid("tool settlement without pending call"));
                }
                let key = (run_id.clone(), call_id.clone());
                if (*final_result && self.final_tools.contains(&key))
                    || (!*final_result
                        && (!self.started_tools.contains(&key) || self.raw_tools.contains(&key)))
                {
                    return Err(invalid(
                        "duplicate tool settlement or raw settlement without execution",
                    ));
                }
            }
            Fact::RunSettled { run } => {
                if self.active.as_ref() != Some(&run.id)
                    || !self.pending_approvals.is_empty()
                    || !projection::pending_calls(&self.projection().messages)?.is_empty()
                    || !run.status.is_terminal()
                {
                    return Err(invalid("invalid run settlement or incomplete tool batch"));
                }
            }
        }
        Ok(())
    }

    pub fn apply(&mut self, fact: Fact, timestamp: Timestamp) {
        self.updated_at = timestamp;
        match fact {
            Fact::Header {
                session_id,
                cwd,
                model,
                title,
                metadata,
                parent_session_id,
                created_at,
            } => {
                self.session_id = session_id;
                self.cwd = cwd;
                self.model = model;
                self.title = title;
                self.metadata = metadata;
                self.parent_session_id = parent_session_id;
                self.created_at = created_at.clone();
                self.updated_at = created_at;
            }
            Fact::SessionMetadataUpdated {
                title,
                metadata,
                archived_at,
                model,
                updated_at,
            } => {
                self.title = title;
                self.metadata = metadata;
                self.archived_at = archived_at;
                if let Some(model) = model {
                    self.model = model;
                }
                self.updated_at = updated_at;
            }
            Fact::RunAccepted {
                run_id,
                input,
                max_steps,
                created_at,
            } => {
                // Deterministically derive a single-line title from the first prompt when no
                // explicit title has been set, avoiding extra log records or LLM calls.
                if self.title.is_none() {
                    self.title = derive_auto_title(&input);
                }
                self.observe_run_id(&run_id);
                self.active = Some(run_id.clone());
                self.latest_run_id = Some(run_id.clone());
                self.run_order.push(run_id.clone());
                self.runs.insert(
                    run_id.clone(),
                    RunState {
                        id: run_id.clone(),
                        max_steps,
                        created_at,
                        started_at: None,
                        current_step_index: None,
                        step_count: 0,
                        steps: BTreeMap::new(),
                        usage: Usage::default(),
                        settled: None,
                    },
                );
                self.inputs.push(InputState {
                    run_id,
                    id: self.record_seq.value(),
                    delivery: InputDelivery::Prompt,
                    input,
                    consumed: false,
                });
            }
            Fact::RunStarted { run_id, started_at } => {
                let run = self.runs.get_mut(&run_id).expect("validated run");
                run.started_at = Some(started_at);
            }
            Fact::StepStarted {
                run_id,
                step_index,
                model_id,
                started_at,
            } => {
                let run = self.runs.get_mut(&run_id).expect("validated run");
                run.current_step_index = Some(step_index);
                run.step_count = run.step_count.max(step_index);
                run.steps.insert(
                    step_index,
                    StepSummary {
                        step_index,
                        run_id: run_id.clone(),
                        session_id: self.session_id.clone(),
                        status: StepStatus::InProgress,
                        model_id,
                        usage: Usage::default(),
                        finish_reason: None,
                        item_ids: Vec::new(),
                        retry_count: 0,
                        started_at,
                        completed_at: None,
                    },
                );
            }
            Fact::StepCompleted { summary } => {
                let run = self.runs.get_mut(&summary.run_id).expect("validated run");
                run.usage.accumulate(&summary.usage);
                self.usage.accumulate(&summary.usage);
                run.steps.insert(summary.step_index, summary);
            }
            Fact::InputQueued {
                run_id,
                input,
                delivery,
            } => {
                self.inputs.push(InputState {
                    run_id,
                    id: self.record_seq.value(),
                    delivery,
                    input,
                    consumed: false,
                });
            }
            Fact::Entry { entry } => {
                self.observe_item_id(&entry.id);
                for id in &entry.item_ids {
                    self.observe_item_id(id);
                }
                if let Some(input_id) = entry.input_id {
                    self.inputs
                        .iter_mut()
                        .find(|input| input.id == input_id)
                        .expect("validated input")
                        .consumed = true;
                }
                // Record item_ids on the active step if present.
                if let (Some(run_id), Some(step_index)) = (&entry.run_id, entry.step_index)
                    && let Some(run) = self.runs.get_mut(run_id)
                    && let Some(step) = run.steps.get_mut(&step_index)
                {
                    for id in &entry.item_ids {
                        if !step.item_ids.contains(id) {
                            step.item_ids.push(id.clone());
                        }
                    }
                }
                self.tree.cursor = Some(entry.id.clone());
                match &entry.message {
                    AgentMessage::Model(Message::Assistant(assistant)) => {
                        for (idx, content) in assistant.content.iter().enumerate() {
                            if let AssistantContent::ToolCall(call) = content {
                                let item_id = entry
                                    .item_ids
                                    .get(idx)
                                    .cloned()
                                    .unwrap_or_else(|| entry.id.clone());
                                let origin = entry
                                    .tool_origins
                                    .get(&call.id)
                                    .cloned()
                                    .unwrap_or(ToolOrigin::Dynamic);
                                self.call_records.insert(
                                    (entry.id.clone(), call.id.clone()),
                                    ToolCallRecord {
                                        entry_id: entry.id.clone(),
                                        run_id: entry.run_id.clone(),
                                        item_id,
                                        call_id: call.id.clone(),
                                        origin,
                                        started: false,
                                        result: None,
                                        details: None,
                                        approval_id: None,
                                        approval_outcome: None,
                                    },
                                );
                                self.latest_call_entry
                                    .insert(call.id.clone(), entry.id.clone());
                                if let Some(run_id) = &entry.run_id {
                                    let key = (run_id.clone(), call.id.clone());
                                    self.tools.remove(&key);
                                    self.started_tools.remove(&key);
                                    self.raw_tools.remove(&key);
                                    self.final_tools.remove(&key);
                                }
                            }
                        }
                    }
                    AgentMessage::Model(Message::ToolResult(result)) => {
                        // Also populate call_records for forked / imported entries where no
                        // ToolSettled record exists.
                        if let Some(assistant_entry_id) =
                            self.latest_call_entry.get(&result.tool_call_id).cloned()
                            && let Some(rec) = self
                                .call_records
                                .get_mut(&(assistant_entry_id, result.tool_call_id.clone()))
                        {
                            if rec.result.is_none() {
                                rec.result = Some(result.clone());
                            }
                            if rec.details.is_none() && entry.tool_details.is_some() {
                                rec.details = entry.tool_details.clone();
                            }
                            if rec.approval_id.is_none() && entry.approval_id.is_some() {
                                rec.approval_id = entry.approval_id.clone();
                            }
                            if rec.approval_outcome.is_none() && entry.approval_outcome.is_some() {
                                rec.approval_outcome = entry.approval_outcome;
                            }
                        }
                    }
                    _ => {}
                }
                self.tree.entries.push(entry);
            }
            Fact::BranchSelected { head_entry_id } => {
                self.tree.cursor = head_entry_id;
            }
            Fact::ApprovalRequested {
                entry_id,
                mut request,
            } => {
                if let Some(entry) = self.tree.entries.iter().find(|e| e.id == entry_id)
                    && let AgentMessage::Model(Message::Assistant(assistant)) = &entry.message
                    && let Some(call) = assistant.content.iter().find_map(|content| match content {
                        AssistantContent::ToolCall(call) if call.id == request.call_id => {
                            Some(call)
                        }
                        _ => None,
                    })
                {
                    request.arguments = call.arguments.clone();
                }
                if let Some(rec) = self
                    .call_records
                    .get_mut(&(entry_id.clone(), request.call_id.clone()))
                {
                    rec.approval_id = Some(request.id.clone());
                }
                self.approval_entry_ids.insert(request.id.clone(), entry_id);
                self.approval_order.push(request.id.clone());
                self.approvals.insert(request.id.clone(), request.clone());
                self.pending_approvals.insert(request.id.clone(), request);
            }
            Fact::PermissionDecided {
                run_id,
                entry_id,
                call_id,
                approval_id,
                outcome,
                ..
            } => {
                if let Some(id) = &approval_id {
                    self.pending_approvals.remove(id);
                    if let Some(req) = self.approvals.get_mut(id) {
                        req.status = ApprovalStatus::from(outcome);
                    }
                }
                if let Some(rec) = self
                    .call_records
                    .get_mut(&(entry_id.clone(), call_id.clone()))
                {
                    if approval_id.is_some() {
                        rec.approval_id = approval_id;
                    }
                    rec.approval_outcome = Some(outcome);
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
                if let Some(entry_id) = self.latest_call_entry.get(&call.id).cloned()
                    && let Some(rec) = self.call_records.get_mut(&(entry_id, call.id.clone()))
                {
                    rec.started = true;
                }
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
                if let Some(entry_id) = self.latest_call_entry.get(&call_id).cloned()
                    && let Some(rec) = self.call_records.get_mut(&(entry_id, call_id.clone()))
                {
                    rec.result = Some(result.clone());
                    rec.details = details;
                }
                self.final_tools.insert((run_id.clone(), call_id.clone()));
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
            Fact::RunSettled { run } => {
                let run_id = run.id.clone();
                if let Some(state) = self.runs.get_mut(&run_id) {
                    state.current_step_index = None;
                    state.settled = Some(run);
                }
                self.latest_run_id = Some(run_id);
                self.active = None;
            }
        }
    }

    pub fn input(&self, run_id: &RunId) -> Result<AgentMessage, SessionError> {
        if self.active.as_ref() != Some(run_id)
            || self
                .runs
                .get(run_id)
                .is_none_or(|run| run.started_at.is_some())
        {
            return Err(SessionError::Invalid(
                "run is not accepted and awaiting execution".into(),
            ));
        }
        let input = self
            .inputs
            .iter()
            .find(|input| &input.run_id == run_id)
            .expect("accepted input");
        Ok(input_message(input.id, input.delivery, input.input.clone()))
    }

    pub fn unconsumed_inputs(&self) -> Vec<Input> {
        self.inputs
            .iter()
            .filter(|input| !input.consumed)
            .map(|input| input.input.clone())
            .collect()
    }

    pub fn message_fact(
        &self,
        message: AgentMessage,
        preallocated_item_ids: &[ItemId],
        tool_origins: BTreeMap<String, ToolOrigin>,
        created_at: Timestamp,
        mut allocate: impl FnMut() -> ItemId,
    ) -> Result<Fact, SessionError> {
        let (message, input_id, delivery) = decode_input(message)?;
        let step_index = self
            .active
            .as_ref()
            .and_then(|run_id| self.current_step_index(run_id));
        let (id, item_ids, tool_details, approval_id, approval_outcome) = match &message {
            AgentMessage::Model(Message::Assistant(assistant)) => {
                let mut ids = Vec::with_capacity(assistant.content.len());
                for idx in 0..assistant.content.len() {
                    if let Some(pre) = preallocated_item_ids.get(idx) {
                        ids.push(pre.clone());
                    } else {
                        ids.push(allocate());
                    }
                }
                let entry_id = ids.last().cloned().unwrap_or_else(&mut allocate);
                (entry_id, ids, None, None, None)
            }
            AgentMessage::Model(Message::ToolResult(res)) => {
                let entry_id = allocate();
                let (details, apr_id, apr_outcome) = self
                    .latest_call_entry
                    .get(&res.tool_call_id)
                    .and_then(|eid| {
                        self.call_records
                            .get(&(eid.clone(), res.tool_call_id.clone()))
                    })
                    .map(|rec| {
                        (
                            rec.details.clone(),
                            rec.approval_id.clone(),
                            rec.approval_outcome,
                        )
                    })
                    .unwrap_or((None, None, None));
                (entry_id, Vec::new(), details, apr_id, apr_outcome)
            }
            _ => {
                let item_id = preallocated_item_ids
                    .first()
                    .cloned()
                    .unwrap_or_else(&mut allocate);
                (item_id.clone(), vec![item_id], None, None, None)
            }
        };
        Ok(Fact::Entry {
            entry: SessionEntry {
                id,
                parent_id: self.tree.cursor.clone(),
                message,
                run_id: self.active.clone(),
                step_index,
                delivery,
                input_id,
                item_ids,
                tool_origins,
                tool_details,
                approval_id,
                approval_outcome,
                created_at,
            },
        })
    }
}
