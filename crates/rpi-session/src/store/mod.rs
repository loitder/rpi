//! Lock-free read-only multi-session store (`SessionStore`) with `meta.json` O(1) listing,
//! multi-dimensional search, short-prefix resolution, forking, and offline maintenance operations.

mod fork;
mod ops;

use crate::{
    ArtifactBlob, ArtifactStore, ItemQuery, LiveSessionOverlay, RunQuery, SessionMeta,
    SessionState, StoreError, error,
    state::resolve_limit,
    storage::{ARTIFACTS_DIR, EVENTS_FILE, FileLog, read_fresh_meta},
};
use rpi_protocol::{
    ArchivedFilter, ArtifactId, ArtifactLinesPage, ExportFormat, Item, ItemId, ListPage, Run,
    Session, SessionId, SessionKind, SessionStorage, SessionTreeView, StepSummary,
};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::SystemTime,
};

/// Multi-dimensional query parameters for [`SessionStore::list`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionListQuery {
    /// Filter by stable project fingerprint (`git:<sha12>` or `dir:<sha12>`).
    pub project_id: Option<String>,
    /// Filter by exact canonical working directory.
    pub cwd: Option<String>,
    /// Filter by derived session kind (`Some(Primary)` excludes subagents; `None` includes all).
    pub kind: Option<SessionKind>,
    /// Filter by source/parent session identity (matches both `Fork` and `Subagent` origins).
    pub parent_session_id: Option<SessionId>,
    /// Case-insensitive substring query matching title, session ID, Git branch, preview, or cwd.
    pub q: Option<String>,
    /// Archive visibility filter (defaults to [`ArchivedFilter::False`]).
    pub archived: ArchivedFilter,
    /// When `false` (default), hides empty sessions with 0 items and 0 runs.
    pub include_empty: bool,
    /// Opaque pagination cursor (`ses_*`).
    pub cursor: Option<String>,
    /// Maximum number of sessions per page (default 50, capped at 200).
    pub limit: Option<usize>,
}

/// Optional overrides when forking a session via [`SessionStore::fork`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForkOptions {
    /// Optional inclusive node or UI item boundary to fork from (`None` forks at active `head`).
    pub from_item_id: Option<ItemId>,
    /// Optional title for the forked child session (inherits source title when `None`).
    pub title: Option<String>,
    /// Optional metadata map for the forked child session (inherits source metadata when `None`).
    pub metadata: Option<BTreeMap<String, String>>,
}

/// Offline metadata patch applied to an unlocked persisted session via [`SessionStore::update_metadata`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OfflineMetadataPatch {
    /// Optional replacement user title.
    pub title: Option<String>,
    /// Optional replacement metadata map.
    pub metadata: Option<BTreeMap<String, String>>,
    /// Optional archive state change (`Some(true)` archives, `Some(false)` unarchives).
    pub archived: Option<bool>,
}

/// Export formatting and redaction options for [`SessionStore::export`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportOptions {
    /// Output format (`markdown` or `json`).
    pub format: ExportFormat,
    /// Redact common credential/secret patterns before returning output.
    pub redact: bool,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            format: ExportFormat::Markdown,
            redact: true,
        }
    }
}

#[derive(Debug, Clone)]
struct CachedSummary {
    modified: SystemTime,
    events_len: u64,
    session: Session,
}

/// Cheaply cloneable multi-session archive providing lock-free read-only queries and lock-checked
/// offline operations over `$RPI_HOME/sessions/ses_*/`.
///
/// Read operations never acquire write locks, never modify files, never trigger tail repair, and
/// never spawn a session owner. Listings take the O(1) `meta.json` fast path whenever
/// `meta.eventsLen == stat(events.jsonl).len()`, transparently falling back to lock-free JSONL
/// replay on any mismatch.
#[derive(Debug, Clone)]
pub struct SessionStore {
    root: PathBuf,
    cache: Arc<RwLock<HashMap<SessionId, CachedSummary>>>,
}

impl SessionStore {
    /// Creates a store rooted at `root`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Returns the root directory storing `ses_*/` session directories.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Returns the directory path `<root>/<id>` for a validated [`SessionId`].
    #[must_use]
    pub fn session_dir(&self, id: &SessionId) -> PathBuf {
        self.root.join(id.as_str())
    }

