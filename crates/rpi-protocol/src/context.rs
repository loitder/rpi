//! Context observability views, token budget breakdowns, pruning, and compaction DTOs.

use crate::node::NodeKind;
use crate::{ArtifactId, InputDelivery, Item, ItemId, Sequence, SessionId, ToolOrigin};
use serde::{Deserialize, Serialize};

/// Trigger source for context governance actions (pruning and compaction).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ContextTrigger {
    /// Triggered automatically by budget thresholds.
    Auto,
    /// Triggered explicitly by a user or client command.
    Manual,
    /// Triggered as emergency recovery after a provider context overflow error.
    OverflowRecovery,
}

/// Source of pre-step input token accounting shared across storage records and control-plane views.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum BudgetSource {
    /// Anchored to the previous step's provider-reported `input_tokens` plus incremental local estimates.
    ProviderAnchored,
    /// Purely local deterministic estimate across `system + tools + messages`.
    Estimated,
}

/// Classification explaining why a historical tool output was folded during context pruning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum PruneReason {
    /// Target file or query was superseded by a newer `edit`, `write`, or covering `read`.
    Superseded,
    /// Older large output aged outside the recent thermal protection window.
    Aged,
    /// Explicitly pruned via `POST /v1/sessions/{sessionId}/prune` or `/prune`.
    Manual,
}

/// Provenance of the static environment (`system` + `tools`) used to compile a [`SessionContextView`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum EnvironmentSource {
    /// Compiled from the live in-memory session owner.
    Live,
    /// Compiled lock-free offline from the latest persisted `FrozenEnvironment` artifact.
    FrozenSnapshot,
    /// Session is unloaded and has no persisted `FrozenEnvironment` snapshot; static prefix is unavailable.
    Unavailable,
}

/// Kind of dynamic Block 3 runtime context segment inside [`SessionContextView::runtime`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum RuntimeBlockKind {
    /// Frozen window-start `<environment_context>` baseline block.
    EnvironmentBaseline,
    /// Incremental `<environment_delta>` injected on a later user turn when runtime state changed.
    EnvironmentDelta,
    /// Subdirectory `<nested_instructions>` (`AGENTS.md`) discovered dynamically during tool execution.
    NestedInstructions,
}

/// Observability descriptor for one dynamic Block 3 runtime context segment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct RuntimeBlockView {
    /// Runtime segment classification.
    pub kind: RuntimeBlockKind,
    /// Associated tree node identity (`itm_*`), when injected on a specific user or tool node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<ItemId>,
    /// Source file path when [`Self::kind`] is [`RuntimeBlockKind::NestedInstructions`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Estimated token count of this segment.
    pub tokens: u64,
    /// UTF-8 byte length of this segment.
    pub bytes: usize,
    /// Rendered XML/text content sent to the model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// Authoritative context observability view returned by `GET /v1/sessions/{sessionId}/context`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionContextView {
    /// Owning session identity (`ses_*`).
    pub session_id: SessionId,
    /// Whether the session is currently loaded in a live in-memory owner.
    pub loaded: bool,
    /// Provenance of the static `system` and `tools` blocks (`live`, `frozen_snapshot`, or `unavailable`).
    pub environment_source: EnvironmentSource,
    /// Bound model profile identifier.
    pub model_id: String,
    /// Active branch head item (`itm_*`), or `None` for an empty conversation tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_item_id: Option<ItemId>,
    /// Durable commit sequence at which this context view was built.
    pub record_seq: Sequence,
    /// Deterministic hash (`sha256:...`) of the static `system + tools` cache prefix.
    pub prefix_hash: String,
    /// Window capacity, threshold watermarks, and previous-step prompt cache hit metrics.
    pub budget: ContextBudgetView,
    /// Twelve-way input token breakdown across system, tools, and conversation history.
    pub breakdown: ContextBreakdown,
    /// Ordered static system prompt segments (Block 1).
    pub system: Vec<SystemBlockView>,
    /// Deterministically grouped tool declarations and token totals (Block 2).
    pub tools: ContextToolsView,
    /// Ordered dynamic runtime environment and nested instruction segments (Block 3).
    #[serde(default)]
    pub runtime: Vec<RuntimeBlockView>,
    /// Chronological active-branch conversation tree nodes and their context disposition (Block 4).
    pub nodes: Vec<ContextNodeView>,
}

