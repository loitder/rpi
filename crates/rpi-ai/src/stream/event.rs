//! Normalized, indexed block events.
use crate::{
    message::{AssistantContent, MessageOrigin, ReplayMetadata, StopReason},
    usage::Usage,
};
use serde::{Deserialize, Serialize};
/// A content block's immutable kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BlockKind {
    /// Visible text.
    Text,
    /// Visible thinking.
    Thinking,
    /// Opaque thinking.
    RedactedThinking,
    /// Tool invocation.
    ToolCall,
}
/// Append-only updates within a single block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContentDelta {
    /// Visible text fragment.
    Text(String),
    /// Visible thinking fragment.
    Thinking(String),
    /// Tool identity and JSON fragments; every nonempty field is appended.
    ToolCall {
        /// ID fragment.
        id: String,
        /// Name fragment.
        name: String,
        /// Raw JSON fragment.
        arguments: String,
    },
}
/// Public response events. Errors are the stream item's Err, never success reasons.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum StreamEvent {
    /// Exactly once, including on HTTP failure.
    Start {
        /// Expected provenance.
        origin: MessageOrigin,
    },
    /// A new consecutively numbered block.
    BlockStart {
        /// Global content position.
        index: usize,
        /// Immutable type.
        kind: BlockKind,
    },
    /// Append-only update.
    BlockDelta {
        /// Open block position.
        index: usize,
        /// Received fragment.
        delta: ContentDelta,
    },
    /// Complete validated block; do not append its text again to a UI.
    BlockEnd {
        /// Closed block position.
        index: usize,
        /// Final content and replay data.
        block: AssistantContent,
    },
    /// Full replacement of currently known counts.
    Usage(Usage),
    /// Exactly once after all blocks close.
    Done {
        /// Successful server termination.
        reason: StopReason,
    },
}
/// Adapter events; BlockEnd is materialized by the sole accumulator.
#[derive(Debug, Clone, PartialEq)]
pub enum AdapterEvent {
    /// Marks generation start.
    Start {
        /// Source identity.
        origin: MessageOrigin,
    },
    /// Starts an indexed block.
    BlockStart {
        /// Global index.
        index: usize,
        /// Block kind.
        kind: BlockKind,
    },
    /// Appends fragments.
    BlockDelta {
        /// Global index.
        index: usize,
        /// Data to append.
        delta: ContentDelta,
    },
    /// Closes a block without duplicating its accumulated contents.
    BlockEnd {
        /// Global index.
        index: usize,
        /// Optional opaque replay data.
        replay: Option<ReplayMetadata>,
    },
    /// Full usage snapshot.
    Usage(Usage),
    /// Valid server termination.
    Done {
        /// Server termination reason.
        reason: StopReason,
    },
}