    /// Returns a lock-free read-only [`ArtifactStore`] bound to `<root>/<id>/artifacts`.
    #[must_use]
    pub fn artifacts(&self, id: &SessionId) -> ArtifactStore {
        ArtifactStore::read_only_dir(self.session_dir(id).join(ARTIFACTS_DIR))
    }

    /// Lists persisted sessions on disk without acquiring write locks (`loaded: false`).
    ///
    /// # Errors
    /// Returns [`StoreError::Invalid`], [`StoreError::InvalidCursor`], or [`StoreError::Io`].
    pub fn list(&self, query: SessionListQuery) -> Result<ListPage<Session>, StoreError> {
        let mut sessions = Vec::new();
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return paginate_sessions(sessions, query.cursor.as_deref(), query.limit);
            }
            Err(source) => return Err(error::io(&self.root, source)),
        };

        let canonical_filter_cwd = query.cwd.as_deref().map(|c| {
            fs::canonicalize(c).map_or_else(|_| c.to_owned(), |p| p.display().to_string())
        });
        let needle = query
            .q
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let mut seen_ids = HashSet::new();

        for entry in entries {
            let entry = entry.map_err(|source| error::io(&self.root, source))?;
            let dir = entry.path();
            let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            let Ok(id) = name.parse::<SessionId>() else {
                continue;
            };
            if !dir.is_dir() {
                continue;
            }
            let events_path = dir.join(EVENTS_FILE);
            let meta = match fs::metadata(&events_path) {
                Ok(m) if m.is_file() => m,
                Ok(_) => continue,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(source) => return Err(error::io(&events_path, source)),
            };
            seen_ids.insert(id.clone());

            let events_len = meta.len();
            let modified = meta.modified().ok();
            let session = match self.load_summary_fast(&dir, &id, events_len, modified) {
                Ok(Some(session)) => session,
                Ok(None)
                | Err(StoreError::NotFound(_))
                | Err(StoreError::Corrupt { .. })
                | Err(StoreError::UnsupportedSchemaVersion { .. }) => continue,
                Err(err) => return Err(err),
            };

            if !matches_session_query(
                &session,
                &query,
                canonical_filter_cwd.as_deref(),
                needle.as_deref(),
            ) {
                continue;
            }
            sessions.push(session);
        }

        if let Ok(mut guard) = self.cache.write() {
            guard.retain(|id, _| seen_ids.contains(id));
        }
        sessions.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        paginate_sessions(sessions, query.cursor.as_deref(), query.limit)
    }

    /// Returns all persisted [`SessionId`]s on disk matching `prefix`.
    ///
    /// Matches either full IDs starting with `prefix` (for example `"ses_01JXYZ"`) or bare
    /// suffixes when `prefix` does not start with `"ses_"`.
    ///
    /// # Errors
    /// Returns [`StoreError::Invalid`] if `prefix` is blank, or [`StoreError::Io`].
    pub fn find_by_prefix(&self, prefix: &str) -> Result<Vec<SessionId>, StoreError> {
        let trimmed = prefix.trim();
        if trimmed.is_empty() {
            return Err(StoreError::Invalid(
                "session prefix must not be blank".into(),
            ));
        }
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(error::io(&self.root, source)),
        };
        let mut matches = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| error::io(&self.root, source))?;
            let dir = entry.path();
            if !dir.is_dir() || !dir.join(EVENTS_FILE).is_file() {
                continue;
            }
            let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Ok(id) = name.parse::<SessionId>() else {
                continue;
            };
            let is_match = id.as_str().starts_with(trimmed)
                || (!trimmed.starts_with(SessionId::PREFIX) && id.suffix().starts_with(trimmed));
            if is_match {
                matches.push(id);
            }
        }
        matches.sort();
        Ok(matches)
    }

    /// Uniquely resolves a persisted session ID prefix offline.
    ///
    /// # Errors
    /// Returns [`StoreError::NotFound`] when zero persisted sessions match,
    /// [`StoreError::AmbiguousPrefix`] when multiple match, or [`StoreError::Invalid`] if blank.
    pub fn resolve_prefix(&self, prefix: &str) -> Result<SessionId, StoreError> {
        let matches = self.find_by_prefix(prefix)?;
        match matches.len() {
            0 => {
                let fallback_id = prefix.trim().parse::<SessionId>().unwrap_or_else(|_| {
                    let sanitized: String = prefix
                        .trim()
                        .chars()
                        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                        .collect();
                    let suffix = if sanitized.is_empty() {
                        "unknown"
                    } else {
                        sanitized.as_str()
                    };
                    SessionId::from_suffix(suffix).expect("sanitized suffix is valid")
                });
                Err(StoreError::NotFound(fallback_id))
            }
            1 => Ok(matches.into_iter().next().expect("single match")),
            _ => Err(StoreError::AmbiguousPrefix {
                prefix: prefix.trim().to_owned(),
                candidates: matches,
            }),
        }
    }

    /// Reads one persisted session's summary without acquiring a write lock (`loaded: false`).
    ///
    /// # Errors
    /// Returns [`StoreError::NotFound`], [`StoreError::UnsupportedSchemaVersion`], or [`StoreError::Corrupt`].
    pub fn read_session(&self, id: &SessionId) -> Result<Session, StoreError> {
        let state = self.read_state(id)?;
        Ok(state.session_snapshot(LiveSessionOverlay::persisted(
            state.inferred_persisted_status(),
        )))
    }

    /// Lock-free replays `ses_xxx/events.jsonl` into a full deterministic [`SessionState`].
    ///
    /// # Errors
    /// Returns [`StoreError::NotFound`], [`StoreError::UnsupportedSchemaVersion`],
    /// [`StoreError::Corrupt`], or [`StoreError::Io`].
    pub fn read_state(&self, id: &SessionId) -> Result<SessionState, StoreError> {
        let dir = self.session_dir(id);
        let (records, _len) = match FileLog::read_readonly(&dir) {
            Ok(pair) => pair,
            Err(StoreError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
                return Err(StoreError::NotFound(id.clone()));
            }
            Err(err) => return Err(err),
        };
        if records.is_empty() {
            return Err(StoreError::Corrupt {
                record_seq: 1,
                reason: "missing complete session header".into(),
            });
        }
        SessionState::replay(records)
    }

    /// Reads paginated active-branch [`Item`]s of an unloaded session without write locks.
    ///
    /// # Errors
    /// Returns [`StoreError::NotFound`], [`StoreError::Corrupt`], or [`StoreError::InvalidCursor`].
    pub fn read_items(
        &self,
        id: &SessionId,
        query: ItemQuery,
    ) -> Result<ListPage<Item>, StoreError> {
        self.read_state(id)?.query_items(query)
    }

    /// Reads paginated [`Run`]s of an unloaded session without write locks.
    ///
    /// # Errors
    /// Returns [`StoreError::NotFound`], [`StoreError::Corrupt`], or [`StoreError::InvalidCursor`].
    pub fn read_runs(&self, id: &SessionId, query: RunQuery) -> Result<ListPage<Run>, StoreError> {
        self.read_state(id)?.query_runs(query)
    }

    /// Reads paginated [`StepSummary`] records across a session (or filtered to one run) without write locks.
    ///
    /// # Errors
    /// Returns [`StoreError::NotFound`], [`StoreError::UnknownRun`], [`StoreError::Corrupt`], or
    /// [`StoreError::InvalidCursor`].
    pub fn read_steps(
        &self,
        id: &SessionId,
        query: crate::StepQuery,
    ) -> Result<ListPage<StepSummary>, StoreError> {
        self.read_state(id)?.query_steps(query)
    }

    /// Reads the lightweight immutable [`SessionTreeView`] skeleton without write locks.
    ///
    /// # Errors
    /// Returns [`StoreError::NotFound`] or [`StoreError::Corrupt`].
    pub fn read_tree(&self, id: &SessionId) -> Result<SessionTreeView, StoreError> {
        Ok(self.read_state(id)?.tree_view())
    }

    /// Reads one immutable [`crate::HistoryNode`] by node ID without write locks.
    ///
    /// # Errors
    /// Returns [`StoreError::NotFound`], [`StoreError::UnknownItem`], or [`StoreError::Corrupt`].
    pub fn read_node(
        &self,
        id: &SessionId,
        node_id: &ItemId,
    ) -> Result<crate::HistoryNode, StoreError> {
        self.read_state(id)?.get_node(node_id).cloned()
    }

    /// Reads approval requests recorded in `id` matching `filter` without write locks.
    ///
    /// # Errors
    /// Returns [`StoreError::NotFound`], [`StoreError::UnsupportedSchemaVersion`], or [`StoreError::Corrupt`].
    pub fn read_approvals(
        &self,
        id: &SessionId,
        filter: rpi_protocol::ApprovalStatusFilter,
    ) -> Result<Vec<rpi_protocol::ApprovalRequest>, StoreError> {
        Ok(self.read_state(id)?.approvals_list(filter))
    }

    /// Reads one approval request recorded in `id` by ID without write locks.
    ///
    /// # Errors
    /// Returns [`StoreError::NotFound`], [`StoreError::UnknownApproval`],
    /// [`StoreError::UnsupportedSchemaVersion`], or [`StoreError::Corrupt`].
    pub fn read_approval(
        &self,
        id: &SessionId,
        approval_id: &rpi_protocol::ApprovalId,
    ) -> Result<rpi_protocol::ApprovalRequest, StoreError> {
        self.read_state(id)?
            .approval_by_id(approval_id)
            .ok_or_else(|| StoreError::UnknownApproval(approval_id.clone()))
    }

    /// Reads raw UTF-8 lines from a session's text artifact without write locks.
    ///
    /// # Errors
    /// Returns [`StoreError::NotFound`], [`StoreError::ArtifactNotFound`],
    /// [`StoreError::NonTextArtifact`], or [`StoreError::Invalid`].
    pub fn read_artifact_lines(
        &self,
        id: &SessionId,
        artifact_id: &ArtifactId,
        offset: usize,
        limit: usize,
    ) -> Result<ArtifactLinesPage, StoreError> {
        if !self.session_dir(id).join(EVENTS_FILE).is_file() {
            return Err(StoreError::NotFound(id.clone()));
        }
        self.artifacts(id).read_lines(artifact_id, offset, limit)
    }

    /// Reads raw artifact bytes and media type without write locks.
    ///
    /// # Errors
    /// Returns [`StoreError::NotFound`], [`StoreError::ArtifactNotFound`], or [`StoreError::Io`].
    pub fn read_artifact_bytes(
        &self,
        id: &SessionId,
        artifact_id: &ArtifactId,
    ) -> Result<ArtifactBlob, StoreError> {
        if !self.session_dir(id).join(EVENTS_FILE).is_file() {
            return Err(StoreError::NotFound(id.clone()));
        }
        self.artifacts(id).read_bytes(artifact_id)
    }

    pub(crate) fn invalidate_cache(&self, id: &SessionId) {
        if let Ok(mut guard) = self.cache.write() {
            guard.remove(id);
        }
    }

    fn load_summary_fast(
        &self,
        dir: &Path,
        id: &SessionId,
        events_len: u64,
        modified: Option<SystemTime>,
    ) -> Result<Option<Session>, StoreError> {
        if let Some(mtime) = modified
            && let Ok(guard) = self.cache.read()
            && let Some(cached) = guard.get(id)
            && cached.events_len == events_len
            && cached.modified == mtime
        {
            return Ok(Some(cached.session.clone()));
        }

        // Fast path: validated meta.json sidecar with matching eventsLen.
        let session = if let Some(meta) = read_fresh_meta(dir, events_len) {
            session_from_meta(meta)
        } else {
            // Self-healing fallback: lock-free replay of events.jsonl.
            let (records, _) = FileLog::read_readonly(dir)?;
            if records.is_empty() {
                return Ok(None);
            }
            let state = SessionState::replay(records)?;
            state.session_snapshot(LiveSessionOverlay::persisted(
                state.inferred_persisted_status(),
            ))
        };

        if let Some(mtime) = modified
            && let Ok(mut guard) = self.cache.write()
        {
            guard.insert(
                id.clone(),
                CachedSummary {
                    modified: mtime,
                    events_len,
                    session: session.clone(),
                },
            );
        }
        Ok(Some(session))
    }
}

