//! Lock-free read-only session store, cursor pagination, and session forking.
use crate::{
    SessionError,
    session::{
        identity::{fresh_session_id, now_utc},
        persistence::Storage,
        record::{Fact, Record, SCHEMA_VERSION},
        state::SessionState,
    },
};
use rpi_protocol::{
    ArchivedFilter, Item, ItemId, ListMeta, ListPage, Run, RunId, Sequence, Session, SessionId,
    SessionModelRef, SessionTreeView, SortOrder, StepSummary,
};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::SystemTime,
};

const DEFAULT_PAGE_LIMIT: usize = 50;
const MAX_PAGE_LIMIT: usize = 200;

/// Filter criteria for listing persisted sessions in a [`SessionStore`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionListFilter {
    /// Optional working directory filter (matched against `Session::cwd`).
    pub cwd: Option<String>,
    /// Archive visibility filter (defaults to [`ArchivedFilter::False`]).
    pub archived: ArchivedFilter,
}

/// Filter, ordering, and pagination options for querying session [`Item`]s.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ItemQuery {
    /// Restrict results to items associated with one run.
    pub run_id: Option<RunId>,
    /// Restrict results to items associated with one 1-based step index.
    pub step_index: Option<usize>,
    /// Sort order (`asc` by default).
    pub order: SortOrder,
    /// Opaque pagination cursor from a previous [`ListPage::next_cursor`].
    pub cursor: Option<String>,
    /// Maximum number of items to return (defaults to 50, capped at 200).
    pub limit: Option<usize>,
}

/// Ordering and pagination options for querying session [`Run`]s.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunQuery {
    /// Sort order (`desc` by default, newest first).
    pub order: SortOrder,
    /// Opaque pagination cursor from a previous [`ListPage::next_cursor`].
    pub cursor: Option<String>,
    /// Maximum number of runs to return (defaults to 50, capped at 200).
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

/// Optional metadata overrides when forking a session via [`SessionStore::fork_session`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForkOptions {
    /// Optional title for the forked child session (inherits source title when `None`).
    pub title: Option<String>,
    /// Optional metadata map for the forked child session (inherits source metadata when `None`).
    pub metadata: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Clone)]
struct CachedSessionSummary {
    modified: SystemTime,
    len: u64,
    session: Session,
}

/// Lock-free read-only directory store for persisted `*.jsonl` sessions plus `fork_session`,
/// offline metadata updates, and lock-checked session deletion.
///
/// Read operations never acquire write locks, never modify log files, never trigger tail repair,
/// and never spawn a Session Owner. An in-process `(mtime, len)` summary cache avoids replaying
/// unchanged session transcripts on repeated `list_persisted` calls; JSONL logs remain the sole
/// source of truth.
#[derive(Debug, Clone)]
pub struct SessionStore {
    root: PathBuf,
    summary_cache: Arc<RwLock<HashMap<SessionId, CachedSessionSummary>>>,
}

impl SessionStore {
    /// Creates a store rooted at `root`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            summary_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Returns the root directory storing `ses_*.jsonl` logs.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Resolves the canonical log file path `<root>/<id>.jsonl` for a validated [`SessionId`].
    #[must_use]
    pub fn session_path(&self, id: &SessionId) -> PathBuf {
        self.root.join(format!("{id}.jsonl"))
    }