/// Window capacity, governance watermarks, and previous-step cache metrics.
///
/// When the active model has no declared `context_window`, capacity-derived watermarks and
/// `utilization` remain `None` (omitted on the wire) while `current_input_tokens` and `source`
/// are still reported accurately.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ContextBudgetView {
    /// Total model context window in tokens, if declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// Reserved maximum output tokens per step, if declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    /// Safety buffer tokens reserved to absorb estimation drift, when `context_window` is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safety_reserve_tokens: Option<u64>,
    /// Usable input token capacity (`context_window - max_output_tokens - safety_reserve_tokens`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usable_input_tokens: Option<u64>,
    /// Current compiled input token count for the next model request.
    pub current_input_tokens: u64,
    /// How [`Self::current_input_tokens`] was derived.
    pub source: BudgetSource,
    /// Ratio `current_input_tokens / usable_input_tokens`, when `usable_input_tokens` is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utilization: Option<f64>,
    /// Token watermark at which automatic cache-aware pruning is evaluated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prune_at_tokens: Option<u64>,
    /// Token watermark at which automatic anchored compaction triggers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_at_tokens: Option<u64>,
    /// Prompt cache read/write statistics from the most recent completed step, if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_step_cache: Option<StepCacheStatsView>,
}

/// Prompt cache metrics reported by the provider on the most recently completed step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct StepCacheStatsView {
    /// Input tokens read from the provider's prompt cache.
    pub cache_read_tokens: u64,
    /// Input tokens written to the provider's prompt cache.
    pub cache_write_tokens: u64,
    /// Cache hit rate (`cache_read_tokens / input_tokens`) in `[0.0, 1.0]`.
    pub hit_rate: f64,
}

/// Fine-grained 12-bucket input token breakdown aggregating identically into [`ContextBreakdownSummary`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ContextBreakdown {
    /// Base `rpi` behavioral instructions segment.
    pub system_base: u64,
    /// Global and ancestor `AGENTS.md` instruction segments.
    pub instructions: u64,
    /// Available skills catalog index segment.
    pub skills_catalog: u64,
    /// Built-in tool declarations and parameter schemas.
    pub tools_builtin: u64,
    /// Compiled extension tool declarations and parameter schemas.
    pub tools_extension: u64,
    /// Remote MCP tool declarations and parameter schemas.
    pub tools_mcp: u64,
    /// Active `<compaction_checkpoint>` continuation summary and working set.
    pub compaction_summary: u64,
    /// Baseline `<environment_context>`, `<environment_delta>`, and `<nested_instructions>` blocks.
    pub runtime_context: u64,
    /// User prompt, steer, and follow-up messages (including image token buckets).
    pub user_messages: u64,
    /// Assistant visible text and tool call invocations.
    pub assistant_text: u64,
    /// Retained assistant thinking / reasoning blocks sent to the model.
    pub assistant_thinking: u64,
    /// Tool execution result payloads (or folded prune placeholders).
    pub tool_results: u64,
}

impl ContextBreakdown {
    /// Sum of static system prompt segments (`system_base + instructions + skills_catalog`).
    #[must_use]
    pub const fn system_total(&self) -> u64 {
        self.system_base
            .saturating_add(self.instructions)
            .saturating_add(self.skills_catalog)
    }

    /// Sum of tool declaration schemas (`tools_builtin + tools_extension + tools_mcp`).
    #[must_use]
    pub const fn tools_total(&self) -> u64 {
        self.tools_builtin
            .saturating_add(self.tools_extension)
            .saturating_add(self.tools_mcp)
    }