fn session_from_meta(meta: SessionMeta) -> Session {
    Session {
        id: meta.session_id,
        title: meta.title,
        title_source: meta.title_source,
        origin: meta.origin,
        cwd: meta.cwd,
        workspace: meta.workspace,
        loaded: false,
        storage: SessionStorage::Persisted,
        status: meta.status,
        model: meta.model,
        active_run_id: None,
        record_seq: meta.record_seq,
        event_seq: None,
        run_count: meta.run_count,
        item_count: meta.item_count,
        active_subscribers: 0,
        usage: meta.usage,
        last_message_preview: meta.last_message_preview,
        metadata: BTreeMap::new(),
        last_error: None,
        created_at: meta.created_at,
        updated_at: meta.updated_at,
        archived_at: meta.archived_at,
    }
}

/// Evaluates whether `session` satisfies all multi-dimensional filters in `query`.
///
/// Exposed `pub` so `ServerCore` uses the exact same matching semantics when merging live sessions
/// from `Runtime` with persisted sessions from [`SessionStore`].
#[must_use]
pub fn matches_session_filter(session: &Session, query: &SessionListQuery) -> bool {
    let canonical_filter_cwd = query
        .cwd
        .as_deref()
        .map(|c| fs::canonicalize(c).map_or_else(|_| c.to_owned(), |p| p.display().to_string()));
    let needle = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    matches_session_query(
        session,
        query,
        canonical_filter_cwd.as_deref(),
        needle.as_deref(),
    )
}

