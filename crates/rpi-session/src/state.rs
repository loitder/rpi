//! Deterministic single-session state machine, crash recovery planner, and protocol projections.

use crate::{
    AssistantBlock, ContextPrunedEvent, EnvironmentSnapshot, HistoryNode, LogEvent, LogPayload,
    LogRecord, NodePayload, PruneTarget, RecordedToolCall, SessionHeader, SessionMeta, SessionTree,
    StepContextSummary, StoreError, StoredPart, ToolResultNode, ToolSettledEvent,
    identity::{item_id_for_number, parse_item_number, parse_run_number, run_id_for_number},
    record::{ArchiveUpdate, SCHEMA_VERSION, SessionMetadataPatch},
    tree::{pending_calls_in_slice, validate_compaction_against_effective},
};
use rpi_protocol::node::single_line_preview;
use rpi_protocol::{
    ApiErrorBody, ApprovalId, ApprovalRequest, ApprovalStatus, ApprovalStatusFilter, ArtifactId,
    ContentPart, IncompleteReason, InputDelivery, Item, ItemId, ItemStatus, ListMeta, ListPage,
    MessagePhase, ModelRef, RecoverySummary, RequiredAction, Run, RunId, RunStatus, Sequence,
    Session, SessionId, SessionOrigin, SessionStatus, SessionStorage, SessionTreeNode,
    SessionTreeView, SortOrder, StepStatus, StepSummary, Timestamp, TitleSource, ToolOrigin, Usage,
    WorkspaceIdentity,
};
use std::collections::{BTreeMap, BTreeSet};

const AUTO_TITLE_MAX_CHARS: usize = 60;
const DEFAULT_PAGE_LIMIT: usize = 50;
const MAX_PAGE_LIMIT: usize = 200;

/// Live runtime transient overlay combined with [`SessionState`] when building a [`Session`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveSessionOverlay {
    /// Whether an active in-memory owner currently holds this session open.
    pub loaded: bool,
    /// Storage lifecycle representation (`memory`, `draft`, or `persisted`).
    pub storage: SessionStorage,
    /// Current live session status.
    pub status: SessionStatus,
    /// Current ephemeral display event sequence number (`None` when unloaded).
    pub event_seq: Option<Sequence>,
    /// Number of active live event subscribers (`0` when unloaded).
    pub active_subscribers: usize,
    /// Most recent live error, if any.
    pub last_error: Option<ApiErrorBody>,
}

impl LiveSessionOverlay {
    /// Builds an overlay representing an unloaded, persisted-on-disk session.
    #[must_use]
    pub fn persisted(status: SessionStatus) -> Self {
        Self {
            loaded: false,
            storage: SessionStorage::Persisted,
            status,
            event_seq: None,
            active_subscribers: 0,
            last_error: None,
        }
    }
}

/// Filter, ordering, and pagination parameters for [`SessionState::query_items`] and `SessionStore::read_items`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ItemQuery {
    /// Restrict results to items belonging to one run.
    pub run_id: Option<RunId>,
    /// Restrict results to items belonging to one 1-based step index.
    pub step_index: Option<usize>,
    /// Sort order (`asc` by default).
    pub order: SortOrder,
    /// Opaque pagination cursor (`itm_*`).
    pub cursor: Option<String>,
    /// Maximum number of items to return (default 50, capped at 200).
    pub limit: Option<usize>,
}

/// Ordering and pagination parameters for [`SessionState::query_runs`] and `SessionStore::read_runs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunQuery {
    /// Sort order (`desc` by default, newest first).
    pub order: SortOrder,
    /// Opaque pagination cursor (`run_*`).
    pub cursor: Option<String>,
    /// Maximum number of runs to return (default 50, capped at 200).
    pub limit: Option<usize>,
}

impl Default for RunQuery {
    fn default() -> Self {
        Self {
            order: SortOrder::Desc,
            cursor: None,
            limit: None,
        }
    }
}

/// Filtering, ordering, and pagination parameters for [`SessionState::query_steps`] and `SessionStore::read_steps`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepQuery {
    /// Optional run filter (`run_*`). When omitted, steps across all runs are returned in chronological order.
    pub run_id: Option<RunId>,
    /// Sort order (`asc` by default, oldest first).
    pub order: SortOrder,
    /// Opaque pagination cursor formatted as `<runId>:<stepIndex>`.
    pub cursor: Option<String>,
    /// Maximum number of steps to return (default 50, capped at 200).
    pub limit: Option<usize>,
}

impl Default for StepQuery {
    fn default() -> Self {
        Self {
            run_id: None,
            order: SortOrder::Asc,
            cursor: None,
            limit: None,
        }
    }
}

/// Extracted consistent fork payload produced by [`SessionState::resolve_fork_snapshot`].
#[derive(Debug, Clone)]
pub(crate) struct ForkSnapshot {
    pub source_node_id: Option<ItemId>,
    pub nodes: Vec<HistoryNode>,
    pub baseline_env: Option<EnvironmentSnapshot>,
    pub latest_env: Option<EnvironmentSnapshot>,
    pub prunes: Vec<ContextPrunedEvent>,
    pub referenced_artifacts: Vec<ArtifactId>,
}

/// Immutable telemetry captured from the most recently completed model step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastStepTelemetry {
    /// Active branch `head` immediately before the step sent its model request (`None` on an empty tree).
    pub head_before: Option<ItemId>,
    /// Model profile identifier executed by the step.
    pub model_id: String,
    /// Authoritative token usage reported by the provider for the step.
    pub usage: Usage,
    /// UTC timestamp when the step completed.
    pub completed_at: Timestamp,
    /// Optional pre-step compiled context summary (including `prefix_hash`).
    pub context: Option<StepContextSummary>,
    /// Durable commit sequence number of the `StepCompleted` log record.
    pub record_seq: Sequence,
}

/// Unconsumed accepted/queued input tracked by [`SessionState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedInput {
    /// Owning active run identifier.
    pub run_id: RunId,
    /// Unique input correlation identifier.
    pub input_id: String,
    /// Delivery channel (`prompt`, `steer`, or `follow_up`).
    pub delivery: InputDelivery,
    /// Validated stored input parts.
    pub parts: Vec<StoredPart>,
    /// Whether this input has already been materialized as a `HistoryNode::User`.
    pub consumed: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct RunState {
    id: RunId,
    max_steps: usize,
    created_at: Timestamp,
    started_at: Option<Timestamp>,
    current_step_index: Option<usize>,
    step_count: usize,
    steps: BTreeMap<usize, StepSummary>,
    usage: Usage,
    settled: Option<Run>,
}

/// Tracked lifecycle of one tool call declared by a committed `AssistantNode`.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCallState {
    /// Owning `Assistant` tree node ID.
    pub node_id: ItemId,
    /// Owning run ID, if any.
    pub run_id: Option<RunId>,
    /// Projected `Item::ToolCall` identifier.
    pub item_id: ItemId,
    /// Tool call correlation identifier.
    pub call_id: String,
    /// Model-facing tool name.
    pub tool_name: String,
    /// Trusted registration provenance.
    pub origin: ToolOrigin,
    /// Whether `ToolStarted` was recorded.
    pub started: bool,
    /// Settled output content, once settled or committed.
    pub content: Option<String>,
    /// Whether settled output is an error.
    pub is_error: Option<bool>,
    /// Optional externalized output artifact ID.
    pub artifact_id: Option<ArtifactId>,
    /// Optional structured tool metadata.
    pub details: Option<serde_json::Map<String, serde_json::Value>>,
    /// Associated approval request ID, if any.
    pub approval_id: Option<ApprovalId>,
    /// Final approval outcome, if any.
    pub approval_outcome: Option<ApprovalStatus>,
}

/// Deterministic in-memory session state machine reduced from `events.jsonl` starting at `recordSeq="1"`.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionState {
    session_id: SessionId,
    cwd: String,
    workspace: WorkspaceIdentity,
    origin: SessionOrigin,
    model: ModelRef,
    title: Option<String>,
    title_source: Option<TitleSource>,
    metadata: BTreeMap<String, String>,
    created_at: Timestamp,
    updated_at: Timestamp,
    archived_at: Option<Timestamp>,
    record_seq: Sequence,
    usage: Usage,
    tree: SessionTree,
    prunes: Vec<ContextPrunedEvent>,
    env_snapshots: Vec<(Sequence, EnvironmentSnapshot)>,
    node_seqs: BTreeMap<ItemId, Sequence>,
    last_context_invalidation_seq: Option<Sequence>,
    last_step_telemetry: Option<LastStepTelemetry>,
    runs: BTreeMap<RunId, RunState>,
    run_order: Vec<RunId>,
    active_run: Option<RunId>,
    latest_run_id: Option<RunId>,
    inputs: Vec<QueuedInput>,
    call_records: BTreeMap<(ItemId, String), ToolCallState>,
    latest_call_node: BTreeMap<String, ItemId>,
    started_tools: BTreeSet<(RunId, String)>,
    raw_tools: BTreeSet<(RunId, String)>,
    final_tools: BTreeSet<(RunId, String)>,
    settled_tools: BTreeMap<(RunId, String), ToolSettledEvent>,
    pending_approvals: BTreeMap<ApprovalId, ApprovalRequest>,
    approvals: BTreeMap<ApprovalId, ApprovalRequest>,
    approval_order: Vec<ApprovalId>,
    approval_node_ids: BTreeMap<ApprovalId, ItemId>,
    permissions: BTreeMap<Sequence, (RunId, ItemId, String, ApprovalStatus)>,
    consumed_permissions: BTreeSet<Sequence>,
    next_run_num: u64,
    next_item_num: u64,
}