    /// Sum of runtime and conversation history buckets.
    #[must_use]
    pub const fn history_total(&self) -> u64 {
        self.compaction_summary
            .saturating_add(self.runtime_context)
            .saturating_add(self.user_messages)
            .saturating_add(self.assistant_text)
            .saturating_add(self.assistant_thinking)
            .saturating_add(self.tool_results)
    }

    /// Grand total of all 12 input token buckets (`system_total + tools_total + history_total`).
    #[must_use]
    pub const fn total(&self) -> u64 {
        self.system_total()
            .saturating_add(self.tools_total())
            .saturating_add(self.history_total())
    }
}

/// Three-way input token summary derived from [`ContextBreakdown`] and recorded per step.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ContextBreakdownSummary {
    /// Tokens consumed by system prompt and instructions.
    pub system: u64,
    /// Tokens consumed by tool declarations and schemas.
    pub tools: u64,
    /// Tokens consumed by active conversation history and runtime context.
    pub history: u64,
}

impl From<&ContextBreakdown> for ContextBreakdownSummary {
    fn from(breakdown: &ContextBreakdown) -> Self {
        Self {
            system: breakdown.system_total(),
            tools: breakdown.tools_total(),
            history: breakdown.history_total(),
        }
    }
}

impl From<ContextBreakdown> for ContextBreakdownSummary {
    fn from(breakdown: ContextBreakdown) -> Self {
        Self::from(&breakdown)
    }
}

/// Kind of static system prompt segment inside [`SessionContextView::system`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum SystemBlockKind {
    /// Core static `rpi` behavioral instructions.
    Base,
    /// Verbatim `AGENTS.md` project or global instruction file.
    AgentsMd,
    /// Compact catalog index of discovered skills.
    SkillsCatalog,
}

/// Observability descriptor for one static system prompt segment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SystemBlockView {
    /// Segment classification.
    pub kind: SystemBlockKind,
    /// Source file path when [`Self::kind`] is [`SystemBlockKind::AgentsMd`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Entry count when [`Self::kind`] is [`SystemBlockKind::SkillsCatalog`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<usize>,
    /// Estimated token count of this segment.
    pub tokens: u64,
    /// UTF-8 byte length of this segment.
    pub bytes: usize,
    /// Optional segment text preview or full content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Whether an explicit prompt-cache breakpoint is attached to this segment.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cache_breakpoint: bool,
}

/// Summary of tool declarations included in a compiled model context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ContextToolsView {
    /// Total number of declared tools.
    pub total_count: usize,
    /// Total estimated tokens across all declared tool schemas.
    pub total_tokens: u64,
    /// Whether an explicit prompt-cache breakpoint is attached to the final tool declaration.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cache_breakpoint: bool,
    /// Tools grouped deterministically by provenance (built-in, extension, MCP server).
    pub groups: Vec<ContextToolGroupView>,
}

/// Deterministic provenance grouping key for [`ContextToolGroupView`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(tag = "origin", rename_all = "snake_case")]
pub enum ToolGroupKey {
    /// Built-in harness tools.
    Builtin,
    /// Compiled extension tools grouped by extension name.
    Extension {
        /// Registered extension name.
        extension: String,
    },
    /// Remote MCP tools grouped by server name.
    Mcp {
        /// Configured MCP server name.
        server: String,
    },
    /// Dynamically registered runtime tools.
    Dynamic,
}

impl From<&ToolOrigin> for ToolGroupKey {
    fn from(origin: &ToolOrigin) -> Self {
        match origin {
            ToolOrigin::Builtin => Self::Builtin,
            ToolOrigin::Extension { name } => Self::Extension {
                extension: name.clone(),
            },
            ToolOrigin::Mcp { server, .. } => Self::Mcp {
                server: server.clone(),
            },
            ToolOrigin::Dynamic => Self::Dynamic,
        }
    }
}

