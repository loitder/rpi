//! Schema v4 JSONL log record envelope (`Header` + 15 appendable `LogEvent` variants).

use crate::{HistoryNode, StoreError, StoredPart};
use rpi_protocol::{
    ApprovalId, ApprovalOutcome, ApprovalRequest, ApprovalScope, ArtifactId, ContextTrigger,
    InputDelivery, ItemId, ResourceEntry, Run, RunId, Sequence, SessionId, SessionModelRef,
    SessionOrigin, StepSummary, Timestamp, TitleSource, ToolDeclaration, ToolOrigin,
    WorkspaceIdentity,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Authoritative Schema v4 version number written into every `events.jsonl` line and `meta.json`.
pub const SCHEMA_VERSION: u32 = 4;

/// Single NDJSON line written to `ses_*/events.jsonl` (all fields `camelCase`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogRecord {
    /// Fixed Schema v4 version discriminator.
    pub schema_version: u32,
    /// Strictly contiguous 1-based persistence sequence number (serialized as base-10 string).
    pub record_seq: Sequence,
    /// UTC timestamp when this record was committed.
    pub timestamp: Timestamp,
    /// Flattened payload: line 1 is `Header`, lines 2..N are one of 15 `LogEvent` variants.
    #[serde(flatten)]
    pub payload: LogPayload,
}

impl LogRecord {
    /// Decodes and validates a single JSONL line at expected 1-based `expected_seq`.
    ///
    /// # Errors
    /// Returns [`StoreError::UnsupportedSchemaVersion`] if the line's `schemaVersion` differs
    /// from [`SCHEMA_VERSION`], or [`StoreError::Corrupt`] on JSON syntax or sequence errors.
    pub fn decode(line: &[u8], expected_seq: u64) -> Result<Self, StoreError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct VersionProbe {
            #[serde(default)]
            schema_version: Option<u32>,
            #[serde(default, rename = "schema_version")]
            legacy_schema_version: Option<u32>,
        }

        if let Ok(probe) = serde_json::from_slice::<VersionProbe>(line)
            && let Some(found) = probe.schema_version.or(probe.legacy_schema_version)
            && found != SCHEMA_VERSION
        {
            return Err(StoreError::UnsupportedSchemaVersion {
                found,
                expected: SCHEMA_VERSION,
            });
        }

        let record: Self = serde_json::from_slice(line).map_err(|source| StoreError::Corrupt {
            record_seq: expected_seq,
            reason: source.to_string(),
        })?;
        if record.schema_version != SCHEMA_VERSION {
            return Err(StoreError::UnsupportedSchemaVersion {
                found: record.schema_version,
                expected: SCHEMA_VERSION,
            });
        }
        if record.record_seq.value() != expected_seq {
            return Err(StoreError::Corrupt {
                record_seq: expected_seq,
                reason: format!(
                    "noncontiguous recordSeq: found {}, expected {expected_seq}",
                    record.record_seq
                ),
            });
        }
        Ok(record)
    }

    /// Serializes this record into a single compact NDJSON line terminated with `\n`.
    ///
    /// # Errors
    /// Returns [`StoreError::Invalid`] if JSON serialization fails.
    pub fn encode(&self) -> Result<Vec<u8>, StoreError> {
        let mut bytes =
            serde_json::to_vec(self).map_err(|source| StoreError::Invalid(source.to_string()))?;
        bytes.push(b'\n');
        Ok(bytes)
    }
}

/// Discriminated line payload: line 1 is [`LogPayload::Header`], lines 2..N are [`LogPayload::Event`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum LogPayload {
    /// Immutable line-1 session header (`"type": "header"`), written exclusively by `SessionLog`.
    Header(Box<TaggedHeader>),
    /// One of the 15 appendable [`LogEvent`] variants.
    Event(Box<LogEvent>),
}

/// Wrapper ensuring line-1 [`SessionHeader`] serializes with `"type": "header"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TaggedHeader {
    /// Immutable opening header record for a session log.
    Header(SessionHeader),
}