impl SessionState {
    /// Constructs an initialized state from a line-1 [`SessionHeader`] at `recordSeq = 1`.
    #[must_use]
    pub fn from_header(header: SessionHeader, timestamp: Timestamp) -> Self {
        let updated_at = header.created_at.clone();
        let mut state = Self {
            session_id: header.session_id,
            cwd: header.cwd,
            workspace: header.workspace,
            origin: header.origin,
            model: header.model,
            title: header.title,
            title_source: header.title_source,
            metadata: header.metadata,
            created_at: header.created_at,
            updated_at,
            archived_at: None,
            record_seq: Sequence::new(1),
            usage: Usage::default(),
            tree: SessionTree::default(),
            prunes: Vec::new(),
            env_snapshots: Vec::new(),
            node_seqs: BTreeMap::new(),
            last_context_invalidation_seq: None,
            last_step_telemetry: None,
            runs: BTreeMap::new(),
            run_order: Vec::new(),
            active_run: None,
            latest_run_id: None,
            inputs: Vec::new(),
            call_records: BTreeMap::new(),
            latest_call_node: BTreeMap::new(),
            started_tools: BTreeSet::new(),
            raw_tools: BTreeSet::new(),
            final_tools: BTreeSet::new(),
            settled_tools: BTreeMap::new(),
            pending_approvals: BTreeMap::new(),
            approvals: BTreeMap::new(),
            approval_order: Vec::new(),
            approval_node_ids: BTreeMap::new(),
            permissions: BTreeMap::new(),
            consumed_permissions: BTreeSet::new(),
            next_run_num: 1,
            next_item_num: 1,
        };
        if state.updated_at < timestamp {
            state.updated_at = timestamp;
        }
        state
    }

    /// Replays a complete validated sequence of Schema v4 [`LogRecord`]s into a [`SessionState`].
    ///
    /// # Errors
    /// Returns [`StoreError::Corrupt`] if line 1 is not a `Header`, if another `Header` appears
    /// after line 1, or if any event violates state-machine invariants.
    pub fn replay(records: Vec<LogRecord>) -> Result<Self, StoreError> {
        let mut iter = records.into_iter();
        let Some(first) = iter.next() else {
            return Err(StoreError::Corrupt {
                record_seq: 1,
                reason: "missing session header".into(),
            });
        };
        let header = match first.payload {
            LogPayload::Header(boxed) => match *boxed {
                crate::TaggedHeader::Header(header) => header,
            },
            LogPayload::Event(_) => {
                return Err(StoreError::Corrupt {
                    record_seq: 1,
                    reason: "first record must be a session header".into(),
                });
            }
        };
        let mut state = Self::from_header(header, first.timestamp);
        for record in iter {
            let seq = record.record_seq;
            let event = match record.payload {
                LogPayload::Event(event) => *event,
                LogPayload::Header(_) => {
                    return Err(StoreError::Corrupt {
                        record_seq: seq.value(),
                        reason: "duplicate session header".into(),
                    });
                }
            };
            state.validate(&event).map_err(|err| StoreError::Corrupt {
                record_seq: seq.value(),
                reason: err.to_string(),
            })?;
            state.apply(event, seq, record.timestamp);
        }
        Ok(state)
    }

    // -------------------------------------------------------------------------
    // Identity & Basic Accessors
    // -------------------------------------------------------------------------

    /// Stable session identity (`ses_*`).
    #[must_use]
    pub const fn session_id(&self) -> &SessionId {
        &self.session_id
    }

    /// Canonical working directory bound to this session.
    #[must_use]
    pub fn cwd(&self) -> &str {
        &self.cwd
    }

    /// Project identity and Git metadata.
    #[must_use]
    pub const fn workspace(&self) -> &WorkspaceIdentity {
        &self.workspace
    }

    /// Authoritative session origin (`user`, `fork`, or `subagent`).
    #[must_use]
    pub const fn origin(&self) -> &SessionOrigin {
        &self.origin
    }

    /// Currently bound model reference.
    #[must_use]
    pub const fn model(&self) -> &ModelRef {
        &self.model
    }

    /// Current display title, if any.
    #[must_use]
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// Provenance of [`Self::title`], if any.
    #[must_use]
    pub const fn title_source(&self) -> Option<TitleSource> {
        self.title_source
    }

    /// Arbitrary client key-value metadata.
    #[must_use]
    pub const fn metadata(&self) -> &BTreeMap<String, String> {
        &self.metadata
    }

    /// Current durable commit log sequence number.
    #[must_use]
    pub const fn record_seq(&self) -> Sequence {
        self.record_seq
    }

    /// Cumulative token usage across all completed steps.
    #[must_use]
    pub const fn usage(&self) -> Usage {
        self.usage
    }

    /// UTC creation timestamp.
    #[must_use]
    pub const fn created_at(&self) -> &Timestamp {
        &self.created_at
    }

    /// UTC last-updated timestamp.
    #[must_use]
    pub const fn updated_at(&self) -> &Timestamp {
        &self.updated_at
    }

    /// UTC archive timestamp, if archived.
    #[must_use]
    pub const fn archived_at(&self) -> Option<&Timestamp> {
        self.archived_at.as_ref()
    }

    // -------------------------------------------------------------------------
    // View 1: Session Summary & `meta.json`
    // -------------------------------------------------------------------------

    /// Projects View 1: authoritative [`Session`] snapshot combining persisted state with `live`.
    #[must_use]
    pub fn session_snapshot(&self, live: LiveSessionOverlay) -> Session {
        let effective_last_error = live.last_error.or_else(|| {
            self.latest_run_id
                .as_ref()
                .and_then(|id| self.runs.get(id))
                .and_then(|run| run.settled.as_ref())
                .and_then(|run| run.error.clone())
        });
        let active_items = self.active_items();
        let last_message_preview = self.compute_last_message_preview();
        Session {
            id: self.session_id.clone(),
            title: self.title.clone(),
            title_source: self.title_source,
            origin: self.origin.clone(),
            cwd: self.cwd.clone(),
            workspace: self.workspace.clone(),
            loaded: live.loaded,
            storage: live.storage,
            status: live.status,
            model: self.model.clone(),
            active_run_id: self.active_run.clone(),
            record_seq: self.record_seq,
            event_seq: live.event_seq,
            run_count: self.run_order.len() as u64,
            item_count: active_items.len() as u64,
            active_subscribers: live.active_subscribers,
            usage: self.usage,
            last_message_preview,
            metadata: self.metadata.clone(),
            last_error: effective_last_error,
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
            archived_at: self.archived_at.clone(),
        }
    }

    /// Projects a compact derived [`SessionMeta`] sidecar stamped with `events_len`.
    #[must_use]
    pub fn to_meta(&self, events_len: u64) -> SessionMeta {
        SessionMeta {
            schema_version: SCHEMA_VERSION,
            events_len,
            record_seq: self.record_seq,
            session_id: self.session_id.clone(),
            origin: self.origin.clone(),
            cwd: self.cwd.clone(),
            workspace: self.workspace.clone(),
            title: self.title.clone(),
            title_source: self.title_source,
            model: self.model.clone(),
            status: self.inferred_persisted_status(),
            run_count: self.run_order.len() as u64,
            item_count: self.active_items().len() as u64,
            usage: self.usage,
            last_message_preview: self.compute_last_message_preview(),
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
            archived_at: self.archived_at.clone(),
        }
    }

    // -------------------------------------------------------------------------
    // View 3 Inputs (for `rpi-harness` context compilation)
    // -------------------------------------------------------------------------

    /// Borrows the immutable [`SessionTree`].
    #[must_use]
    pub const fn tree(&self) -> &SessionTree {
        &self.tree
    }

    /// Returns chronological root-to-head nodes on the currently checked-out active branch.
    #[must_use]
    pub fn active_nodes(&self) -> Vec<&HistoryNode> {
        self.tree.active_nodes()
    }

    /// Returns effective retained nodes on the active branch after applying compaction checkpoints.
    #[must_use]
    pub fn effective_active_nodes(&self) -> Vec<&HistoryNode> {
        self.tree
            .effective_nodes_at(self.tree.head())
            .expect("validated session tree effective nodes")
    }

    /// Returns currently effective prune targets (those whose `anchor_node_id` lies on the active branch).
    #[must_use]
    pub fn effective_prunes(&self) -> BTreeMap<ItemId, &PruneTarget> {
        let active_ids = self.tree.active_node_ids();
        let mut effective = BTreeMap::new();
        for event in &self.prunes {
            if active_ids.contains(&event.anchor_node_id) {
                for target in &event.targets {
                    if active_ids.contains(&target.node_id) {
                        effective.insert(target.node_id.clone(), target);
                    }
                }
            }
        }
        effective
    }

    /// Returns the most recently committed [`EnvironmentSnapshot`], if any.
    #[must_use]
    pub fn latest_environment_snapshot(&self) -> Option<&EnvironmentSnapshot> {
        self.env_snapshots.last().map(|(_, env)| env)
    }

    /// Returns the frozen baseline [`EnvironmentSnapshot`] for the current active branch window.
    #[must_use]
    pub fn window_baseline_env(&self) -> Option<&EnvironmentSnapshot> {
        self.window_baseline_env_at(self.tree.head())
    }

    /// Returns the frozen baseline [`EnvironmentSnapshot`] for the conversation window ending at `head`.
    ///
    /// When the ancestor chain of `head` contains no [`NodePayload::Compaction`], returns the first
    /// recorded [`EnvironmentSnapshot`] so mid-session model switches never mutate historical
    /// prefixes. When a [`NodePayload::Compaction`] is present, returns the last snapshot committed
    /// at or before the latest compaction node on that ancestor chain (falling back to the first).
    #[must_use]
    pub fn window_baseline_env_at(&self, head: Option<&ItemId>) -> Option<&EnvironmentSnapshot> {
        let first_env = &self.env_snapshots.first()?.1;
        let resolved_head = match head {
            Some(id) => Some(self.tree.resolve_node_id(id)?),
            None => None,
        };
        let ancestors = self.tree.ancestors_of(resolved_head).ok()?;
        let latest_compaction = ancestors
            .iter()
            .rev()
            .find(|node| matches!(node.payload, NodePayload::Compaction(_)));
        let Some(comp_node) = latest_compaction else {
            return Some(first_env);
        };
        let Some(&comp_seq) = self.node_seqs.get(&comp_node.id) else {
            return Some(first_env);
        };
        self.env_snapshots
            .iter()
            .rev()
            .find(|(seq, _)| *seq <= comp_seq)
            .map(|(_, env)| env)
            .or(Some(first_env))
    }

    /// Returns immutable telemetry from the most recently completed model step, if any.
    #[must_use]
    pub const fn last_step_telemetry(&self) -> Option<&LastStepTelemetry> {
        self.last_step_telemetry.as_ref()
    }

