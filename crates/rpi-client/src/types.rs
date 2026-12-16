//! Strongly typed query parameters and semantic option enums for [`crate::RpiClient`].

use rpi_protocol::{
    ApprovalStatusFilter, ArchivedFilter, RunId, SessionId, SessionScopeFilter, SortOrder,
};

/// Semantic close behavior for [`crate::RpiClient::close_session`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum CloseMode {
    /// Reject closing if a run is currently active (`409 session_busy`).
    #[default]
    Graceful,
    /// Cooperatively cancel any active run before closing and unloading the session.
    Force,
}

impl CloseMode {
    /// Returns `true` when this mode forces cancellation of an active run.
    #[must_use]
    pub const fn is_force(self) -> bool {
        matches!(self, Self::Force)
    }
}

/// Controls whether [`crate::RpiClient::session_tree`] embeds full `Item` payloads on each node.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum TreeItems {
    /// Omit full item payloads and return lightweight tree node metadata only.
    #[default]
    Omit,
    /// Include the full [`rpi_protocol::Item`] payload on each tree node.
    Include,
}

impl TreeItems {
    /// Returns `true` when full item payloads are requested.
    #[must_use]
    pub const fn is_included(self) -> bool {
        matches!(self, Self::Include)
    }
}

/// Generic cursor-based pagination parameters (`cursor`, `limit`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PageQuery {
    /// Opaque pagination cursor from a previous [`rpi_protocol::ListPage::next_cursor`].
    pub cursor: Option<String>,
    /// Maximum number of items to return (`1..=200`).
    pub limit: Option<usize>,
}

impl PageQuery {
    /// Creates an empty pagination query using server defaults.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the pagination cursor.
    #[must_use]
    pub fn with_cursor(mut self, cursor: impl Into<String>) -> Self {
        self.cursor = Some(cursor.into());
        self
    }

    /// Sets the page size limit.
    #[must_use]
    pub const fn with_limit(mut self, limit: usize) -> Self {
        self.limit = Some(limit);
        self
    }
}

/// Query parameters for [`crate::RpiClient::list_sessions`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListSessionsQuery {
    /// Filter by loaded, persisted, or all sessions.
    pub scope: SessionScopeFilter,
    /// Optional working directory filter.
    pub cwd: Option<String>,
    /// Filter by archived status (`false`, `true`, or `all`).
    pub archived: ArchivedFilter,
    /// Opaque pagination cursor (`ses_*`).
    pub cursor: Option<String>,
    /// Maximum number of sessions to return (`1..=200`).
    pub limit: Option<usize>,
}

impl ListSessionsQuery {
    /// Creates a default session list query (`scope = all`, `archived = false`).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Filters sessions by load/persistence scope.
    #[must_use]
    pub const fn with_scope(mut self, scope: SessionScopeFilter) -> Self {
        self.scope = scope;
        self
    }

    /// Filters sessions by working directory path.
    #[must_use]
    pub fn with_cwd(mut self, cwd: impl Into<String>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    /// Filters sessions by archive state.
    #[must_use]
    pub const fn with_archived(mut self, archived: ArchivedFilter) -> Self {
        self.archived = archived;
        self
    }

    /// Sets the pagination cursor.
    #[must_use]
    pub fn with_cursor(mut self, cursor: impl Into<String>) -> Self {
        self.cursor = Some(cursor.into());
        self
    }

    /// Sets the page size limit.
    #[must_use]
    pub const fn with_limit(mut self, limit: usize) -> Self {
        self.limit = Some(limit);
        self
    }
}

/// Query parameters for [`crate::RpiClient::list_items`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListItemsQuery {
    /// Optional run filter (`run_*`).
    pub run_id: Option<RunId>,
    /// Optional 1-based step index filter.
    pub step_index: Option<usize>,
    /// Sort direction (`asc` by default).
    pub order: SortOrder,
    /// Opaque pagination cursor (`itm_*`).
    pub cursor: Option<String>,
    /// Maximum number of items to return (`1..=200`).
    pub limit: Option<usize>,
}

impl ListItemsQuery {
    /// Creates a default active-path item query (`order = asc`).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Restricts items to those belonging to `run_id`.
    #[must_use]
    pub fn with_run_id(mut self, run_id: RunId) -> Self {
        self.run_id = Some(run_id);
        self
    }

    /// Restricts items to a specific 1-based step index.
    #[must_use]
    pub const fn with_step_index(mut self, step_index: usize) -> Self {
        self.step_index = Some(step_index);
        self
    }

    /// Sets the item sort order.
    #[must_use]
    pub const fn with_order(mut self, order: SortOrder) -> Self {
        self.order = order;
        self
    }

    /// Sets the pagination cursor.
    #[must_use]
    pub fn with_cursor(mut self, cursor: impl Into<String>) -> Self {
        self.cursor = Some(cursor.into());
        self
    }

    /// Sets the page size limit.
    #[must_use]
    pub const fn with_limit(mut self, limit: usize) -> Self {
        self.limit = Some(limit);
        self
    }
}

/// Query parameters for [`crate::RpiClient::list_runs`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListRunsQuery {
    /// Sort direction (`desc` by default, newest runs first).
    pub order: SortOrder,
    /// Opaque pagination cursor (`run_*`).
    pub cursor: Option<String>,
    /// Maximum number of runs to return (`1..=200`).
    pub limit: Option<usize>,
}

impl Default for ListRunsQuery {
    fn default() -> Self {
        Self {
            order: SortOrder::Desc,
            cursor: None,
            limit: None,
        }
    }
}

impl ListRunsQuery {
    /// Creates a default run list query (`order = desc`).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the run sort order.
    #[must_use]
    pub const fn with_order(mut self, order: SortOrder) -> Self {
        self.order = order;
        self
    }

    /// Sets the pagination cursor.
    #[must_use]
    pub fn with_cursor(mut self, cursor: impl Into<String>) -> Self {
        self.cursor = Some(cursor.into());
        self
    }

    /// Sets the page size limit.
    #[must_use]
    pub const fn with_limit(mut self, limit: usize) -> Self {
        self.limit = Some(limit);
        self
    }
}

/// Query parameters for [`crate::RpiClient::list_approvals`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListApprovalsQuery {
    /// Optional session filter (`ses_*`).
    pub session_id: Option<SessionId>,
    /// Approval status filter (`pending` by default).
    pub status: ApprovalStatusFilter,
    /// Opaque pagination cursor (`apr_*`).
    pub cursor: Option<String>,
    /// Maximum number of approvals to return (`1..=200`).
    pub limit: Option<usize>,
}

impl ListApprovalsQuery {
    /// Creates a default approval query (`status = pending`).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Filters approvals to a single session.
    #[must_use]
    pub fn with_session_id(mut self, session_id: SessionId) -> Self {
        self.session_id = Some(session_id);
        self
    }

    /// Filters approvals by status (`pending` or `all`).
    #[must_use]
    pub const fn with_status(mut self, status: ApprovalStatusFilter) -> Self {
        self.status = status;
        self
    }

    /// Sets the pagination cursor.
    #[must_use]
    pub fn with_cursor(mut self, cursor: impl Into<String>) -> Self {
        self.cursor = Some(cursor.into());
        self
    }

    /// Sets the page size limit.
    #[must_use]
    pub const fn with_limit(mut self, limit: usize) -> Self {
        self.limit = Some(limit);
        self
    }
}