/// All 15 appendable Schema v4 log events accepted by `SessionLog::commit`.
///
/// `Header` is intentionally excluded at the type level so callers can never append a second
/// header to a live log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LogEvent {
    // --- A. Metadata & Environment (2 appendable; line-1 Header is exclusive to SessionLog) ---
    /// Precise tri-state update for session title, metadata, archive status, or bound model.
    SessionMetadataUpdated(SessionMetadataPatch),
    /// Effective model window, runtime environment, and artifact reference to `FrozenEnvironment`.
    EnvironmentSnapshot(EnvironmentSnapshot),

    // --- B. Conversation Tree (2) ---
    /// Appends one strongly typed immutable [`HistoryNode`] to the conversation tree.
    HistoryNode {
        /// Immutable tree node payload.
        node: HistoryNode,
    },
    /// Moves the active branch `head` pointer (`checkout`).
    #[serde(rename_all = "camelCase")]
    BranchSelected {
        /// Target branch head node ID, or `None` to select an empty context.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        head_node_id: Option<ItemId>,
    },

    // --- C. Context Governance (1) ---
    /// Orthogonal prune marker (not inserted into the tree; invalidated if `checkout` rewinds
    /// before `anchor_node_id`).
    ContextPruned(ContextPrunedEvent),

    // --- D. Execution & Approval Journal (10) ---
    /// Run durably accepted before execution starts.
    RunAccepted(RunAcceptedEvent),
    /// Run began active execution.
    #[serde(rename_all = "camelCase")]
    RunStarted {
        /// Accepted run identifier.
        run_id: RunId,
        /// UTC start timestamp.
        started_at: Timestamp,
    },
    /// Run reached a terminal state.
    RunSettled {
        /// Authoritative terminal [`Run`] snapshot.
        run: Run,
    },
    /// Mid-run `steer` or `follow_up` input durably queued for an active run.
    InputQueued(InputQueuedEvent),
    /// One-based model step began inference.
    #[serde(rename_all = "camelCase")]
    StepStarted {
        /// Owning run identifier.
        run_id: RunId,
        /// One-based step index.
        step_index: usize,
        /// Model profile identifier invoked for this step.
        model_id: String,
        /// UTC start timestamp.
        started_at: Timestamp,
    },
    /// One-based step completed with authoritative usage and optional pre-step context summary.
    StepCompleted(StepCompletedEvent),
    /// Approval barrier durably recorded before tool execution.
    #[serde(rename_all = "camelCase")]
    ApprovalRequested {
        /// Owning [`HistoryNode`] (`Assistant`) identifier.
        node_id: ItemId,
        /// Pending approval request (arguments stripped on disk and rebuilt from `AssistantNode`).
        #[serde(serialize_with = "serialize_request_without_args")]
        request: ApprovalRequest,
    },
    /// Permission decision (policy or human approval reply) durably recorded.
    PermissionDecided(PermissionDecidedEvent),
    /// Authorized tool execution began.
    #[serde(rename_all = "camelCase")]
    ToolStarted {
        /// Sequence number of the matching `PermissionDecided` record.
        authorization_seq: Sequence,
        /// Owning run identifier.
        run_id: RunId,
        /// Pure-data tool call snapshot (zero `rpi-ai` dependency).
        call: RecordedToolCall,
    },
    /// Parallel multi-tool intermediate settlement for crash recovery; single-tool steps may commit
    /// `HistoryNode::ToolResult` directly without writing `ToolSettled`.
    ToolSettled(ToolSettledEvent),
}

/// Line-1 immutable session opening header (written exclusively by `SessionLog`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionHeader {
    /// Stable session identity (`ses_*`).
    pub session_id: SessionId,
    /// Canonical working directory bound to this session (single source of truth for `cwd`).
    pub cwd: String,
    /// Project identity and Git metadata orthogonal to `cwd`.
    pub workspace: WorkspaceIdentity,
    /// Authoritative session origin (`user`, `fork`, or `subagent`).
    #[serde(default)]
    pub origin: SessionOrigin,
    /// Initial model reference bound to this session.
    pub model: SessionModelRef,
    /// Optional initial title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Provenance of [`Self::title`], when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_source: Option<TitleSource>,
    /// Optional initial key-value metadata.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
    /// UTC creation timestamp.
    pub created_at: Timestamp,
}

/// Atomic title value + provenance pair inside [`SessionMetadataPatch`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TitleUpdate {
    /// New title text.
    pub value: String,
    /// Provenance of the title (`fallback`, `auto`, or `user`).
    pub source: TitleSource,
}

/// Explicit archive state transition inside [`SessionMetadataPatch`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ArchiveUpdate {
    /// Mark the session archived at UTC timestamp `at`.
    Archive {
        /// Archive timestamp.
        at: Timestamp,
    },
    /// Clear archive status.
    Unarchive,
}