    /// Returns `true` if a `ContextPruned`, `BranchSelected`, or `Compaction` history node
    /// was committed at a record sequence strictly greater than `seq`.
    #[must_use]
    pub fn has_context_invalidation_after(&self, seq: Sequence) -> bool {
        self.last_context_invalidation_seq
            .is_some_and(|inv_seq| inv_seq > seq)
    }

    // -------------------------------------------------------------------------
    // View 2: UI / Protocol Projections
    // -------------------------------------------------------------------------

    /// Projects all protocol [`Item`]s on the currently active branch in chronological order.
    #[must_use]
    pub fn active_items(&self) -> Vec<Item> {
        let mut items = Vec::new();
        for node in self.tree.active_nodes() {
            items.extend(self.project_node_items(node));
        }
        items
    }

    /// Projects a single [`HistoryNode`] into zero or more protocol [`Item`] cards.
    #[must_use]
    pub fn project_node_items(&self, node: &HistoryNode) -> Vec<Item> {
        match &node.payload {
            NodePayload::User(user) => {
                let content = user
                    .parts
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
                vec![Item::UserMessage {
                    id: node.id.clone(),
                    session_id: self.session_id.clone(),
                    run_id: node.run_id.clone(),
                    step_index: node.step_index,
                    status: ItemStatus::Completed,
                    delivery: user.delivery,
                    content,
                    created_at: node.created_at.clone(),
                }]
            }
            NodePayload::Assistant(assistant) => {
                let has_tool_calls = assistant
                    .content
                    .iter()
                    .any(|block| matches!(block, AssistantBlock::ToolCall { .. }));
                let phase = if has_tool_calls {
                    MessagePhase::Commentary
                } else {
                    MessagePhase::Final
                };
                let mut items = Vec::with_capacity(assistant.content.len());
                for (idx, block) in assistant.content.iter().enumerate() {
                    let id = assistant
                        .item_ids
                        .get(idx)
                        .cloned()
                        .unwrap_or_else(|| node.id.clone());
                    match block {
                        AssistantBlock::Text { text } => {
                            items.push(Item::AssistantMessage {
                                id,
                                session_id: self.session_id.clone(),
                                run_id: node.run_id.clone(),
                                step_index: node.step_index,
                                status: ItemStatus::Completed,
                                phase,
                                content: vec![ContentPart::text(text.clone())],
                                created_at: node.created_at.clone(),
                            });
                        }
                        AssistantBlock::Thinking { thinking, .. } => {
                            items.push(Item::Reasoning {
                                id,
                                session_id: self.session_id.clone(),
                                run_id: node.run_id.clone(),
                                step_index: node.step_index,
                                status: ItemStatus::Completed,
                                summary: None,
                                text: Some(thinking.clone()),
                                redacted: Some(false),
                                created_at: node.created_at.clone(),
                            });
                        }
                        AssistantBlock::RedactedThinking { .. } => {
                            items.push(Item::Reasoning {
                                id,
                                session_id: self.session_id.clone(),
                                run_id: node.run_id.clone(),
                                step_index: node.step_index,
                                status: ItemStatus::Completed,
                                summary: None,
                                text: None,
                                redacted: Some(true),
                                created_at: node.created_at.clone(),
                            });
                        }
                        AssistantBlock::ToolCall {
                            id: call_id,
                            name,
                            arguments,
                        } => {
                            items.push(self.project_tool_call(
                                node,
                                &assistant.tool_origins,
                                id,
                                call_id,
                                name,
                                arguments,
                            ));
                        }
                    }
                }
                items
            }
            // ToolResult nodes merge into their preceding ToolCall card in the UI view.
            NodePayload::ToolResult(_) => Vec::new(),
            NodePayload::Compaction(compaction) => vec![Item::Compaction {
                id: node.id.clone(),
                session_id: self.session_id.clone(),
                status: ItemStatus::Completed,
                summary: compaction.summary.clone(),
                retained_from_item_id: compaction.retained_from.clone(),
                created_at: node.created_at.clone(),
            }],
        }
    }

    /// Projects a single tool call inside an `Assistant` node into its authoritative [`Item::ToolCall`].
    #[must_use]
    pub fn build_tool_call_item(&self, node_id: &ItemId, call_id: &str) -> Option<Item> {
        let node = self.tree.get(node_id)?;
        let NodePayload::Assistant(assistant) = &node.payload else {
            return None;
        };
        let (idx, name, arguments) =
            assistant
                .content
                .iter()
                .enumerate()
                .find_map(|(i, block)| match block {
                    AssistantBlock::ToolCall {
                        id,
                        name,
                        arguments,
                    } if id == call_id => Some((i, name, arguments)),
                    _ => None,
                })?;
        let item_id = assistant
            .item_ids
            .get(idx)
            .cloned()
            .unwrap_or_else(|| node.id.clone());
        Some(self.project_tool_call(
            node,
            &assistant.tool_origins,
            item_id,
            call_id,
            name,
            arguments,
        ))
    }

    fn project_tool_call(
        &self,
        node: &HistoryNode,
        tool_origins: &BTreeMap<String, ToolOrigin>,
        item_id: ItemId,
        call_id: &str,
        tool_name: &str,
        arguments: &serde_json::Value,
    ) -> Item {
        let record = self
            .call_records
            .get(&(node.id.clone(), call_id.to_owned()));
        let origin = record
            .map(|r| r.origin.clone())
            .or_else(|| tool_origins.get(call_id).cloned())
            .unwrap_or(ToolOrigin::Dynamic);
        let pending_approval = self
            .pending_approvals
            .values()
            .find(|req| req.item_id == item_id && req.call_id == call_id);
        let approval_id = record
            .and_then(|r| r.approval_id.clone())
            .or_else(|| pending_approval.map(|req| req.id.clone()));
        let approval_outcome = record.and_then(|r| r.approval_outcome);
        let output = record
            .and_then(|r| r.content.as_ref())
            .map(|text| vec![ContentPart::text(text.clone())]);
        let artifact_id = record.and_then(|r| r.artifact_id.clone());
        let metadata = record.and_then(|r| r.details.clone());
        let is_error = record.and_then(|r| r.is_error);
        let status = if let Some(err_flag) = is_error {
            match approval_outcome {
                Some(ApprovalStatus::Denied) => ItemStatus::Denied,
                Some(ApprovalStatus::Cancelled) => ItemStatus::Cancelled,
                _ if err_flag => ItemStatus::Failed,
                _ => ItemStatus::Completed,
            }
        } else if pending_approval.is_some() {
            ItemStatus::AwaitingApproval
        } else {
            ItemStatus::InProgress
        };
        let args_map = arguments.as_object().cloned().unwrap_or_default();
        Item::ToolCall {
            id: item_id,
            session_id: self.session_id.clone(),
            run_id: node.run_id.clone(),
            step_index: node.step_index,
            status,
            call_id: call_id.to_owned(),
            tool_name: tool_name.to_owned(),
            origin,
            arguments: args_map,
            output,
            artifact_id,
            metadata,
            is_error,
            approval_id,
            approval_outcome,
            created_at: node.created_at.clone(),
        }
    }

    /// Queries paginated active-path protocol [`Item`]s.
    ///
    /// # Errors
    /// Fails with [`StoreError::Invalid`] for zero limit or [`StoreError::InvalidCursor`].
    pub fn query_items(&self, query: ItemQuery) -> Result<ListPage<Item>, StoreError> {
        let limit = resolve_limit(query.limit)?;
        let mut items = self.active_items();
        if let Some(run_id) = &query.run_id {
            items.retain(|item| item.run_id() == Some(run_id));
        }
        if let Some(step_index) = query.step_index {
            items.retain(|item| item.step_index() == Some(step_index));
        }
        if query.order == SortOrder::Desc {
            items.reverse();
        }
        let start = if let Some(cursor) = &query.cursor {
            let cursor_id: ItemId = cursor
                .parse()
                .map_err(|_| StoreError::InvalidCursor(format!("invalid item cursor: {cursor}")))?;
            let pos = items
                .iter()
                .position(|item| item.id() == &cursor_id)
                .ok_or_else(|| {
                    StoreError::InvalidCursor(format!("item cursor not found: {cursor}"))
                })?;
            pos + 1
        } else {
            0
        };
        let slice: Vec<Item> = items.into_iter().skip(start).take(limit + 1).collect();
        let has_more = slice.len() > limit;
        let data: Vec<Item> = slice.into_iter().take(limit).collect();
        let next_cursor = if has_more {
            data.last().map(|item| item.id().to_string())
        } else {
            None
        };
        Ok(ListPage {
            data,
            has_more,
            next_cursor,
            meta: Some(ListMeta {
                record_seq: Some(self.record_seq),
            }),
        })
    }

    /// Queries paginated [`Run`] snapshots (pass `is_cancelling = false` when offline).
    ///
    /// # Errors
    /// Fails with [`StoreError::Invalid`] for zero limit or [`StoreError::InvalidCursor`].
    pub fn query_runs(&self, query: RunQuery) -> Result<ListPage<Run>, StoreError> {
        self.query_runs_with_cancelling(query, false)
    }

    /// Queries paginated [`Run`] snapshots with an explicit live cancellation indicator.
    ///
    /// # Errors
    /// Fails with [`StoreError::Invalid`] for zero limit or [`StoreError::InvalidCursor`].
    pub fn query_runs_with_cancelling(
        &self,
        query: RunQuery,
        is_cancelling: bool,
    ) -> Result<ListPage<Run>, StoreError> {
        let limit = resolve_limit(query.limit)?;
        let mut runs: Vec<Run> = self
            .run_order
            .iter()
            .filter_map(|id| self.run_snapshot(id, is_cancelling))
            .collect();
        if query.order == SortOrder::Desc {
            runs.reverse();
        }
        let start = if let Some(cursor) = &query.cursor {
            let cursor_id: RunId = cursor
                .parse()
                .map_err(|_| StoreError::InvalidCursor(format!("invalid run cursor: {cursor}")))?;
            let pos = runs
                .iter()
                .position(|run| run.id == cursor_id)
                .ok_or_else(|| {
                    StoreError::InvalidCursor(format!("run cursor not found: {cursor}"))
                })?;
            pos + 1
        } else {
            0
        };
        let slice: Vec<Run> = runs.into_iter().skip(start).take(limit + 1).collect();
        let has_more = slice.len() > limit;
        let data: Vec<Run> = slice.into_iter().take(limit).collect();
        let next_cursor = if has_more {
            data.last().map(|run| run.id.to_string())
        } else {
            None
        };
        Ok(ListPage {
            data,
            has_more,
            next_cursor,
            meta: Some(ListMeta {
                record_seq: Some(self.record_seq),
            }),
        })
    }