fn matches_session_query(
    session: &Session,
    query: &SessionListQuery,
    canonical_filter_cwd: Option<&str>,
    needle: Option<&str>,
) -> bool {
    if let Some(pid) = &query.project_id
        && session.workspace.project_id != *pid
    {
        return false;
    }
    if let Some(expected_cwd) = canonical_filter_cwd
        && !cwd_matches(&session.cwd, expected_cwd, query.cwd.as_deref())
    {
        return false;
    }
    if let Some(kind) = query.kind
        && session.origin.kind() != kind
    {
        return false;
    }
    if let Some(parent_id) = &query.parent_session_id
        && session.origin.parent_session_id() != Some(parent_id)
    {
        return false;
    }
    match query.archived {
        ArchivedFilter::False if session.archived_at.is_some() => return false,
        ArchivedFilter::True if session.archived_at.is_none() => return false,
        _ => {}
    }
    if !query.include_empty && session.item_count == 0 && session.run_count == 0 {
        return false;
    }
    if let Some(q) = needle {
        let hit = session.id.as_str().to_ascii_lowercase().contains(q)
            || session
                .title
                .as_deref()
                .is_some_and(|t| t.to_ascii_lowercase().contains(q))
            || session
                .workspace
                .git_branch
                .as_deref()
                .is_some_and(|b| b.to_ascii_lowercase().contains(q))
            || session
                .last_message_preview
                .as_deref()
                .is_some_and(|p| p.to_ascii_lowercase().contains(q))
            || session.cwd.to_ascii_lowercase().contains(q);
        if !hit {
            return false;
        }
    }
    true
}

