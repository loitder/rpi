//! Strongly typed immutable conversation tree nodes (`HistoryNode` and 4 mutually exclusive variants).
//!
//! These types are shared verbatim between Schema v4 `events.jsonl` persistence (`rpi-session`)
//! and the control-plane HTTP API (`GET /v1/sessions/{sessionId}/nodes/{nodeId}`), eliminating
//! shadow wrapper DTOs and translation drift. They live under [`crate::node`] rather than the
//! crate root so control-plane clients are not cluttered by storage-tree internals.

use crate::{
    ApprovalId, ApprovalStatus, ArtifactId, ContextTrigger, InputDelivery, ItemId, PermissionMode,
    RunId, SandboxMode, SkillRef, Timestamp, ToolOrigin,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Maximum characters included in a single-line node or session message preview.
const PREVIEW_MAX_CHARS: usize = 120;

/// Kind of immutable node stored in a session's conversation tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    /// User prompt, steer, or follow-up node.
    User,
    /// Assistant response node (may expand into reasoning, message, and tool-call items).
    Assistant,
    /// Tool execution result node.
    ToolResult,
    /// Non-destructive context compaction checkpoint node.
    Compaction,
}

/// One immutable node in a session's conversation tree.
///
/// Reuses `ItemId` (`itm_*`) as the node identifier; `SessionTree` maintains a reverse index from
/// every projected UI child `ItemId` (for multi-block `Assistant` nodes) back to its owning node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct HistoryNode {
    /// Unique tree node identity (`itm_*`).
    pub id: ItemId,
    /// Parent node identity on this branch, or `None` for root nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<ItemId>,
    /// Run that produced this node (`None` for forked ancestors or manual compaction).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    /// One-based step index within [`Self::run_id`], if applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_index: Option<usize>,
    /// UTC timestamp when this node was created.
    pub created_at: Timestamp,
    /// Strongly typed node payload (`user`, `assistant`, `tool_result`, or `compaction`).
    #[serde(flatten)]
    pub payload: NodePayload,
}

impl HistoryNode {
    /// Returns the protocol [`NodeKind`] discriminator for this node.
    #[must_use]
    pub const fn kind(&self) -> NodeKind {
        match &self.payload {
            NodePayload::User(_) => NodeKind::User,
            NodePayload::Assistant(_) => NodeKind::Assistant,
            NodePayload::ToolResult(_) => NodeKind::ToolResult,
            NodePayload::Compaction(_) => NodeKind::Compaction,
        }
    }

    /// Returns all projected UI `ItemId`s owned by this node.
    #[must_use]
    pub fn owned_item_ids(&self) -> Vec<ItemId> {
        match &self.payload {
            NodePayload::Assistant(assistant) if !assistant.item_ids.is_empty() => {
                assistant.item_ids.clone()
            }
            NodePayload::User(_)
            | NodePayload::Assistant(_)
            | NodePayload::ToolResult(_)
            | NodePayload::Compaction(_) => vec![self.id.clone()],
        }
    }

    /// Collects every [`ArtifactId`] referenced by this node (images, tool outputs, discovered instructions).
    #[must_use]
    pub fn referenced_artifacts(&self) -> Vec<ArtifactId> {
        let mut out = Vec::new();
        match &self.payload {
            NodePayload::User(user) => {
                for part in &user.parts {
                    if let StoredPart::Image { artifact_id, .. } = part {
                        out.push(artifact_id.clone());
                    }
                }
            }
            NodePayload::ToolResult(result) => {
                if let Some(artifact_id) = &result.artifact_id {
                    out.push(artifact_id.clone());
                }
                for instr in &result.discovered_instructions {
                    out.push(instr.artifact_id.clone());
                }
            }
            NodePayload::Assistant(_) | NodePayload::Compaction(_) => {}
        }
        out
    }

    /// Returns a clone with opaque provider-internal `Thinking.signature` blobs stripped
    /// for lean HTTP inspection responses while preserving full fidelity on disk.
    #[must_use]
    pub fn sanitized_for_wire(&self) -> Self {
        let mut cloned = self.clone();
        if let NodePayload::Assistant(assistant) = &mut cloned.payload {
            for block in &mut assistant.content {
                if let AssistantBlock::Thinking { signature, .. } = block {
                    *signature = None;
                }
            }
        }
        cloned
    }