    /// Queries paginated [`StepSummary`] records across the session or filtered to a single run.
    ///
    /// # Errors
    /// Fails with [`StoreError::UnknownRun`], [`StoreError::Invalid`], or [`StoreError::InvalidCursor`].
    pub fn query_steps(&self, query: StepQuery) -> Result<ListPage<StepSummary>, StoreError> {
        let mut steps: Vec<StepSummary> = if let Some(run_id) = &query.run_id {
            let run = self
                .runs
                .get(run_id)
                .ok_or_else(|| StoreError::UnknownRun(run_id.clone()))?;
            run.steps.values().cloned().collect()
        } else {
            let mut all = Vec::new();
            for run_id in &self.run_order {
                if let Some(run) = self.runs.get(run_id) {
                    all.extend(run.steps.values().cloned());
                }
            }
            all
        };
        if query.order == SortOrder::Desc {
            steps.reverse();
        }
        let limit = resolve_limit(query.limit)?;
        let start = if let Some(cursor) = &query.cursor {
            let (raw_run, raw_step) = cursor.split_once(':').ok_or_else(|| {
                StoreError::InvalidCursor(format!("invalid step cursor: {cursor}"))
            })?;
            let cursor_run: RunId = raw_run
                .parse()
                .map_err(|_| StoreError::InvalidCursor(format!("invalid step cursor: {cursor}")))?;
            let cursor_step: usize = raw_step.parse().ok().filter(|n| *n > 0).ok_or_else(|| {
                StoreError::InvalidCursor(format!("invalid step cursor: {cursor}"))
            })?;
            let pos = steps
                .iter()
                .position(|step| step.run_id == cursor_run && step.step_index == cursor_step)
                .ok_or_else(|| {
                    StoreError::InvalidCursor(format!("step cursor not found: {cursor}"))
                })?;
            pos + 1
        } else {
            0
        };
        let slice: Vec<StepSummary> = steps.into_iter().skip(start).take(limit + 1).collect();
        let has_more = slice.len() > limit;
        let data: Vec<StepSummary> = slice.into_iter().take(limit).collect();
        let next_cursor = if has_more {
            data.last()
                .map(|step| format!("{}:{}", step.run_id, step.step_index))
        } else {
            None
        };
        Ok(ListPage {
            data,
            has_more,
            next_cursor,
            meta: Some(ListMeta {
                record_seq: Some(self.record_seq),
            }),
        })
    }

    /// Projects the lightweight immutable conversation tree skeleton (`GET /v1/sessions/{id}/tree`).
    #[must_use]
    pub fn tree_view(&self) -> SessionTreeView {
        let active_ids = self.tree.active_node_ids();
        let nodes = self
            .tree
            .all_nodes()
            .into_iter()
            .map(|node| SessionTreeNode {
                id: node.id.clone(),
                parent_id: node.parent_id.clone(),
                kind: node.kind(),
                run_id: node.run_id.clone(),
                step_index: node.step_index,
                on_active_path: active_ids.contains(&node.id),
                checkoutable: self.resolve_boundary_node(Some(&node.id), false).is_ok(),
                created_at: node.created_at.clone(),
                preview: node.preview(),
            })
            .collect();
        SessionTreeView {
            session_id: self.session_id.clone(),
            head_id: self.tree.head().cloned(),
            record_seq: self.record_seq,
            nodes,
        }
    }

    /// Returns the authoritative immutable [`HistoryNode`] by node ID (or any projected child `ItemId`).
    ///
    /// # Errors
    /// Returns [`StoreError::UnknownItem`] if `node_id` does not match any tree node.
    pub fn get_node(&self, node_id: &ItemId) -> Result<&HistoryNode, StoreError> {
        let resolved = self
            .tree
            .resolve_node_id(node_id)
            .ok_or_else(|| StoreError::UnknownItem(node_id.clone()))?;
        self.tree
            .get(resolved)
            .ok_or_else(|| StoreError::UnknownItem(node_id.clone()))
    }

    // -------------------------------------------------------------------------
    // Execution & Sequence Queries
    // -------------------------------------------------------------------------

    /// Returns the next monotonic session-scoped [`RunId`].
    #[must_use]
    pub fn next_run_id(&self) -> RunId {
        run_id_for_number(self.next_run_num)
    }

    /// Returns the next monotonic numeric item counter (`itm_000001`, ...).
    #[must_use]
    pub const fn next_item_num(&self) -> u64 {
        self.next_item_num
    }

    /// Returns the active (unsettled) [`RunId`], if any.
    #[must_use]
    pub const fn active_run_id(&self) -> Option<&RunId> {
        self.active_run.as_ref()
    }

    /// Returns `true` if `run_id` exists in this session.
    #[must_use]
    pub fn has_run(&self, run_id: &RunId) -> bool {
        self.runs.contains_key(run_id)
    }

    /// Returns the current 1-based step index of `run_id`, if started.
    #[must_use]
    pub fn current_step_index(&self, run_id: &RunId) -> Option<usize> {
        self.runs.get(run_id).and_then(|run| run.current_step_index)
    }

    /// Returns `true` if `step_index` has started for `run_id`.
    #[must_use]
    pub fn step_started(&self, run_id: &RunId, step_index: usize) -> bool {
        self.runs
            .get(run_id)
            .is_some_and(|run| run.steps.contains_key(&step_index))
    }

    /// Returns any `InProgress` step summaries for `run_id`.
    #[must_use]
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

    /// Returns the settled [`Run`] for `run_id`, if already terminal.
    #[must_use]
    pub fn settled_run(&self, run_id: &RunId) -> Option<&Run> {
        self.runs.get(run_id).and_then(|run| run.settled.as_ref())
    }

