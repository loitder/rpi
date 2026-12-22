//! Strongly typed query parameters and semantic option enums for [`crate::RpiClient`].

use rpi_protocol::{
    ApprovalStatusFilter, ArchivedFilter, ExportFormat, RunId, SessionId, SessionKind,
    SessionScopeFilter, SortOrder,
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

/// Query parameters for [`crate::RpiClient::list_steps`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListStepsQuery {
    /// Optional run filter (`run_*`). When omitted, returns steps across all runs in the session.
    pub run_id: Option<RunId>,
    /// Sort order (`asc` by default, oldest first).
    pub order: SortOrder,
    /// Opaque pagination cursor (`<runId>:<stepIndex>`).
    pub cursor: Option<String>,
    /// Maximum number of steps to return (`1..=200`).
    pub limit: Option<usize>,
}

impl Default for ListStepsQuery {
    fn default() -> Self {
        Self {
            run_id: None,
            order: SortOrder::Asc,
            cursor: None,
            limit: None,
        }
    }
}

impl ListStepsQuery {
    /// Creates a default session steps query (`order = asc`).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Filters steps to a single run (`run_*`).
    #[must_use]
    pub fn with_run_id(mut self, run_id: RunId) -> Self {
        self.run_id = Some(run_id);
        self
    }

    /// Sets the sort order (`asc` or `desc`).
    #[must_use]
    pub const fn with_order(mut self, order: SortOrder) -> Self {
        self.order = order;
        self
    }

    /// Sets the pagination cursor (`<runId>:<stepIndex>`).
    #[must_use]
    pub fn with_cursor(mut self, cursor: impl Into<String>) -> Self {
        self.cursor = Some(cursor.into());
        self
    }

    /// Sets the page size limit (`1..=200`).
    #[must_use]
    pub const fn with_limit(mut self, limit: usize) -> Self {
        self.limit = Some(limit);
        self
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
    /// Optional explicit project fingerprint (`git:<12>` or `dir:<12>`).
    pub project_id: Option<String>,
    /// Optional directory path whose project identity is resolved server-side for project-root aggregation.
    pub project_cwd: Option<String>,
    /// Optional exact working directory filter.
    pub cwd: Option<String>,
    /// Optional session kind filter (`primary` by default unless `parent_session_id` is set).
    pub kind: Option<SessionKind>,
    /// Optional parent session filter (`ses_*`).
    pub parent_session_id: Option<SessionId>,
    /// Optional substring search query matching ID, title, preview, cwd, or branch.
    pub q: Option<String>,
    /// Filter by archived status (`false`, `true`, or `all`).
    pub archived: ArchivedFilter,
    /// Whether to include empty/unmaterialized sessions (defaults to `false`).
    pub include_empty: bool,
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

    /// Filters sessions by explicit project fingerprint (`git:<12>` or `dir:<12>`).
    #[must_use]
    pub fn with_project_id(mut self, project_id: impl Into<String>) -> Self {
        self.project_id = Some(project_id.into());
        self
    }

    /// Filters sessions by resolving project identity server-side from `project_cwd`.
    #[must_use]
    pub fn with_project_cwd(mut self, project_cwd: impl Into<String>) -> Self {
        self.project_cwd = Some(project_cwd.into());
        self
    }

    /// Filters sessions by exact working directory path.
    #[must_use]
    pub fn with_cwd(mut self, cwd: impl Into<String>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    /// Filters sessions by kind (`primary` or `subagent`).
    #[must_use]
    pub const fn with_kind(mut self, kind: SessionKind) -> Self {
        self.kind = Some(kind);
        self
    }

    /// Filters sessions by parent session ID (forks or subagents).
    #[must_use]
    pub fn with_parent_session_id(mut self, parent_session_id: SessionId) -> Self {
        self.parent_session_id = Some(parent_session_id);
        self
    }

    /// Filters sessions by case-insensitive substring query.
    #[must_use]
    pub fn with_query(mut self, q: impl Into<String>) -> Self {
        self.q = Some(q.into());
        self
    }

    /// Filters sessions by archive state.
    #[must_use]
    pub const fn with_archived(mut self, archived: ArchivedFilter) -> Self {
        self.archived = archived;
        self
    }

    /// Controls whether empty/unmaterialized sessions are included.
    #[must_use]
    pub const fn with_include_empty(mut self, include_empty: bool) -> Self {
        self.include_empty = include_empty;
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

/// Raw binary artifact payload with its validated IANA `Content-Type`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactBytes {
    /// IANA media type (for example `"text/plain; charset=utf-8"` or `"image/png"`).
    pub media_type: String,
    /// Exact raw bytes of the artifact.
    pub bytes: Vec<u8>,
}

/// 1-based line pagination parameters for [`crate::RpiClient::read_artifact_lines`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArtifactLinesQuery {
    /// 1-based starting line number (defaults to `1`).
    pub offset: usize,
    /// Maximum number of lines to return (defaults to `200`).
    pub limit: usize,
}

impl Default for ArtifactLinesQuery {
    fn default() -> Self {
        Self {
            offset: 1,
            limit: 200,
        }
    }
}

impl ArtifactLinesQuery {
    /// Creates a default line page query (`offset = 1`, `limit = 200`).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            offset: 1,
            limit: 200,
        }
    }

    /// Sets the 1-based starting line offset.
    #[must_use]
    pub const fn with_offset(mut self, offset: usize) -> Self {
        self.offset = offset;
        self
    }

    /// Sets the maximum line count.
    #[must_use]
    pub const fn with_limit(mut self, limit: usize) -> Self {
        self.limit = limit;
        self
    }
}

/// Query parameters for [`crate::RpiClient::export_session`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportSessionQuery {
    /// Target export format (`markdown` or `json`).
    pub format: ExportFormat,
    /// Whether to redact secret tokens/keys before exporting (defaults to `true`).
    pub redact: bool,
}

impl Default for ExportSessionQuery {
    fn default() -> Self {
        Self {
            format: ExportFormat::Markdown,
            redact: true,
        }
    }
}

impl ExportSessionQuery {
    /// Creates a default Markdown export query with redaction enabled.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            format: ExportFormat::Markdown,
            redact: true,
        }
    }

    /// Sets the export format.
    #[must_use]
    pub const fn with_format(mut self, format: ExportFormat) -> Self {
        self.format = format;
        self
    }

    /// Sets whether secrets are redacted before export.
    #[must_use]
    pub const fn with_redact(mut self, redact: bool) -> Self {
        self.redact = redact;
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