    /// Produces a compact single-line preview (up to 120 chars) for tree and session list UIs.
    #[must_use]
    pub fn preview(&self) -> Option<String> {
        let raw = match &self.payload {
            NodePayload::User(user) => {
                let mut text = String::new();
                for part in &user.parts {
                    match part {
                        StoredPart::Text { text: t } => {
                            if !text.is_empty() && !t.is_empty() {
                                text.push(' ');
                            }
                            text.push_str(t);
                        }
                        StoredPart::Image { media_type, .. } => {
                            if !text.is_empty() {
                                text.push(' ');
                            }
                            text.push_str(&format!("[image:{media_type}]"));
                        }
                        StoredPart::File { path, .. } => {
                            if !text.is_empty() {
                                text.push(' ');
                            }
                            text.push_str(&format!("[file:{path}]"));
                        }
                    }
                }
                text
            }
            NodePayload::Assistant(assistant) => {
                let mut text = String::new();
                for block in &assistant.content {
                    if let AssistantBlock::Text { text: t } = block {
                        if !text.is_empty() && !t.is_empty() {
                            text.push(' ');
                        }
                        text.push_str(t);
                    }
                }
                if text.trim().is_empty() {
                    let calls: Vec<&str> = assistant
                        .content
                        .iter()
                        .filter_map(|b| match b {
                            AssistantBlock::ToolCall { name, .. } => Some(name.as_str()),
                            _ => None,
                        })
                        .collect();
                    if !calls.is_empty() {
                        text = format!("[tools: {}]", calls.join(", "));
                    } else if assistant.content.iter().any(|b| {
                        matches!(
                            b,
                            AssistantBlock::Thinking { .. }
                                | AssistantBlock::RedactedThinking { .. }
                        )
                    }) {
                        text = "[reasoning]".into();
                    }
                }
                text
            }
            NodePayload::ToolResult(result) => {
                let status = if result.is_error { " error" } else { "" };
                let snippet = single_line_preview(&result.content, 80);
                if snippet.is_empty() {
                    format!("[{}{status}]", result.tool_name)
                } else {
                    format!("[{}{status}] {snippet}", result.tool_name)
                }
            }
            NodePayload::Compaction(compaction) => {
                let snippet = single_line_preview(&compaction.summary, 96);
                format!("[compaction] {snippet}")
            }
        };
        let normalized = single_line_preview(&raw, PREVIEW_MAX_CHARS);
        (!normalized.is_empty()).then_some(normalized)
    }
}

/// Four mutually exclusive conversation tree node payloads (zero `rpi-ai`/`rpi-agent` dependency).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NodePayload {
    /// User input node (`prompt`, `steer`, or `follow_up`).
    User(UserNode),
    /// Model inference output node (may contain thinking, text, and tool call blocks).
    Assistant(AssistantNode),
    /// Bounded tool execution result node (optional full output stored in `artifacts/`).
    ToolResult(ToolResultNode),
    /// Non-destructive context compaction checkpoint node.
    Compaction(CompactionNode),
}

/// Persisted user input node payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct UserNode {
    /// How this user message entered the run (`prompt`, `steer`, or `follow_up`).
    pub delivery: InputDelivery,
    /// Optional queued-input correlation identifier for deduplicating accepted inputs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_id: Option<String>,
    /// Stored content fragments (images reference `artifacts/` instead of inline base64).
    pub parts: Vec<StoredPart>,
    /// Optional expanded skill reference when invoked via `/skill`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<SkillRef>,
    /// Optional dynamic environment delta observed before this user turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_delta: Option<EnvDelta>,
}

/// Persisted content fragment inside [`UserNode`], `RunAccepted`, and `InputQueued`.
///
/// Images are atomically written into `artifacts/` first and referenced only by [`ArtifactId`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StoredPart {
    /// UTF-8 text fragment.
    Text {
        /// Text content.
        text: String,
    },
    /// Externalized image stored in the session's `artifacts/` directory.
    #[serde(rename_all = "camelCase")]
    Image {
        /// Artifact identifier (`art_*`).
        artifact_id: ArtifactId,
        /// Validated image IANA media type (for example `"image/png"`).
        media_type: String,
        /// Exact byte size of the stored image binary.
        bytes: u64,
    },
    /// Local workspace file reference.
    #[serde(rename_all = "camelCase")]
    File {
        /// Path to the referenced file.
        path: String,
        /// Optional IANA media type.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        media_type: Option<String>,
    },
}

/// Dynamic runtime environment fields that changed since the previous turn or snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct EnvDelta {
    /// Updated Git branch name, if changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
    /// Updated permission mode, if changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<PermissionMode>,
    /// Updated OS sandbox status, if changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<SandboxMode>,
}

/// Persisted assistant inference node payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct AssistantNode {
    /// Originating provider, API dialect, and model identifier for cross-model handoff.
    pub origin: ModelOrigin,
    /// Ordered content blocks produced by the model step.
    pub content: Vec<AssistantBlock>,
    /// Trusted tool registration provenance per `call_id`, kept separate from model output.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tool_origins: BTreeMap<String, ToolOrigin>,
    /// Ordered projected UI [`ItemId`]s corresponding 1:1 to [`Self::content`] blocks.
    #[serde(default)]
    pub item_ids: Vec<ItemId>,
}

/// Originating upstream model identity recorded on each [`AssistantNode`] for thinking-signature checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ModelOrigin {
    /// Provider name (for example `"anthropic"` or `"openai"`).
    pub provider: String,
    /// Wire API dialect (for example `"anthropic-messages"` or `"openai-chat"`).
    pub api: String,
    /// Upstream model identifier.
    pub model: String,
    /// Optional provider base URL or endpoint identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
}