    /// Returns the authoritative [`Run`] snapshot for `run_id`.
    #[must_use]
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
        let (status, required_action) = if is_cancelling && self.active_run.as_ref() == Some(run_id)
        {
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
            incomplete_reason: None,
            error: None,
            usage: state.usage,
            created_at: state.created_at.clone(),
            started_at: state.started_at.clone(),
            completed_at: None,
        })
    }

    /// Returns the most recent run snapshot, if any.
    #[must_use]
    pub fn latest_run(&self, is_cancelling: bool) -> Option<Run> {
        self.latest_run_id
            .as_ref()
            .and_then(|id| self.run_snapshot(id, is_cancelling))
    }

    /// Infers the durable [`SessionStatus`] from persisted facts (never includes transient states).
    #[must_use]
    pub fn inferred_persisted_status(&self) -> SessionStatus {
        if self.active_run.is_some() {
            if !self.pending_approvals.is_empty() {
                SessionStatus::RequiresAction
            } else {
                SessionStatus::Busy
            }
        } else {
            SessionStatus::Idle
        }
    }

    /// Returns all currently pending approval requests.
    #[must_use]
    pub fn pending_approvals(&self) -> Vec<ApprovalRequest> {
        self.pending_approvals.values().cloned().collect()
    }

    /// Lists pending or all approval requests recorded in this session.
    #[must_use]
    pub fn approvals_list(&self, filter: ApprovalStatusFilter) -> Vec<ApprovalRequest> {
        match filter {
            ApprovalStatusFilter::Pending => self.pending_approvals(),
            ApprovalStatusFilter::All => self
                .approval_order
                .iter()
                .filter_map(|id| self.approvals.get(id).cloned())
                .collect(),
        }
    }

    /// Looks up one approval request by ID.
    #[must_use]
    pub fn approval_by_id(&self, id: &ApprovalId) -> Option<ApprovalRequest> {
        self.approvals.get(id).cloned()
    }

    /// Returns the owning `Assistant` node ID for an approval request.
    #[must_use]
    pub fn approval_node_id(&self, id: &ApprovalId) -> Option<&ItemId> {
        self.approval_node_ids.get(id)
    }

    /// Returns `true` if `ToolStarted` has been committed for `(run_id, call_id)`.
    #[must_use]
    pub fn was_tool_started(&self, run_id: &RunId, call_id: &str) -> bool {
        self.started_tools
            .contains(&(run_id.clone(), call_id.to_owned()))
    }

    /// Returns the projected `Item::ToolCall` ID for `(node_id, call_id)`.
    #[must_use]
    pub fn tool_item_id(&self, node_id: &ItemId, call_id: &str) -> Option<ItemId> {
        self.call_records
            .get(&(node_id.clone(), call_id.to_owned()))
            .map(|rec| rec.item_id.clone())
    }

    /// Looks up the tracked [`ToolCallState`] for `(node_id, call_id)`.
    #[must_use]
    pub fn tool_call_state(&self, node_id: &ItemId, call_id: &str) -> Option<&ToolCallState> {
        self.call_records
            .get(&(node_id.clone(), call_id.to_owned()))
    }

    /// Returns the latest tracked [`ToolCallState`] for `(run_id, call_id)`.
    #[must_use]
    pub fn latest_tool_call_state(&self, run_id: &RunId, call_id: &str) -> Option<&ToolCallState> {
        self.call_records
            .values()
            .rev()
            .find(|rec| rec.run_id.as_ref() == Some(run_id) && rec.call_id == call_id)
    }

    /// Returns the settled final tool result event for `(run_id, call_id)`, if recorded.
    #[must_use]
    pub fn settled_tool(&self, run_id: &RunId, call_id: &str) -> Option<&ToolSettledEvent> {
        self.settled_tools
            .get(&(run_id.clone(), call_id.to_owned()))
    }

    /// Returns a recorded [`StepSummary`] for `(run_id, step_index)`, if started.
    #[must_use]
    pub fn step_summary(&self, run_id: &RunId, step_index: usize) -> Option<&StepSummary> {
        self.runs
            .get(run_id)
            .and_then(|run| run.steps.get(&step_index))
    }

    /// Validates and applies `event` onto a cloned state without mutating `self`.
    ///
    /// Useful for pre-commit checks such as verifying whether a candidate compaction fits within
    /// a byte or token budget before durably committing it.
    ///
    /// # Errors
    /// Returns [`StoreError::Invalid`] or [`StoreError::InvalidCompactionBoundary`] if `event`
    /// violates any state-machine invariant.
    pub fn simulate_event(&self, event: LogEvent) -> Result<Self, StoreError> {
        self.validate(&event)?;
        let next_seq = self
            .record_seq
            .checked_next()
            .ok_or_else(|| StoreError::Invalid("record sequence exhausted".into()))?;
        let mut cloned = self.clone();
        cloned.apply(event, next_seq, Timestamp::now_utc());
        Ok(cloned)
    }

    /// Returns the initial accepted prompt input for an accepted (not-yet-started) run.
    ///
    /// # Errors
    /// Returns [`StoreError::Invalid`] if `run_id` is not accepted and awaiting start.
    pub fn accepted_input(&self, run_id: &RunId) -> Result<&QueuedInput, StoreError> {
        if self.active_run.as_ref() != Some(run_id)
            || self
                .runs
                .get(run_id)
                .is_none_or(|run| run.started_at.is_some())
        {
            return Err(StoreError::Invalid(
                "run is not accepted and awaiting execution".into(),
            ));
        }
        self.inputs
            .iter()
            .find(|input| &input.run_id == run_id)
            .ok_or_else(|| StoreError::Invalid("missing accepted input for run".into()))
    }

    /// Looks up an unconsumed accepted or queued input by `input_id`.
    #[must_use]
    pub fn unconsumed_input(&self, input_id: &str) -> Option<&QueuedInput> {
        self.inputs
            .iter()
            .find(|input| input.input_id == input_id && !input.consumed)
    }

    /// Returns all unconsumed queued inputs across the session.
    #[must_use]
    pub fn unconsumed_inputs(&self) -> Vec<&QueuedInput> {
        self.inputs.iter().filter(|input| !input.consumed).collect()
    }

    /// Returns the owning `Assistant` node ID for a currently pending tool call in `run_id`.
    ///
    /// # Errors
    /// Returns [`StoreError::Invalid`] if no committed pending assistant call matches.
    pub fn declared_call(
        &self,
        run_id: &RunId,
        call: &RecordedToolCall,
    ) -> Result<ItemId, StoreError> {
        if self.active_run.as_ref() != Some(run_id) {
            return Err(StoreError::Invalid(
                "no matching active run for tool call".into(),
            ));
        }
        let active_nodes = self.tree.active_nodes();
        if !pending_calls_in_slice(&active_nodes)?.contains(&call.id) {
            return Err(StoreError::Invalid(
                "tool call is not pending on active branch".into(),
            ));
        }
        let declared = active_nodes
            .iter()
            .rev()
            .find_map(|node| match &node.payload {
                NodePayload::Assistant(assistant) => Some((node.id.clone(), assistant)),
                _ => None,
            });
        if let Some((node_id, assistant)) = declared
            && assistant.content.iter().any(|block| {
                matches!(
                    block,
                    AssistantBlock::ToolCall { id, name, arguments }
                        if id == &call.id && name == &call.name && arguments == &call.arguments
                )
            })
        {
            return Ok(node_id);
        }
        Err(StoreError::Invalid(
            "no matching committed pending assistant call".into(),
        ))
    }

    // -------------------------------------------------------------------------
    // Branch, Compaction & Fork Boundary Resolution
    // -------------------------------------------------------------------------

    /// Resolves a target [`ItemId`] (either a tree node ID or any projected UI child `ItemId`)
    /// to a valid complete-tool-batch tree head for `checkout` or `fork`.
    ///
    /// # Errors
    /// Returns [`StoreError::UnknownItem`] if `item_id` does not exist, or [`StoreError::Invalid`]
    /// if the node is off the active path (when `require_active_path`) or splits an incomplete
    /// tool batch.
    pub fn resolve_boundary_node(
        &self,
        item_id: Option<&ItemId>,
        require_active_path: bool,
    ) -> Result<Option<ItemId>, StoreError> {
        let Some(target_id) = item_id else {
            return Ok(None);
        };
        let active_ids = self.tree.active_node_ids();
        let node_id = self
            .tree
            .resolve_node_id(target_id)
            .ok_or_else(|| StoreError::UnknownItem(target_id.clone()))?
            .clone();
        let owner_node = self
            .tree
            .get(&node_id)
            .ok_or_else(|| StoreError::UnknownItem(target_id.clone()))?;

        if require_active_path && !active_ids.contains(&owner_node.id) {
            return Err(StoreError::Invalid(format!(
                "item {target_id} is not on the active conversation path"
            )));
        }

        // If targeting an Assistant node that issued tool calls, advance across its closing
        // ToolResult descendants so checkout/fork never lands inside an open tool batch.
        let mut target_head = owner_node.id.clone();
        if let NodePayload::Assistant(assistant) = &owner_node.payload {
            let expected_calls: Vec<&str> = assistant
                .content
                .iter()
                .filter_map(|block| match block {
                    AssistantBlock::ToolCall { id, .. } => Some(id.as_str()),
                    _ => None,
                })
                .collect();
            for call_id in expected_calls {
                let next_node = self
                    .tree
                    .children_of(Some(&target_head))
                    .iter()
                    .filter_map(|child_id| self.tree.get(child_id))
                    .filter(|child| {
                        matches!(
                            &child.payload,
                            NodePayload::ToolResult(res) if res.call_id == call_id
                        )
                    })
                    .max_by_key(|child| active_ids.contains(&child.id))
                    .ok_or_else(|| {
                        StoreError::Invalid(
                            "cannot select an incomplete tool call batch boundary".into(),
                        )
                    })?;
                target_head = next_node.id.clone();
            }
        }

        if !self.tree.pending_calls_at(Some(&target_head))?.is_empty() {
            return Err(StoreError::Invalid(
                "target item does not form a complete tool boundary".into(),
            ));
        }
        Ok(Some(target_head))
    }

    /// Resolves `(summarized_through, retained_from)` node IDs for manual or automatic compaction.
    ///
    /// # Errors
    /// Returns [`StoreError::UnknownItem`] or [`StoreError::InvalidCompactionBoundary`].
    pub fn resolve_compaction_boundary(
        &self,
        retained_from_item_id: Option<&ItemId>,
    ) -> Result<(ItemId, ItemId), StoreError> {
        let effective = self.tree.effective_nodes_at(self.tree.head())?;
        if let Some(target_item_id) = retained_from_item_id {
            let node_id = self
                .tree
                .resolve_node_id(target_item_id)
                .ok_or_else(|| StoreError::UnknownItem(target_item_id.clone()))?;
            let owner = self
                .tree
                .get(node_id)
                .ok_or_else(|| StoreError::UnknownItem(target_item_id.clone()))?;
            // Reject mid-assistant-message item IDs so we never split a multi-block assistant node.
            if let NodePayload::Assistant(assistant) = &owner.payload
                && !assistant.item_ids.is_empty()
                && target_item_id != &owner.id
                && assistant.item_ids.first() != Some(target_item_id)
            {
                return Err(StoreError::InvalidCompactionBoundary(format!(
                    "item {target_item_id} is inside a multi-block assistant node"
                )));
            }
            let retained_idx = effective
                .iter()
                .position(|node| node.id == owner.id)
                .ok_or_else(|| {
                    StoreError::InvalidCompactionBoundary(
                        "retention item is outside the active context".into(),
                    )
                })?;
            if retained_idx == 0 || !pending_calls_in_slice(&effective[..retained_idx])?.is_empty()
            {
                return Err(StoreError::InvalidCompactionBoundary(
                    "compaction must replace a non-empty complete prefix".into(),
                ));
            }
            return Ok((
                effective[retained_idx - 1].id.clone(),
                effective[retained_idx].id.clone(),
            ));
        }

        // Default boundary: retain from the latest safe User node with a non-empty prefix before it.
        for idx in (1..effective.len()).rev() {
            if matches!(effective[idx].payload, NodePayload::User(_))
                && pending_calls_in_slice(&effective[..idx])?.is_empty()
            {
                return Ok((effective[idx - 1].id.clone(), effective[idx].id.clone()));
            }
        }
        // Fallback: any safe non-ToolResult boundary > 0.
        for idx in (1..effective.len()).rev() {
            if !matches!(effective[idx].payload, NodePayload::ToolResult(_))
                && pending_calls_in_slice(&effective[..idx])?.is_empty()
            {
                return Ok((effective[idx - 1].id.clone(), effective[idx].id.clone()));
            }
        }
        Err(StoreError::InvalidCompactionBoundary(
            "no valid compaction boundary exists in the active conversation".into(),
        ))
    }

    /// Collects ancestor nodes, latest environment snapshot, effective prunes, and referenced
    /// artifacts needed to materialize an independent forked session.
    pub(crate) fn resolve_fork_snapshot(
        &self,
        from_item_id: Option<&ItemId>,
    ) -> Result<ForkSnapshot, StoreError> {
        let target_head = match from_item_id {
            Some(id) => self.resolve_boundary_node(Some(id), true)?,
            None => {
                if let Some(head) = self.tree.head() {
                    if !self.tree.pending_calls_at(Some(head))?.is_empty() {
                        return Err(StoreError::Invalid(
                            "cannot fork a session with unsettled tool calls".into(),
                        ));
                    }
                    Some(head.clone())
                } else {
                    None
                }
            }
        };

        let ancestors = self.tree.ancestors_of(target_head.as_ref())?;
        let ancestor_ids: BTreeSet<ItemId> = ancestors.iter().map(|n| n.id.clone()).collect();
        let mut nodes = Vec::with_capacity(ancestors.len());
        let mut artifact_set: BTreeSet<ArtifactId> = BTreeSet::new();
        let mut current_assistant_id: Option<ItemId> = None;

        for node in ancestors {
            let mut cloned = node.clone();
            cloned.run_id = None;
            cloned.step_index = None;
            match &mut cloned.payload {
                NodePayload::User(user) => {
                    user.input_id = None;
                }
                NodePayload::Assistant(_) => {
                    current_assistant_id = Some(cloned.id.clone());
                }
                NodePayload::ToolResult(result) => {
                    // Carry over approval & details from runtime call_records if not already embedded.
                    if let Some(assistant_id) = &current_assistant_id
                        && let Some(rec) = self
                            .call_records
                            .get(&(assistant_id.clone(), result.call_id.clone()))
                    {
                        if result.details.is_none() {
                            result.details = rec.details.clone();
                        }
                        if result.approval_id.is_none() {
                            result.approval_id = rec.approval_id.clone();
                        }
                        if result.approval_outcome.is_none() {
                            result.approval_outcome = rec.approval_outcome;
                        }
                    }
                }
                NodePayload::Compaction(_) => {}
            }
            for art in cloned.referenced_artifacts() {
                artifact_set.insert(art);
            }
            nodes.push(cloned);
        }

        let baseline_env = self.window_baseline_env_at(target_head.as_ref()).cloned();
        if let Some(env) = &baseline_env {
            artifact_set.insert(env.snapshot_artifact_id.clone());
        }
        let latest_env = self.latest_environment_snapshot().cloned();
        if let Some(env) = &latest_env {
            artifact_set.insert(env.snapshot_artifact_id.clone());
        }

        let prunes: Vec<ContextPrunedEvent> = self
            .prunes
            .iter()
            .filter(|evt| ancestor_ids.contains(&evt.anchor_node_id))
            .map(|evt| {
                let targets: Vec<PruneTarget> = evt
                    .targets
                    .iter()
                    .filter(|t| ancestor_ids.contains(&t.node_id))
                    .cloned()
                    .collect();
                for t in &targets {
                    if let Some(art) = &t.artifact_id {
                        artifact_set.insert(art.clone());
                    }
                }
                ContextPrunedEvent {
                    anchor_node_id: evt.anchor_node_id.clone(),
                    trigger: evt.trigger,
                    targets,
                }
            })
            .filter(|evt| !evt.targets.is_empty())
            .collect();

        Ok(ForkSnapshot {
            source_node_id: target_head,
            nodes,
            baseline_env,
            latest_env,
            prunes,
            referenced_artifacts: artifact_set.into_iter().collect(),
        })
    }

    // -------------------------------------------------------------------------
    // Logical Crash Recovery Planner (never replays tools)
    // -------------------------------------------------------------------------

    /// Computes deterministic recovery [`LogEvent`]s for any interrupted active run, pending
    /// approvals, or unsettled tool calls found when opening a persisted log.
    pub(crate) fn build_recovery_events(&self) -> (Vec<LogEvent>, RecoverySummary) {
        let Some(run_id) = self.active_run.clone() else {
            return (Vec::new(), RecoverySummary::default());
        };
        let mut events = Vec::new();
        let mut summary = RecoverySummary::default();
        let now = Timestamp::now_utc();
        let mut next_item = self.next_item_num;
        let mut head = self.tree.head().cloned();

        // 1. If the run was accepted but never started, emit RunStarted so ToolResult/RunSettled are valid.
        let run_started = self
            .runs
            .get(&run_id)
            .is_some_and(|run| run.started_at.is_some());
        if !run_started {
            events.push(LogEvent::RunStarted {
                run_id: run_id.clone(),
                started_at: now.clone(),
            });
        }

        // 2. Expire any pending approvals.
        let pending_approvals: Vec<ApprovalRequest> = self
            .pending_approvals
            .values()
            .filter(|req| req.run_id == run_id)
            .cloned()
            .collect();
        for req in pending_approvals {
            let Some(node_id) = self.approval_node_ids.get(&req.id).cloned() else {
                continue;
            };
            events.push(LogEvent::PermissionDecided(crate::PermissionDecidedEvent {
                run_id: run_id.clone(),
                node_id,
                item_id: req.item_id.clone(),
                call_id: req.call_id.clone(),
                approval_id: Some(req.id.clone()),
                outcome: ApprovalStatus::Expired,
                reason: "session closed before approval decision was received".into(),
                origin: req.origin.clone(),
                rule_id: req.rule_id.clone(),
                scope: None,
            }));
            summary.expired_approvals += 1;
        }

        // 3. Close any unsettled tool calls on the active path (reusing settled final outputs if any,
        //    otherwise synthesizing an interrupted error result — NEVER replaying tools).
        if let Ok(pending_calls) = self.tree.pending_calls_at(self.tree.head()) {
            let step_index = self.current_step_index(&run_id);
            for call_id in pending_calls {
                let rec = self.latest_tool_call_state(&run_id, &call_id);
                let tool_name = rec
                    .map(|r| r.tool_name.clone())
                    .unwrap_or_else(|| "unknown".into());
                let origin = rec.map(|r| r.origin.clone()).unwrap_or(ToolOrigin::Dynamic);
                let settled = self.settled_tools.get(&(run_id.clone(), call_id.clone()));
                let (content, is_error, artifact_id, details) = if let Some(s) = settled {
                    (
                        s.content.clone(),
                        s.is_error,
                        s.artifact_id.clone(),
                        s.details.clone(),
                    )
                } else {
                    let message = if self.was_tool_started(&run_id, &call_id) {
                        "interrupted execution: tool side effects are unknown; this call was not replayed"
                    } else {
                        "interrupted before tool execution; tool was not executed; this call was not replayed"
                    };
                    (message.into(), true, None, None)
                };
                let approval_id = rec.and_then(|r| r.approval_id.clone());
                let approval_outcome = rec.and_then(|r| r.approval_outcome).or_else(|| {
                    if approval_id.is_some() {
                        Some(ApprovalStatus::Expired)
                    } else {
                        None
                    }
                });
                let node_id = item_id_for_number(next_item);
                next_item = next_item.saturating_add(1);
                let node = HistoryNode {
                    id: node_id.clone(),
                    parent_id: head.clone(),
                    run_id: Some(run_id.clone()),
                    step_index,
                    created_at: now.clone(),
                    payload: NodePayload::ToolResult(ToolResultNode {
                        call_id,
                        tool_name,
                        origin,
                        content,
                        is_error,
                        truncated: false,
                        artifact_id,
                        original_bytes: None,
                        original_lines: None,
                        target_path: None,
                        details,
                        approval_id,
                        approval_outcome,
                        discovered_instructions: Vec::new(),
                    }),
                };
                head = Some(node_id);
                events.push(LogEvent::HistoryNode { node });
            }
        }

        // 4. Fail any InProgress steps.
        for mut step in self.unsettled_steps(&run_id) {
            step.status = StepStatus::Failed;
            step.completed_at = Some(now.clone());
            events.push(LogEvent::StepCompleted(crate::StepCompletedEvent {
                summary: step,
                head_before: self.tree.head().cloned(),
                context: None,
            }));
        }

        // 5. Settle the active run as Incomplete(Interrupted).
        let run_state = self.runs.get(&run_id).expect("active run exists");
        let settled_run = Run {
            id: run_id.clone(),
            session_id: self.session_id.clone(),
            status: RunStatus::Incomplete,
            max_steps: run_state.max_steps,
            step_count: run_state.step_count,
            current_step_index: None,
            required_action: None,
            output_text: None,
            incomplete_reason: Some(IncompleteReason::Interrupted),
            error: None,
            usage: run_state.usage,
            created_at: run_state.created_at.clone(),
            started_at: run_state.started_at.clone().or_else(|| Some(now.clone())),
            completed_at: Some(now),
        };
        events.push(LogEvent::RunSettled { run: settled_run });
        summary.interrupted_runs = 1;
        (events, summary)
    }

    // -------------------------------------------------------------------------
    // Deterministic State Machine: `validate` & `apply`
    // -------------------------------------------------------------------------

    /// Validates whether `event` is a legal state transition on top of the current state.
    ///
    /// # Errors
    /// Returns [`StoreError::Invalid`] or [`StoreError::InvalidCompactionBoundary`] if any
    /// state-machine invariant would be violated.
    pub fn validate(&self, event: &LogEvent) -> Result<(), StoreError> {
        let invalid = |reason: &str| StoreError::Invalid(reason.into());
        match event {
            LogEvent::SessionMetadataUpdated(_) | LogEvent::EnvironmentSnapshot(_) => {
                if self.record_seq == Sequence::ZERO {
                    return Err(invalid("event before session header"));
                }
            }
            LogEvent::RunAccepted(evt) => {
                if self.active_run.is_some()
                    || evt.max_steps == 0
                    || self.runs.contains_key(&evt.run_id)
                {
                    return Err(invalid("invalid run acceptance"));
                }
                validate_stored_parts(&evt.parts)?;
                if !self.tree.pending_calls_at(self.tree.head())?.is_empty() {
                    return Err(invalid("unpaired tool calls before new run"));
                }
            }
            LogEvent::RunStarted { run_id, .. } => {
                if self.active_run.as_ref() != Some(run_id)
                    || self
                        .runs
                        .get(run_id)
                        .is_none_or(|run| run.started_at.is_some() || run.settled.is_some())
                {
                    return Err(invalid("invalid run start"));
                }
            }
            LogEvent::StepStarted {
                run_id, step_index, ..
            } => {
                if self.active_run.as_ref() != Some(run_id) || *step_index == 0 {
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
            LogEvent::StepCompleted(evt) => {
                if self.active_run.as_ref() != Some(&evt.summary.run_id) {
                    return Err(invalid("step completion does not match active run"));
                }
                let run = self
                    .runs
                    .get(&evt.summary.run_id)
                    .ok_or_else(|| invalid("unknown run for step completion"))?;
                if !run.steps.contains_key(&evt.summary.step_index) {
                    return Err(invalid("step completion without matching step start"));
                }
            }
            LogEvent::InputQueued(evt) => {
                if self.active_run.as_ref() != Some(&evt.run_id)
                    || matches!(evt.delivery, InputDelivery::Prompt)
                    || evt.input_id.trim().is_empty()
                {
                    return Err(invalid("queued input does not belong to active run"));
                }
                validate_stored_parts(&evt.parts)?;
            }
            LogEvent::HistoryNode { node } => {
                if self.tree.contains_node(&node.id) {
                    return Err(invalid("duplicate history node identity"));
                }
                if node.parent_id.as_ref() != self.tree.head() {
                    return Err(invalid("history node parent does not match active head"));
                }
                if node.run_id != self.active_run {
                    return Err(invalid("history node run_id does not match active run"));
                }
                let is_forked = matches!(self.origin, SessionOrigin::Fork { .. });
                if !matches!(node.payload, NodePayload::Compaction(_))
                    && node.run_id.is_none()
                    && !is_forked
                {
                    return Err(invalid("conversation history nodes require an active run"));
                }
                if let Some(run_id) = &node.run_id
                    && self
                        .runs
                        .get(run_id)
                        .is_none_or(|run| run.started_at.is_none())
                {
                    return Err(invalid("history node before run started"));
                }
                if let NodePayload::User(user) = &node.payload {
                    validate_stored_parts(&user.parts)?;
                    if let Some(input_id) = &user.input_id {
                        let queued = self
                            .inputs
                            .iter()
                            .find(|input| &input.input_id == input_id && !input.consumed)
                            .ok_or_else(|| invalid("missing or duplicate input materialization"))?;
                        if node.run_id.as_ref() != Some(&queued.run_id)
                            || user.parts != queued.parts
                        {
                            return Err(invalid("materialized input differs from acceptance"));
                        }
                    }
                }
                if let NodePayload::Compaction(compaction) = &node.payload {
                    let effective = self.tree.effective_nodes_at(self.tree.head())?;
                    validate_compaction_against_effective(compaction, &effective)?;
                } else {
                    let mut active = self.tree.active_nodes();
                    active.push(node);
                    pending_calls_in_slice(&active)?;
                }
            }
            LogEvent::BranchSelected { head_node_id } => {
                if self.active_run.is_some() {
                    return Err(invalid("checkout requires an idle session"));
                }
                if !self
                    .tree
                    .pending_calls_at(head_node_id.as_ref())?
                    .is_empty()
                {
                    return Err(invalid(
                        "checkout target must be at a complete tool boundary",
                    ));
                }
                let _ = self.tree.effective_nodes_at(head_node_id.as_ref())?;
            }
            LogEvent::ContextPruned(evt) => {
                if !self.tree.contains_node(&evt.anchor_node_id) {
                    return Err(invalid("prune anchor node does not exist"));
                }
                for target in &evt.targets {
                    let Some(node) = self.tree.get(&target.node_id) else {
                        return Err(invalid("prune target node does not exist"));
                    };
                    if !matches!(&node.payload, NodePayload::ToolResult(r) if r.call_id == target.call_id)
                    {
                        return Err(invalid(
                            "prune target must reference a matching tool_result node",
                        ));
                    }
                }
            }
            LogEvent::ApprovalRequested { node_id, request } => {
                let Some(node) = self.tree.get(node_id) else {
                    return Err(invalid("approval node does not exist"));
                };
                let NodePayload::Assistant(assistant) = &node.payload else {
                    return Err(invalid("approval node must be an assistant node"));
                };
                let call = assistant
                    .content
                    .iter()
                    .find_map(|block| match block {
                        AssistantBlock::ToolCall {
                            id,
                            name,
                            arguments,
                        } if id == &request.call_id => Some(RecordedToolCall {
                            id: id.clone(),
                            name: name.clone(),
                            arguments: arguments.clone(),
                        }),
                        _ => None,
                    })
                    .ok_or_else(|| invalid("approval has no committed tool call"))?;
                if request.session_id != self.session_id
                    || request.cwd.is_empty()
                    || request.tool_name != call.name
                    || &self.declared_call(&request.run_id, &call)? != node_id
                    || self.approvals.contains_key(&request.id)
                    || self.pending_approvals.values().any(|p| {
                        p.run_id == request.run_id
                            && self.approval_node_ids.get(&p.id) == Some(node_id)
                            && p.call_id == request.call_id
                    })
                    || self.was_tool_started(&request.run_id, &request.call_id)
                    || self
                        .final_tools
                        .contains(&(request.run_id.clone(), request.call_id.clone()))
                {
                    return Err(invalid("invalid or duplicate approval request"));
                }
            }
            LogEvent::PermissionDecided(evt) => {
                let undecided_call = self
                    .call_records
                    .get(&(evt.node_id.clone(), evt.call_id.clone()))
                    .is_some_and(|rec| {
                        rec.run_id.as_ref() == Some(&evt.run_id)
                            && !rec.started
                            && rec.content.is_none()
                    });
                if self.active_run.as_ref() != Some(&evt.run_id)
                    || !undecided_call
                    || self.permissions.values().any(|(run, node, call, _)| {
                        run == &evt.run_id && node == &evt.node_id && call == &evt.call_id
                    })
                {
                    return Err(invalid("permission decision has no undecided pending call"));
                }
                if let Some(id) = &evt.approval_id {
                    let pending = self
                        .pending_approvals
                        .get(id)
                        .ok_or_else(|| invalid("approval already resolved or unknown"))?;
                    if pending.run_id != evt.run_id
                        || self.approval_node_ids.get(id) != Some(&evt.node_id)
                        || pending.call_id != evt.call_id
                        || (evt.scope.is_some() && evt.scope != pending.session_scope)
                    {
                        return Err(invalid("approval decision differs from pending request"));
                    }
                } else if self.pending_approvals.values().any(|p| {
                    p.run_id == evt.run_id
                        && self.approval_node_ids.get(&p.id) == Some(&evt.node_id)
                        && p.call_id == evt.call_id
                }) {
                    return Err(invalid("pending approval requires request identity"));
                }
                if evt.scope.is_some() && evt.outcome != ApprovalStatus::Allowed {
                    return Err(invalid("only allow decisions can grant scope"));
                }
            }
            LogEvent::ToolStarted {
                authorization_seq,
                run_id,
                call,
            } => {
                let node_id = self.declared_call(run_id, call)?;
                if self.permissions.get(authorization_seq)
                    != Some(&(
                        run_id.clone(),
                        node_id,
                        call.id.clone(),
                        ApprovalStatus::Allowed,
                    ))
                    || self.consumed_permissions.contains(authorization_seq)
                {
                    return Err(invalid(
                        "tool start requires an unconsumed matching allow decision",
                    ));
                }
                let key = (run_id.clone(), call.id.clone());
                if self.started_tools.contains(&key) || self.final_tools.contains(&key) {
                    return Err(invalid("duplicate tool start"));
                }
            }
            LogEvent::ToolSettled(evt) => {
                if self.active_run.as_ref() != Some(&evt.run_id)
                    || !self
                        .tree
                        .pending_calls_at(self.tree.head())?
                        .contains(&evt.call_id)
                {
                    return Err(invalid("tool settlement without pending call"));
                }
                let key = (evt.run_id.clone(), evt.call_id.clone());
                if (evt.final_result && self.final_tools.contains(&key))
                    || (!evt.final_result
                        && (!self.started_tools.contains(&key) || self.raw_tools.contains(&key)))
                {
                    return Err(invalid(
                        "duplicate tool settlement or raw settlement without execution",
                    ));
                }
            }
            LogEvent::RunSettled { run } => {
                if self.active_run.as_ref() != Some(&run.id)
                    || !self.pending_approvals.is_empty()
                    || !self.tree.pending_calls_at(self.tree.head())?.is_empty()
                    || !run.status.is_terminal()
                {
                    return Err(invalid("invalid run settlement or incomplete tool batch"));
                }
            }
        }
        Ok(())
    }

    /// Applies a pre-validated [`LogEvent`] at `record_seq` and `timestamp`.
    pub(crate) fn apply(&mut self, event: LogEvent, record_seq: Sequence, timestamp: Timestamp) {
        self.record_seq = record_seq;
        self.updated_at = timestamp.clone();
        match event {
            LogEvent::SessionMetadataUpdated(patch) => {
                self.apply_metadata_patch(patch);
            }
            LogEvent::EnvironmentSnapshot(snapshot) => {
                if let Some(branch) = &snapshot.runtime.git_branch {
                    self.workspace.git_branch = Some(branch.clone());
                }
                self.env_snapshots.push((record_seq, snapshot));
            }
            LogEvent::RunAccepted(evt) => {
                if self.title.is_none()
                    && let Some(fallback) = derive_fallback_title(&evt.parts)
                {
                    self.title = Some(fallback);
                    self.title_source = Some(TitleSource::Fallback);
                }
                self.observe_run_id(&evt.run_id);
                self.active_run = Some(evt.run_id.clone());
                self.latest_run_id = Some(evt.run_id.clone());
                self.run_order.push(evt.run_id.clone());
                self.runs.insert(
                    evt.run_id.clone(),
                    RunState {
                        id: evt.run_id.clone(),
                        max_steps: evt.max_steps,
                        created_at: evt.created_at,
                        started_at: None,
                        current_step_index: None,
                        step_count: 0,
                        steps: BTreeMap::new(),
                        usage: Usage::default(),
                        settled: None,
                    },
                );
                self.inputs.push(QueuedInput {
                    run_id: evt.run_id,
                    input_id: record_seq.to_string(),
                    delivery: InputDelivery::Prompt,
                    parts: evt.parts,
                    consumed: false,
                });
            }
            LogEvent::RunStarted { run_id, started_at } => {
                if let Some(run) = self.runs.get_mut(&run_id) {
                    run.started_at = Some(started_at);
                }
            }
            LogEvent::StepStarted {
                run_id,
                step_index,
                model_id,
                started_at,
            } => {
                if let Some(run) = self.runs.get_mut(&run_id) {
                    run.current_step_index = Some(step_index);
                    run.step_count = run.step_count.max(step_index);
                    run.steps.insert(
                        step_index,
                        StepSummary {
                            step_index,
                            run_id,
                            session_id: self.session_id.clone(),
                            status: StepStatus::InProgress,
                            model_id,
                            usage: Usage::default(),
                            finish_reason: None,
                            item_ids: Vec::new(),
                            retry_count: 0,
                            started_at,
                            completed_at: None,
                            model_duration_ms: None,
                            tool_duration_ms: None,
                            context: None,
                        },
                    );
                }
            }
            LogEvent::StepCompleted(evt) => {
                if let Some(run) = self.runs.get_mut(&evt.summary.run_id) {
                    run.usage.accumulate(&evt.summary.usage);
                    self.usage.accumulate(&evt.summary.usage);
                    let completed_at = evt
                        .summary
                        .completed_at
                        .clone()
                        .unwrap_or_else(|| timestamp.clone());
                    let mut summary = evt.summary;
                    // Backfill `summary.context` from older Schema v4 logs that only wrote `evt.context`.
                    if summary.context.is_none() {
                        summary.context.clone_from(&evt.context);
                    }
                    self.last_step_telemetry = Some(LastStepTelemetry {
                        head_before: evt.head_before,
                        model_id: summary.model_id.clone(),
                        usage: summary.usage,
                        completed_at,
                        context: evt.context.or_else(|| summary.context.clone()),
                        record_seq,
                    });
                    run.steps.insert(summary.step_index, summary);
                }
            }
            LogEvent::InputQueued(evt) => {
                self.inputs.push(QueuedInput {
                    run_id: evt.run_id,
                    input_id: evt.input_id,
                    delivery: evt.delivery,
                    parts: evt.parts,
                    consumed: false,
                });
            }
            LogEvent::HistoryNode { node } => {
                self.node_seqs.insert(node.id.clone(), record_seq);
                if matches!(node.payload, NodePayload::Compaction(_)) {
                    self.last_context_invalidation_seq = Some(record_seq);
                }
                self.observe_item_id(&node.id);
                for item_id in node.owned_item_ids() {
                    self.observe_item_id(&item_id);
                }
                if let NodePayload::User(user) = &node.payload {
                    if let Some(input_id) = &user.input_id
                        && let Some(queued) = self
                            .inputs
                            .iter_mut()
                            .find(|input| &input.input_id == input_id && !input.consumed)
                    {
                        queued.consumed = true;
                    }
                    if let Some(delta) = &user.env_delta
                        && let Some(branch) = &delta.git_branch
                    {
                        self.workspace.git_branch = Some(branch.clone());
                    }
                }
                if let (Some(run_id), Some(step_index)) = (&node.run_id, node.step_index)
                    && !matches!(node.payload, NodePayload::ToolResult(_))
                    && let Some(run) = self.runs.get_mut(run_id)
                    && let Some(step) = run.steps.get_mut(&step_index)
                {
                    for id in node.owned_item_ids() {
                        if !step.item_ids.contains(&id) {
                            step.item_ids.push(id);
                        }
                    }
                }
                match &node.payload {
                    NodePayload::Assistant(assistant) => {
                        for (idx, block) in assistant.content.iter().enumerate() {
                            if let AssistantBlock::ToolCall { id, name, .. } = block {
                                let item_id = assistant
                                    .item_ids
                                    .get(idx)
                                    .cloned()
                                    .unwrap_or_else(|| node.id.clone());
                                let origin = assistant
                                    .tool_origins
                                    .get(id)
                                    .cloned()
                                    .unwrap_or(ToolOrigin::Dynamic);
                                self.call_records.insert(
                                    (node.id.clone(), id.clone()),
                                    ToolCallState {
                                        node_id: node.id.clone(),
                                        run_id: node.run_id.clone(),
                                        item_id,
                                        call_id: id.clone(),
                                        tool_name: name.clone(),
                                        origin,
                                        started: false,
                                        content: None,
                                        is_error: None,
                                        artifact_id: None,
                                        details: None,
                                        approval_id: None,
                                        approval_outcome: None,
                                    },
                                );
                                self.latest_call_node.insert(id.clone(), node.id.clone());
                                if let Some(run_id) = &node.run_id {
                                    let key = (run_id.clone(), id.clone());
                                    self.settled_tools.remove(&key);
                                    self.started_tools.remove(&key);
                                    self.raw_tools.remove(&key);
                                    self.final_tools.remove(&key);
                                }
                            }
                        }
                    }
                    NodePayload::ToolResult(result) => {
                        // Single-tool steps commit HistoryNode::ToolResult directly without a
                        // separate ToolSettled event; mark the tool call finalized here too.
                        if let Some(run_id) = &node.run_id {
                            self.final_tools
                                .insert((run_id.clone(), result.call_id.clone()));
                        }
                        if let Some(assistant_node_id) =
                            self.latest_call_node.get(&result.call_id).cloned()
                            && let Some(rec) = self
                                .call_records
                                .get_mut(&(assistant_node_id, result.call_id.clone()))
                        {
                            rec.content = Some(result.content.clone());
                            rec.is_error = Some(result.is_error);
                            if result.artifact_id.is_some() {
                                rec.artifact_id = result.artifact_id.clone();
                            }
                            if result.details.is_some() {
                                rec.details = result.details.clone();
                            }
                            if result.approval_id.is_some() {
                                rec.approval_id = result.approval_id.clone();
                            }
                            if result.approval_outcome.is_some() {
                                rec.approval_outcome = result.approval_outcome;
                            }
                        }
                    }
                    NodePayload::User(_) | NodePayload::Compaction(_) => {}
                }
                self.tree.insert(node);
            }
            LogEvent::BranchSelected { head_node_id } => {
                self.tree.set_head(head_node_id);
                self.last_context_invalidation_seq = Some(record_seq);
            }
            LogEvent::ContextPruned(evt) => {
                self.prunes.push(evt);
                self.last_context_invalidation_seq = Some(record_seq);
            }
            LogEvent::ApprovalRequested {
                node_id,
                mut request,
            } => {
                if let Some(node) = self.tree.get(&node_id)
                    && let NodePayload::Assistant(assistant) = &node.payload
                    && let Some(arguments) =
                        assistant.content.iter().find_map(|block| match block {
                            AssistantBlock::ToolCall { id, arguments, .. }
                                if id == &request.call_id =>
                            {
                                Some(arguments)
                            }
                            _ => None,
                        })
                {
                    request.arguments = arguments.as_object().cloned().unwrap_or_default();
                }
                if let Some(rec) = self
                    .call_records
                    .get_mut(&(node_id.clone(), request.call_id.clone()))
                {
                    rec.approval_id = Some(request.id.clone());
                }
                self.approval_node_ids.insert(request.id.clone(), node_id);
                self.approval_order.push(request.id.clone());
                self.approvals.insert(request.id.clone(), request.clone());
                self.pending_approvals.insert(request.id.clone(), request);
            }
            LogEvent::PermissionDecided(evt) => {
                if let Some(id) = &evt.approval_id {
                    self.pending_approvals.remove(id);
                    if let Some(req) = self.approvals.get_mut(id) {
                        req.status = evt.outcome;
                    }
                }
                if let Some(rec) = self
                    .call_records
                    .get_mut(&(evt.node_id.clone(), evt.call_id.clone()))
                {
                    if evt.approval_id.is_some() {
                        rec.approval_id = evt.approval_id.clone();
                    }
                    rec.approval_outcome = Some(evt.outcome);
                }
                self.permissions.insert(
                    record_seq,
                    (evt.run_id, evt.node_id, evt.call_id, evt.outcome),
                );
            }
            LogEvent::ToolStarted {
                authorization_seq,
                run_id,
                call,
            } => {
                self.consumed_permissions.insert(authorization_seq);
                if let Some(node_id) = self.latest_call_node.get(&call.id).cloned()
                    && let Some(rec) = self.call_records.get_mut(&(node_id, call.id.clone()))
                {
                    rec.started = true;
                }
                self.started_tools.insert((run_id, call.id));
            }
            LogEvent::ToolSettled(evt) => {
                let key = (evt.run_id.clone(), evt.call_id.clone());
                if evt.final_result {
                    if let Some(node_id) = self.latest_call_node.get(&evt.call_id).cloned()
                        && let Some(rec) =
                            self.call_records.get_mut(&(node_id, evt.call_id.clone()))
                    {
                        rec.content = Some(evt.content.clone());
                        rec.is_error = Some(evt.is_error);
                        rec.artifact_id = evt.artifact_id.clone();
                        rec.details = evt.details.clone();
                    }
                    self.final_tools.insert(key.clone());
                    self.settled_tools.insert(key, evt);
                } else {
                    self.raw_tools.insert(key);
                }
            }
            LogEvent::RunSettled { run } => {
                let run_id = run.id.clone();
                if let Some(state) = self.runs.get_mut(&run_id) {
                    state.current_step_index = None;
                    state.settled = Some(run);
                }
                self.latest_run_id = Some(run_id);
                self.active_run = None;
            }
        }
    }

    fn apply_metadata_patch(&mut self, patch: SessionMetadataPatch) {
        if let Some(title_update) = patch.title {
            // Never let an automatic or fallback title overwrite a user-chosen title.
            let blocked_by_user_title = self.title_source == Some(TitleSource::User)
                && title_update.source != TitleSource::User;
            if !blocked_by_user_title {
                self.title = Some(title_update.value);
                self.title_source = Some(title_update.source);
            }
        }
        if let Some(metadata) = patch.metadata {
            self.metadata = metadata;
        }
        if let Some(archive) = patch.archive {
            match archive {
                ArchiveUpdate::Archive { at } => {
                    self.archived_at = Some(self.archived_at.clone().unwrap_or(at));
                }
                ArchiveUpdate::Unarchive => {
                    self.archived_at = None;
                }
            }
        }
        if let Some(model) = patch.model {
            self.model = model;
        }
        self.updated_at = patch.updated_at;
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

    fn compute_last_message_preview(&self) -> Option<String> {
        for node in self.tree.active_nodes().into_iter().rev() {
            if let Some(preview) = node.preview() {
                return Some(preview);
            }
        }
        None
    }
}

fn validate_stored_parts(parts: &[StoredPart]) -> Result<(), StoreError> {
    let has_content = parts.iter().any(|part| match part {
        StoredPart::Text { text } => !text.trim().is_empty(),
        StoredPart::Image { .. } | StoredPart::File { .. } => true,
    });
    if !has_content {
        return Err(StoreError::Invalid(
            "input parts must contain non-blank text or attachment".into(),
        ));
    }
    Ok(())
}

fn derive_fallback_title(parts: &[StoredPart]) -> Option<String> {
    let mut combined = String::new();
    for part in parts {
        if let StoredPart::Text { text } = part {
            if !combined.is_empty() && !text.is_empty() {
                combined.push(' ');
            }
            combined.push_str(text);
        }
    }
    let title = single_line_preview(&combined, AUTO_TITLE_MAX_CHARS);
    (!title.is_empty()).then_some(title)
}

pub(crate) fn resolve_limit(limit: Option<usize>) -> Result<usize, StoreError> {
    match limit {
        Some(0) => Err(StoreError::Invalid("limit must be positive".into())),
        Some(n) => Ok(n.min(MAX_PAGE_LIMIT)),
        None => Ok(DEFAULT_PAGE_LIMIT),
    }
}