    /// Lists persisted sessions on disk without acquiring write locks (`loaded: false`).
    ///
    /// # Errors
    /// Fails on invalid cursor/limit parameters or directory read errors.
    pub fn list_persisted(
        &self,
        filter: SessionListFilter,
        cursor: Option<&str>,
        limit: Option<usize>,
    ) -> Result<ListPage<Session>, SessionError> {
        let mut sessions = Vec::new();
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return paginate_sessions(sessions, cursor, limit);
            }
            Err(source) => return Err(crate::error::io(&self.root, source)),
        };
        let canonical_filter_cwd = filter.cwd.as_deref().map(|c| {
            fs::canonicalize(c).map_or_else(|_| c.to_owned(), |p| p.display().to_string())
        });
        let mut seen_ids = HashSet::new();
        for entry in entries {
            let entry = entry.map_err(|source| crate::error::io(&self.root, source))?;
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let Ok(id) = stem.parse::<SessionId>() else {
                continue;
            };
            seen_ids.insert(id.clone());

            let stamp = match entry.metadata() {
                Ok(meta) => meta.modified().ok().map(|modified| (modified, meta.len())),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(source) => return Err(crate::error::io(&path, source)),
            };

            let cached = stamp.and_then(|(modified, len)| {
                self.summary_cache
                    .read()
                    .ok()
                    .and_then(|guard| guard.get(&id).cloned())
                    .filter(|entry| entry.modified == modified && entry.len == len)
                    .map(|entry| entry.session)
            });

            let session = if let Some(session) = cached {
                session
            } else {
                // When filtering by `cwd`, read only the first line (`Fact::Header`, whose `cwd` is
                // immutable) so unrelated projects in a shared `$RPI_HOME/sessions` directory are
                // skipped without replaying their full transcripts.
                if let Some(expected_cwd) = &canonical_filter_cwd {
                    match read_header_cwd_readonly(&path) {
                        Ok(Some(header_cwd)) => {
                            if !cwd_matches(&header_cwd, expected_cwd, filter.cwd.as_deref()) {
                                continue;
                            }
                        }
                        Ok(None) | Err(SessionError::Corrupt { .. }) => continue,
                        Err(SessionError::Io { source, .. })
                            if source.kind() == std::io::ErrorKind::NotFound =>
                        {
                            continue;
                        }
                        Err(err) => return Err(err),
                    }
                }
                let state = match load_state_readonly(&path, &id) {
                    Ok(Some(state)) => state,
                    Ok(None)
                    | Err(SessionError::NotFound(_))
                    | Err(SessionError::Corrupt { .. }) => continue,
                    Err(err) => return Err(err),
                };
                let session =
                    state.session_snapshot(false, state.inferred_persisted_status(), None, None);
                if let Some((modified, len)) = stamp
                    && let Ok(mut guard) = self.summary_cache.write()
                {
                    guard.insert(
                        id.clone(),
                        CachedSessionSummary {
                            modified,
                            len,
                            session: session.clone(),
                        },
                    );
                }
                session
            };

            if let Some(expected_cwd) = &canonical_filter_cwd
                && !cwd_matches(&session.cwd, expected_cwd, filter.cwd.as_deref())
            {
                continue;
            }
            match filter.archived {
                ArchivedFilter::False if session.archived_at.is_some() => continue,
                ArchivedFilter::True if session.archived_at.is_none() => continue,
                _ => {}
            }
            sessions.push(session);
        }
        if let Ok(mut guard) = self.summary_cache.write() {
            guard.retain(|id, _| seen_ids.contains(id));
        }
        // Newest updated first, tie-breaking deterministically by session ID descending.
        sessions.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        paginate_sessions(sessions, cursor, limit)
    }

    /// Reads one persisted session's metadata without acquiring a write lock (`loaded: false`).
    ///
    /// # Errors
    /// Returns [`SessionError::NotFound`] if the log does not exist, or [`SessionError::Corrupt`]
    /// if the log fails Schema v3 validation.
    pub fn read_session(&self, id: &SessionId) -> Result<Session, SessionError> {
        let state = self.load_required(id)?;
        Ok(state.session_snapshot(false, state.inferred_persisted_status(), None, None))
    }

    /// Reads paginated active-path items of a persisted session without acquiring a write lock.
    ///
    /// # Errors
    /// Fails if the session does not exist, is corrupt, or the query cursor/limit is invalid.
    pub fn read_items(
        &self,
        id: &SessionId,
        query: ItemQuery,
    ) -> Result<ListPage<Item>, SessionError> {
        let state = self.load_required(id)?;
        paginate_items(state.active_items(), query, state.record_seq)
    }

    /// Reads paginated runs of a persisted session without acquiring a write lock.
    ///
    /// # Errors
    /// Fails if the session does not exist, is corrupt, or the query cursor/limit is invalid.
    pub fn read_runs(
        &self,
        id: &SessionId,
        query: RunQuery,
    ) -> Result<ListPage<Run>, SessionError> {
        let state = self.load_required(id)?;
        let runs = state.all_runs(query.order, false);
        paginate_runs(runs, query.cursor.as_deref(), query.limit, state.record_seq)
    }

    /// Reads paginated step summaries for a run in a persisted session without acquiring a write lock.
    ///
    /// # Errors
    /// Fails if the session or run does not exist, the log is corrupt, or cursor/limit is invalid.
    pub fn read_steps(
        &self,
        id: &SessionId,
        run_id: &RunId,
        cursor: Option<&str>,
        limit: Option<usize>,
    ) -> Result<ListPage<StepSummary>, SessionError> {
        let state = self.load_required(id)?;
        let steps = state.run_steps(run_id)?;
        paginate_steps(steps, cursor, limit, state.record_seq)
    }

    /// Reads the complete immutable conversation tree of a persisted session without write locks.
    ///
    /// # Errors
    /// Fails if the session does not exist or is corrupt.
    pub fn read_tree(
        &self,
        id: &SessionId,
        include_items: bool,
    ) -> Result<SessionTreeView, SessionError> {
        let state = self.load_required(id)?;
        Ok(state.tree_view(include_items))
    }

    /// Forks a persisted session from its active branch up to inclusive `from_item` (or the active
    /// head when `None`), writing a brand-new independent `ses_*.jsonl` with `parent_session_id`
    /// set to `Some(source_id)` and returning the persisted [`Session`] metadata (`loaded: false`).
    ///
    /// # Errors
    /// Fails if `source_id` does not exist, `from_item` is missing or not a valid active-path
    /// boundary, or writing the new session log fails.
    pub fn fork_session(
        &self,
        source_id: &SessionId,
        from_item: Option<ItemId>,
        options: ForkOptions,
    ) -> Result<Session, SessionError> {
        let source = self.load_required(source_id)?;
        let entries = source.resolve_fork_entries(from_item.as_ref())?;
        let new_id = fresh_session_id();
        let target_path = self.session_path(&new_id);
        let mut log = Storage::create(&target_path)?;
        let created_at = now_utc();
        let header = Fact::Header {
            session_id: new_id.clone(),
            cwd: source.cwd.clone(),
            model: source.model.clone(),
            title: options.title.or_else(|| source.title.clone()),
            metadata: options.metadata.unwrap_or_else(|| source.metadata.clone()),
            parent_session_id: Some(source_id.clone()),
            created_at: created_at.clone(),
        };
        let mut child_state =
            SessionState::new(new_id.clone(), source.cwd.clone(), source.model.clone());
        let mut seq = Sequence::new(1);
        let header_record = Record {
            schema_version: SCHEMA_VERSION,
            record_seq: seq,
            timestamp: created_at.clone(),
            body: header.clone(),
        };
        child_state.validate(&header)?;
        log.append(&header_record)?;
        child_state.record_seq = seq;
        child_state.apply(header, created_at);

        for entry in entries {
            seq = seq
                .checked_next()
                .ok_or_else(|| SessionError::Invalid("record sequence exhausted".into()))?;
            let ts = entry.created_at.clone();
            let fact = Fact::Entry { entry };
            child_state.validate(&fact)?;
            let record = Record {
                schema_version: SCHEMA_VERSION,
                record_seq: seq,
                timestamp: ts.clone(),
                body: fact.clone(),
            };
            log.append(&record)?;
            child_state.record_seq = seq;
            child_state.apply(fact, ts);
        }
        log.sync_parent()?;
        drop(log);
        Ok(
            child_state.session_snapshot(
                false,
                child_state.inferred_persisted_status(),
                None,
                None,
            ),
        )
    }

    /// Updates persisted metadata (`title`, `metadata`, and/or `archived`) for an unloaded session
    /// without starting a full Session Owner, MCP connections, or model clients.
    ///
    /// Acquires a non-blocking exclusive file lock before appending `SessionMetadataUpdated`,
    /// failing with [`SessionError::Locked`] if another process holds the session open.
    ///
    /// # Errors
    /// Fails with [`SessionError::NotFound`] if the session does not exist, [`SessionError::Locked`]
    /// if locked by another owner, or [`SessionError::Corrupt`] if the log fails Schema v3 checks.
    pub fn update_persisted_metadata(
        &self,
        id: &SessionId,
        title: Option<String>,
        metadata: Option<BTreeMap<String, String>>,
        archived: Option<bool>,
    ) -> Result<Session, SessionError> {
        let path = self.session_path(id);
        let (mut storage, loaded) = match Storage::open(&path) {
            Ok(pair) => pair,
            Err(SessionError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                return Err(SessionError::NotFound(id.clone()));
            }
            Err(err) => return Err(err),
        };
        if loaded.records.is_empty() {
            return Err(SessionError::Corrupt {
                record_seq: 1,
                reason: "missing complete session header".into(),
            });
        }
        // Repair any trailing partial line while we hold the exclusive write lock so the appended
        // metadata record starts cleanly on a newline boundary.
        storage.repair_tail(loaded.tail)?;
        let mut state = replay_records(id, loaded.records)?;
        if title.is_some() || metadata.is_some() || archived.is_some() {
            let new_title = title.or_else(|| state.title.clone());
            let new_metadata = metadata.unwrap_or_else(|| state.metadata.clone());
            let updated_at = now_utc();
            let new_archived_at = match archived {
                Some(true) => Some(
                    state
                        .archived_at
                        .clone()
                        .unwrap_or_else(|| updated_at.clone()),
                ),
                Some(false) => None,
                None => state.archived_at.clone(),
            };
            let fact = Fact::SessionMetadataUpdated {
                title: new_title,
                metadata: new_metadata,
                archived_at: new_archived_at,
                model: None,
                updated_at: updated_at.clone(),
            };
            state.validate(&fact)?;
            let next_seq = state
                .record_seq
                .checked_next()
                .ok_or_else(|| SessionError::Invalid("record sequence exhausted".into()))?;
            let record = Record {
                schema_version: SCHEMA_VERSION,
                record_seq: next_seq,
                timestamp: updated_at.clone(),
                body: fact.clone(),
            };
            storage.append(&record)?;
            state.record_seq = next_seq;
            state.apply(fact, updated_at);
        }
        drop(storage);
        if let Ok(mut guard) = self.summary_cache.write() {
            guard.remove(id);
        }
        Ok(state.session_snapshot(false, state.inferred_persisted_status(), None, None))
    }

    /// Permanently removes a persisted session log from disk after verifying no live owner holds
    /// its exclusive file lock.
    ///
    /// # Errors
    /// Fails with [`SessionError::NotFound`] if the log does not exist, or [`SessionError::Locked`]
    /// if another active owner currently holds the log lock.
    pub fn delete_session(&self, id: &SessionId) -> Result<(), SessionError> {
        let path = self.session_path(id);
        match Storage::delete_locked(&path) {
            Ok(()) => {
                if let Ok(mut guard) = self.summary_cache.write() {
                    guard.remove(id);
                }
                Ok(())
            }
            Err(SessionError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                Err(SessionError::NotFound(id.clone()))
            }
            Err(err) => Err(err),
        }
    }

    fn load_required(&self, id: &SessionId) -> Result<SessionState, SessionError> {
        let path = self.session_path(id);
        match load_state_readonly(&path, id)? {
            Some(state) => Ok(state),
            None => Err(SessionError::Corrupt {
                record_seq: 1,
                reason: "missing complete session header".into(),
            }),
        }
    }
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