/// Precise tri-state session metadata patch committed via [`LogEvent::SessionMetadataUpdated`].
///
/// Omitted (`None`) fields leave the existing value untouched; `Some(empty_map)` explicitly clears
/// metadata, and `ArchiveUpdate::Unarchive` explicitly unarchives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionMetadataPatch {
    /// Optional title + provenance update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<TitleUpdate>,
    /// Optional full replacement of client metadata map (`Some(BTreeMap::new())` clears it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<BTreeMap<String, String>>,
    /// Optional archive / unarchive transition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive: Option<ArchiveUpdate>,
    /// Optional bound model switch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<SessionModelRef>,
    /// UTC timestamp when this patch was applied.
    pub updated_at: Timestamp,
}

/// Lightweight environment snapshot event pointing to a frozen artifact in `artifacts/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentSnapshot {
    /// Active model window limits.
    pub model: ModelWindowSnapshot,
    /// Runtime host/sandbox environment summary.
    pub runtime: RuntimeEnvSnapshot,
    /// Reference to the externalized [`FrozenEnvironment`] JSON artifact.
    pub snapshot_artifact_id: ArtifactId,
    /// Number of loaded instruction files.
    pub instruction_count: usize,
    /// Number of discovered skills.
    pub skill_count: usize,
    /// Number of registered tools.
    pub tool_count: usize,
}

/// Full frozen environment stored in `artifacts/<snapshotArtifactId>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrozenEnvironment {
    /// Base system prompt text.
    pub base_system_prompt: String,
    /// Loaded instruction files with their verbatim contents.
    #[serde(default)]
    pub instructions: Vec<InstructionEntry>,
    /// Discovered workspace skills.
    #[serde(default)]
    pub skills: Vec<ResourceEntry>,
    /// Deterministically sorted tool declarations (including JSON Schemas).
    #[serde(default)]
    pub tools: Vec<ToolDeclaration>,
}

/// One loaded instruction file entry stored inside [`FrozenEnvironment`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstructionEntry {
    /// Source file path.
    pub path: String,
    /// Full UTF-8 contents of the instruction file.
    pub content: String,
    /// SHA-256 hex digest of [`Self::content`].
    pub sha256: String,
}

/// Model window capacity snapshot recorded in [`EnvironmentSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelWindowSnapshot {
    /// Model profile identifier.
    pub id: String,
    /// Total context window size in tokens.
    pub context_window: u64,
    /// Maximum output tokens per step.
    pub max_output_tokens: u64,
}

/// Runtime host and sandbox summary recorded in [`EnvironmentSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeEnvSnapshot {
    /// Operating system and architecture summary.
    pub os: String,
    /// Active login/execution shell path.
    pub shell: String,
    /// Active permission mode label.
    pub permission_mode: String,
    /// Active OS sandbox description.
    pub sandbox: String,
    /// Git branch observed when the snapshot was captured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
}

/// Orthogonal context pruning record committed via [`LogEvent::ContextPruned`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextPrunedEvent {
    /// Active branch `head` at the moment pruning ran; rewinding before this node invalidates it.
    pub anchor_node_id: ItemId,
    /// What triggered pruning (`auto`, `manual`, or `overflow_recovery`).
    pub trigger: ContextTrigger,
    /// Tool result nodes folded by this prune operation.
    pub targets: Vec<PruneTarget>,
}

/// Single tool result node targeted by [`ContextPrunedEvent`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PruneTarget {
    /// Target `ToolResult` node identifier.
    pub node_id: ItemId,
    /// Matching tool call identifier.
    pub call_id: String,
    /// Reason this tool result was pruned.
    pub reason: PruneReason,
    /// Optional artifact containing the full unpruned output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<ArtifactId>,
    /// Estimated tokens reclaimed by pruning this output.
    pub saved_tokens: u64,
}

/// Reason a tool output was folded during context pruning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PruneReason {
    /// An older file read was superseded by a subsequent edit or write to the same path.
    Superseded,
    /// An older large output aged outside the recent protection window.
    Aged,
    /// Explicitly pruned by a manual `/prune` command.
    Manual,
}

/// Payload for [`LogEvent::RunAccepted`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunAcceptedEvent {
    /// Newly accepted run identifier (`run_*`).
    pub run_id: RunId,
    /// Validated input parts (images already externalized as `ArtifactId`).
    pub parts: Vec<StoredPart>,
    /// Maximum step budget for this run.
    pub max_steps: usize,
    /// UTC acceptance timestamp.
    pub created_at: Timestamp,
}