/// Individual content block inside an [`AssistantNode`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AssistantBlock {
    /// Plain assistant response text.
    Text {
        /// Text content.
        text: String,
    },
    /// Model reasoning block with optional cryptographic provider signature.
    Thinking {
        /// Plain reasoning text.
        thinking: String,
        /// Optional opaque signature required by providers (such as Anthropic) for round-trips.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
    },
    /// Opaque redacted reasoning payload preserved for same-provider round-trips.
    RedactedThinking {
        /// Opaque encrypted reasoning payload.
        data: String,
    },
    /// Model-requested tool invocation.
    ToolCall {
        /// Model-assigned correlation identifier.
        id: String,
        /// Model-facing tool name.
        name: String,
        /// Structured JSON tool arguments.
        arguments: serde_json::Value,
    },
}

/// Persisted tool execution result node payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ToolResultNode {
    /// Tool call correlation identifier matching the preceding [`AssistantBlock::ToolCall`].
    pub call_id: String,
    /// Tool name that executed.
    pub tool_name: String,
    /// Trusted registration provenance of the tool.
    pub origin: ToolOrigin,
    /// Bounded model-visible tool output (truncated at the unified output boundary if oversized).
    pub content: String,
    /// Whether the tool returned an error outcome.
    pub is_error: bool,
    /// Whether [`Self::content`] was truncated relative to the raw tool output.
    #[serde(default)]
    pub truncated: bool,
    /// Externalized full raw tool output stored in `artifacts/` when truncated or preserved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<ArtifactId>,
    /// Original byte length of the full output before truncation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_bytes: Option<u64>,
    /// Original line count of the full output before truncation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_lines: Option<usize>,
    /// Target file path touched by the tool (enables superseded-read pruning).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_path: Option<String>,
    /// Application-only structured diagnostic metadata (aligned with `Item::ToolCall.metadata`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Map<String, serde_json::Value>>,
    /// Redundant approval identifier preserved for fork fidelity without copying execution journals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<ApprovalId>,
    /// Redundant terminal approval status preserved for fork fidelity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_outcome: Option<ApprovalStatus>,
    /// Nested `AGENTS.md` instruction files discovered when accessing subdirectories.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub discovered_instructions: Vec<DiscoveredInstruction>,
}

/// Nested instruction file discovered during tool execution and frozen in `artifacts/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredInstruction {
    /// Canonical path to the discovered instruction file.
    pub path: String,
    /// SHA-256 content hash for change detection.
    pub sha256: String,
    /// Frozen instruction content artifact stored in the session's `artifacts/` directory.
    pub artifact_id: ArtifactId,
}

/// First-class compaction checkpoint node (never deletes original history nodes).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CompactionNode {
    /// What triggered this compaction (`auto`, `manual`, or `overflow_recovery`).
    pub trigger: ContextTrigger,
    /// Whether compaction occurred mid-run (split-run compaction).
    #[serde(default)]
    pub is_split_run: bool,
    /// Last node covered by [`Self::summary`].
    pub summarized_through: ItemId,
    /// First node retained verbatim after this compaction boundary.
    pub retained_from: ItemId,
    /// Factual continuation summary replacing earlier history in compiled prompts.
    pub summary: String,
    /// Structured working set extracted from compacted history.
    #[serde(default)]
    pub working_set: WorkingSet,
    /// Optional user-supplied focus instructions used to produce the summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus_instructions: Option<String>,
    /// Optional estimated token count before compaction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_before: Option<u64>,
    /// Optional estimated token count after compaction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_after: Option<u64>,
}

/// Structured working set carried across compaction checkpoints.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct WorkingSet {
    /// Files modified prior to compaction.
    #[serde(default)]
    pub modified_files: Vec<String>,
    /// Files read prior to compaction.
    #[serde(default)]
    pub read_files: Vec<String>,
    /// Active skills referenced prior to compaction.
    #[serde(default)]
    pub active_skills: Vec<String>,
    /// Nested instruction files discovered prior to compaction.
    #[serde(default)]
    pub nested_instructions: Vec<String>,
}

/// Collapses arbitrary text into a single line bounded to `max_chars` Unicode scalar values.
#[must_use]
pub fn single_line_preview(text: &str, max_chars: usize) -> String {
    let mut normalized = String::new();
    let mut char_count = 0usize;
    for word in text.split_whitespace() {
        let word_len = word.chars().count();
        let needed = if normalized.is_empty() {
            word_len
        } else {
            word_len + 1
        };
        if char_count + needed > max_chars {
            if !normalized.is_empty() && char_count < max_chars {
                normalized.push(' ');
                char_count += 1;
            }
            let remaining = max_chars.saturating_sub(char_count + 1);
            for ch in word.chars().take(remaining) {
                normalized.push(ch);
            }
            let trimmed_len = normalized.trim_end().len();
            normalized.truncate(trimmed_len);
            normalized.push('…');
            break;
        }
        if !normalized.is_empty() {
            normalized.push(' ');
            char_count += 1;
        }
        normalized.push_str(word);
        char_count += word_len;
    }
    normalized
}