fn read_header_cwd_readonly(path: &Path) -> Result<Option<String>, SessionError> {
    let Some(record) = Storage::read_first_record_readonly(path)? else {
        return Ok(None);
    };
    if record.record_seq.value() != 1 {
        return Err(SessionError::Corrupt {
            record_seq: record.record_seq.value(),
            reason: "missing session header".into(),
        });
    }
    match record.body {
        Fact::Header { cwd, .. } => Ok(Some(cwd.display().to_string())),
        _ => Err(SessionError::Corrupt {
            record_seq: 1,
            reason: "missing session header".into(),
        }),
    }
}

fn load_state_readonly(path: &Path, id: &SessionId) -> Result<Option<SessionState>, SessionError> {
    let records = match Storage::read_readonly(path) {
        Ok(records) => records,
        Err(SessionError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
            return Err(SessionError::NotFound(id.clone()));
        }
        Err(err) => return Err(err),
    };
    if records.is_empty() {
        return Ok(None);
    }
    replay_records(id, records).map(Some)
}

fn replay_records(id: &SessionId, records: Vec<Record>) -> Result<SessionState, SessionError> {
    let mut state = SessionState::new(
        id.clone(),
        PathBuf::new(),
        SessionModelRef {
            id: String::new(),
            provider: None,
        },
    );
    for record in records {
        if record.record_seq.value() == 1 && !matches!(record.body, Fact::Header { .. }) {
            return Err(SessionError::Corrupt {
                record_seq: 1,
                reason: "missing session header".into(),
            });
        }
        state
            .validate(&record.body)
            .map_err(|error| SessionError::Corrupt {
                record_seq: record.record_seq.value(),
                reason: error.to_string(),
            })?;
        state.record_seq = record.record_seq;
        state.apply(record.body, record.timestamp);
    }
    Ok(state)
}