/// Payload for [`LogEvent::InputQueued`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InputQueuedEvent {
    /// Active run identifier receiving this queued input.
    pub run_id: RunId,
    /// Unique queued input identifier used for consumption tracking.
    pub input_id: String,
    /// Validated input parts (images already externalized as `ArtifactId`).
    pub parts: Vec<StoredPart>,
    /// Delivery channel (`steer` or `follow_up`).
    pub delivery: InputDelivery,
}

/// Payload for [`LogEvent::StepCompleted`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepCompletedEvent {
    /// Authoritative protocol step summary (usage, finish reason, item IDs, timing).
    pub summary: StepSummary,
    /// Active branch `head` immediately before this step executed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_before: Option<ItemId>,
    /// Optional pre-step compiled context summary for cache and budget observability.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<StepContextSummary>,
}

/// Compiled context summary recorded on [`StepCompletedEvent`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepContextSummary {
    /// Hash of the cacheable prompt prefix sent to the model.
    pub prefix_hash: String,
    /// How token usage was calculated for this step.
    pub budget_source: BudgetSource,
    /// Total estimated or anchored input tokens for this step.
    pub input_tokens: u64,
    /// Token breakdown across system prompt, tool schemas, and history.
    pub breakdown: ContextTokenBreakdown,
    /// Number of pruned tool outputs in this step's compiled context.
    pub pruned_count: usize,
    /// Number of prior thinking blocks stripped for cross-model or budget reasons.
    pub thinking_stripped_count: usize,
}

/// Source of pre-step token budget calculation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetSource {
    /// Anchored to the previous step's provider-reported usage plus incremental estimate.
    ProviderAnchored,
    /// Purely local token estimate (first step or after branch/model switch).
    Estimated,
}

/// Token distribution across prompt components.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextTokenBreakdown {
    /// Tokens consumed by system prompt and instructions.
    pub system: u64,
    /// Tokens consumed by tool declarations and schemas.
    pub tools: u64,
    /// Tokens consumed by active conversation history.
    pub history: u64,
}

/// Payload for [`LogEvent::PermissionDecided`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionDecidedEvent {
    /// Owning run identifier.
    pub run_id: RunId,
    /// Owning `Assistant` tree node identifier.
    pub node_id: ItemId,
    /// Projected `ToolCall` UI item identifier.
    pub item_id: ItemId,
    /// Tool call correlation identifier.
    pub call_id: String,
    /// Resolved approval request identifier, if confirmation was required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<ApprovalId>,
    /// Final authorization outcome (`allowed`, `denied`, `cancelled`, `expired`).
    pub outcome: ApprovalOutcome,
    /// Human-readable authorization rationale.
    pub reason: String,
    /// Trusted tool registration provenance.
    pub origin: ToolOrigin,
    /// Policy rule identifier that produced this decision, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
    /// Session-scoped reusable grant installed by this decision, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<ApprovalScope>,
}

/// Pure-data tool call snapshot recorded in [`LogEvent::ToolStarted`] without depending on `rpi-ai`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordedToolCall {
    /// Tool call correlation identifier.
    pub id: String,
    /// Model-facing tool name.
    pub name: String,
    /// Structured JSON tool arguments.
    pub arguments: serde_json::Value,
}

/// Payload for [`LogEvent::ToolSettled`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolSettledEvent {
    /// Owning run identifier.
    pub run_id: RunId,
    /// Tool call correlation identifier.
    pub call_id: String,
    /// Bounded tool output content.
    pub content: String,
    /// Optional externalized full output artifact identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<ArtifactId>,
    /// Optional application-only tool diagnostic metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Map<String, serde_json::Value>>,
    /// Whether the tool returned an error.
    pub is_error: bool,
    /// `true` once post-hook final tool output is settled; `false` for raw execution completion.
    pub final_result: bool,
}

// Arguments already live in the committed AssistantNode; rebuild them during replay.
fn serialize_request_without_args<S: serde::Serializer>(
    request: &ApprovalRequest,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut value = serde_json::to_value(request).map_err(serde::ser::Error::custom)?;
    if let Some(obj) = value.as_object_mut() {
        obj.remove("arguments");
    }
    value.serialize(serializer)
}