/// One provenance group inside [`ContextToolsView::groups`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ContextToolGroupView {
    /// Deterministic provenance grouping key (flattens `origin`, plus `extension` or `server`).
    #[serde(flatten)]
    pub key: ToolGroupKey,
    /// Number of tools in this group.
    pub count: usize,
    /// Estimated schema tokens consumed by this group.
    pub tokens: u64,
    /// Sorted model-facing tool names in this group.
    pub names: Vec<String>,
}

/// Model-context disposition of an active-branch conversation tree node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ContextNodeStatus {
    /// Node is sent verbatim in the compiled model messages.
    Full,
    /// Tool output was truncated at ingress and backed by an externalized artifact or file.
    Truncated,
    /// Historical tool output was folded into a single-line reversible prune placeholder.
    Pruned,
    /// Earlier node was superseded by a subsequent compaction checkpoint and omitted (`0` tokens).
    Compacted,
}

/// Disposition of reasoning / thinking blocks on an assistant tree node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ThinkingStatus {
    /// Assistant node contained no thinking blocks.
    None,
    /// Same-origin thinking blocks were retained for signed replay.
    Retained,
    /// Thinking blocks were stripped during target-protocol transformation.
    Stripped,
}

/// Per-node context observability entry along the session's active branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ContextNodeView {
    /// Conversation tree node identifier (`itm_*`).
    pub item_id: ItemId,
    /// Tree node kind (`user`, `assistant`, `tool_result`, or `compaction`).
    pub node_kind: NodeKind,
    /// How this node is represented in the compiled model request.
    pub status: ContextNodeStatus,
    /// Effective tokens contributed to the compiled model request (`0` when `compacted`).
    pub tokens: u64,
    /// User message delivery channel when [`Self::node_kind`] is [`NodeKind::User`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<InputDelivery>,
    /// Optional single-line content preview.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    /// Thinking block disposition when [`Self::node_kind`] is [`NodeKind::Assistant`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_status: Option<ThinkingStatus>,
    /// Tool names invoked by an assistant node.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<String>,
    /// Executed tool name when [`Self::node_kind`] is [`NodeKind::ToolResult`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    /// Trusted tool provenance when [`Self::node_kind`] is [`NodeKind::ToolResult`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<ToolOrigin>,
    /// Prune classification when [`Self::status`] is [`ContextNodeStatus::Pruned`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prune_reason: Option<PruneReason>,
    /// Pre-prune token count when [`Self::status`] is [`ContextNodeStatus::Pruned`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_tokens: Option<u64>,
    /// Pre-truncation byte count when [`Self::status`] is [`ContextNodeStatus::Truncated`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_bytes: Option<u64>,
    /// Pre-truncation line count when [`Self::status`] is [`ContextNodeStatus::Truncated`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_lines: Option<usize>,
    /// Externalized full-output artifact (`art_*`), when stored in `artifacts/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<ArtifactId>,
}

/// Request body for `POST /v1/sessions/{sessionId}/prune`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PruneSessionRequest {
    /// Optional override for the recent thermal protection window in tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protect_recent_tokens: Option<u64>,
}

/// Response body for `POST /v1/sessions/{sessionId}/prune`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PruneSessionResponse {
    /// Number of historical tool result nodes newly pruned.
    pub pruned_count: usize,
    /// Estimated input tokens reclaimed by pruning.
    pub saved_tokens: u64,
    /// Durable commit sequence after recording the prune event (unchanged when `pruned_count == 0`).
    pub record_seq: Sequence,
}

/// Request body for `POST /v1/sessions/{sessionId}/compact`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CompactSessionRequest {
    /// Optional focus instructions guiding model-generated compaction summaries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// Optional caller-supplied summary text (generated by the model when omitted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Optional first verbatim item retained after the compaction boundary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retained_from_item_id: Option<ItemId>,
}

/// Response body for `POST /v1/sessions/{sessionId}/compact`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CompactSessionResponse {
    /// Newly committed [`Item::Compaction`] item.
    pub compaction_item: Item,
    /// Durable commit sequence after appending the compaction record.
    pub record_seq: Sequence,
}