fn cwd_matches(session_cwd: &str, canonical_filter: &str, raw_filter: Option<&str>) -> bool {
    if session_cwd == canonical_filter || raw_filter == Some(session_cwd) {
        return true;
    }
    if let Ok(canon_session) = fs::canonicalize(session_cwd)
        && canon_session.display().to_string() == canonical_filter
    {
        return true;
    }
    false
}

/// Paginates an already-sorted slice of [`Session`] snapshots using `ses_*` cursor semantics.
///
/// # Errors
/// Returns [`StoreError::Invalid`] for zero limit or [`StoreError::InvalidCursor`].
pub fn paginate_sessions(
    sessions: Vec<Session>,
    cursor: Option<&str>,
    limit: Option<usize>,
) -> Result<ListPage<Session>, StoreError> {
    let limit = resolve_limit(limit)?;
    let start = if let Some(cursor) = cursor {
        let cursor_id: SessionId = cursor
            .parse()
            .map_err(|_| StoreError::InvalidCursor(format!("invalid session cursor: {cursor}")))?;
        let pos = sessions
            .iter()
            .position(|s| s.id == cursor_id)
            .ok_or_else(|| {
                StoreError::InvalidCursor(format!("session cursor not found: {cursor}"))
            })?;
        pos + 1
    } else {
        0
    };
    let slice: Vec<Session> = sessions.into_iter().skip(start).take(limit + 1).collect();
    let has_more = slice.len() > limit;
    let data: Vec<Session> = slice.into_iter().take(limit).collect();
    let next_cursor = if has_more {
        data.last().map(|s| s.id.to_string())
    } else {
        None
    };
    Ok(ListPage {
        data,
        has_more,
        next_cursor,
        meta: None,
    })
}
