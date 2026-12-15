//! Authoritative session snapshot published by the session owner.
pub use rpi_protocol::SessionStatus;
use rpi_protocol::{ApprovalRequest, Item, ItemId, RecoverySummary, Run, Session};
use serde::{Deserialize, Serialize};

/// Authoritative live snapshot of a loaded session, its active items, pending approvals, and latest run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SessionView {
    /// Authoritative protocol session snapshot (`loaded: true` while owner is active).
    pub session: Session,
    /// Committed active-path items in chronological order.
    #[serde(default)]
    pub items: Vec<Item>,
    /// Pending approval requests awaiting an authorized client decision.
    pub pending_approvals: Vec<ApprovalRequest>,
    /// Current active branch head item identity, or `None` for an empty context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_item_id: Option<ItemId>,
    /// Most recent run snapshot (active or settled), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_run: Option<Run>,
    /// Crash recovery diagnostics populated when opening a previously interrupted log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovered: Option<RecoverySummary>,
}