fn resolve_limit(limit: Option<usize>) -> Result<usize, SessionError> {
    match limit {
        Some(0) => Err(SessionError::Invalid("limit must be positive".into())),
        Some(n) => Ok(n.min(MAX_PAGE_LIMIT)),
        None => Ok(DEFAULT_PAGE_LIMIT),
    }
}

pub(crate) fn paginate_sessions(
    sessions: Vec<Session>,
    cursor: Option<&str>,
    limit: Option<usize>,
) -> Result<ListPage<Session>, SessionError> {
    let limit = resolve_limit(limit)?;
    let start = if let Some(cursor) = cursor {
        let cursor_id: SessionId = cursor.parse().map_err(|_| {
            SessionError::InvalidCursor(format!("invalid session cursor: {cursor}"))
        })?;
        let pos = sessions
            .iter()
            .position(|s| s.id == cursor_id)
            .ok_or_else(|| {
                SessionError::InvalidCursor(format!("session cursor not found: {cursor}"))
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

pub(crate) fn paginate_items(
    mut items: Vec<Item>,
    query: ItemQuery,
    record_seq: Sequence,
) -> Result<ListPage<Item>, SessionError> {
    let limit = resolve_limit(query.limit)?;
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
            .map_err(|_| SessionError::InvalidCursor(format!("invalid item cursor: {cursor}")))?;
        let pos = items
            .iter()
            .position(|item| item.id() == &cursor_id)
            .ok_or_else(|| {
                SessionError::InvalidCursor(format!("item cursor not found: {cursor}"))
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
            record_seq: Some(record_seq),
        }),
    })
}

pub(crate) fn paginate_runs(
    runs: Vec<Run>,
    cursor: Option<&str>,
    limit: Option<usize>,
    record_seq: Sequence,
) -> Result<ListPage<Run>, SessionError> {
    let limit = resolve_limit(limit)?;
    let start = if let Some(cursor) = cursor {
        let cursor_id: RunId = cursor
            .parse()
            .map_err(|_| SessionError::InvalidCursor(format!("invalid run cursor: {cursor}")))?;
        let pos = runs
            .iter()
            .position(|run| run.id == cursor_id)
            .ok_or_else(|| {
                SessionError::InvalidCursor(format!("run cursor not found: {cursor}"))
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
            record_seq: Some(record_seq),
        }),
    })
}

pub(crate) fn paginate_steps(
    steps: Vec<StepSummary>,
    cursor: Option<&str>,
    limit: Option<usize>,
    record_seq: Sequence,
) -> Result<ListPage<StepSummary>, SessionError> {
    let limit = resolve_limit(limit)?;
    let start = if let Some(cursor) = cursor {
        let step_index: usize =
            cursor.parse().ok().filter(|n| *n > 0).ok_or_else(|| {
                SessionError::InvalidCursor(format!("invalid step cursor: {cursor}"))
            })?;
        let pos = steps
            .iter()
            .position(|step| step.step_index == step_index)
            .ok_or_else(|| {
                SessionError::InvalidCursor(format!("step cursor not found: {cursor}"))
            })?;
        pos + 1
    } else {
        0
    };
    let slice: Vec<StepSummary> = steps.into_iter().skip(start).take(limit + 1).collect();
    let has_more = slice.len() > limit;
    let data: Vec<StepSummary> = slice.into_iter().take(limit).collect();
    let next_cursor = if has_more {
        data.last().map(|step| step.step_index.to_string())
    } else {
        None
    };
    Ok(ListPage {
        data,
        has_more,
        next_cursor,
        meta: Some(ListMeta {
            record_seq: Some(record_seq),
        }),
    })
}
