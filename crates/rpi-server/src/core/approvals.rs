//! Global `ApprovalId -> SessionId` routing index for flat `/v1/approvals/*` endpoints.

use rpi_protocol::{ApprovalId, SessionId};
use std::{collections::HashMap, sync::RwLock};

/// Thread-safe index mapping approval identifiers to their owning session identifiers.
#[derive(Debug, Default)]
pub struct ApprovalIndex {
    entries: RwLock<HashMap<ApprovalId, SessionId>>,
}

impl ApprovalIndex {
    /// Creates an empty approval index.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Associates `approval_id` with its owning `session_id`.
    pub fn insert(&self, approval_id: ApprovalId, session_id: SessionId) {
        self.entries
            .write()
            .expect("approval index lock poisoned")
            .insert(approval_id, session_id);
    }

    /// Looks up the owning session for `approval_id`.
    #[must_use]
    pub fn get(&self, approval_id: &ApprovalId) -> Option<SessionId> {
        self.entries
            .read()
            .expect("approval index lock poisoned")
            .get(approval_id)
            .cloned()
    }

    /// Removes all approval entries belonging to `session_id` (called when a session closes/unloads).
    pub fn remove_session(&self, session_id: &SessionId) {
        self.entries
            .write()
            .expect("approval index lock poisoned")
            .retain(|_, owner| owner != session_id);
    }
}
