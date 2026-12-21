//! Single-writer session log handle (`SessionLog`) supporting Memory, Draft, and Persisted modes.

use crate::{
    ArtifactStore, LogEvent, LogPayload, LogRecord, NodeKind, SCHEMA_VERSION, SessionHeader,
    SessionState, StoreError, TaggedHeader,
    identity::{detect_workspace_identity, fresh_session_id},
    storage::{ARTIFACTS_DIR, FileLog, clean_orphan_tmp_files},
};
use rpi_protocol::{
    RecoverySummary, Sequence, SessionId, SessionModelRef, SessionOrigin, SessionStorage,
    Timestamp, TitleSource, WorkspaceIdentity,
};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

/// Initialization parameters for creating a new [`SessionLog`].
#[derive(Debug, Clone)]
pub struct CreateSessionOptions {
    /// Optional explicit session ID (`None` generates one via [`fresh_session_id`]).
    pub session_id: Option<SessionId>,
    /// Working directory bound to the session (canonicalized best-effort on creation).
    pub cwd: PathBuf,
    /// Optional pre-detected [`WorkspaceIdentity`] (`None` auto-detects from `cwd`).
    pub workspace: Option<WorkspaceIdentity>,
    /// Initial bound model profile reference.
    pub model: SessionModelRef,
    /// Session provenance (`user`, `fork`, or `subagent`).
    pub origin: SessionOrigin,
    /// Optional explicit title (recorded with [`TitleSource::User`] when provided).
    pub title: Option<String>,
    /// Initial arbitrary client metadata.
    pub metadata: BTreeMap<String, String>,
    /// Optional artifact byte quota when running in [`SessionStorage::Memory`] mode (default 32 MiB).
    pub memory_artifact_limit_bytes: Option<u64>,
}

/// Return value of [`SessionLog::open`]: the exclusive write handle plus optional crash recovery info.
#[derive(Debug)]
pub struct OpenedSession {
    /// Exclusive write handle to the opened session directory.
    pub log: SessionLog,
    /// Present when physical tail repair or logical recovery settled interrupted work.
    pub recovery: Option<RecoverySummary>,
}

/// Durable commit receipt returned by [`SessionLog::commit`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommittedRecord {
    /// Assigned strictly contiguous 1-based durable sequence number.
    pub record_seq: Sequence,
    /// UTC commit timestamp.
    pub timestamp: Timestamp,
}

#[derive(Debug)]
struct DraftState {
    store_root: PathBuf,
    header: SessionHeader,
    header_timestamp: Timestamp,
    buffered: Vec<(Sequence, Timestamp, LogEvent)>,
}

#[derive(Debug)]
enum LogBackend {
    Memory,
    Draft(Box<DraftState>),
    Persisted(FileLog),
}

/// Exclusive single-writer handle encapsulating validation, lazy Draft materialization,
/// `sync_data()` durability barriers, state-machine updates, and `meta.json` refreshes.
#[derive(Debug)]
pub struct SessionLog {
    backend: LogBackend,
    state: SessionState,
    artifacts: ArtifactStore,
}

impl SessionLog {
    /// Creates an ephemeral in-memory session (`SessionStorage::Memory`) that never touches disk.
    ///
    /// # Errors
    /// Returns [`StoreError::Invalid`] if `options.cwd` is empty.
    pub fn create_memory(options: CreateSessionOptions) -> Result<Self, StoreError> {
        let (header, created_at) = build_header(&options)?;
        let artifacts = ArtifactStore::memory(options.memory_artifact_limit_bytes);
        let state = SessionState::from_header(header, created_at);
        Ok(Self {
            backend: LogBackend::Memory,
            state,
            artifacts,
        })
    }

    /// Creates a lazy-materialized draft session (`SessionStorage::Draft`).
    ///
    /// Zero files or directories are created on disk. Committing `EnvironmentSnapshot` stays
    /// buffered in memory; the first substantive event (such as `RunAccepted` or
    /// `SessionMetadataUpdated`) or an explicit [`Self::materialize`] call atomically creates
    /// `<store_root>/<session_id>/`, acquires the exclusive lock, flushes buffered artifacts and
    /// records, and transitions to `SessionStorage::Persisted`.
    ///
    /// # Errors
    /// Returns [`StoreError::Invalid`] if `options.cwd` is empty.
    pub fn create_draft(
        store_root: impl Into<PathBuf>,
        options: CreateSessionOptions,
    ) -> Result<Self, StoreError> {
        let (header, created_at) = build_header(&options)?;
        let state = SessionState::from_header(header.clone(), created_at.clone());
        Ok(Self {
            backend: LogBackend::Draft(Box::new(DraftState {
                store_root: store_root.into(),
                header,
                header_timestamp: created_at,
                buffered: Vec::new(),
            })),
            state,
            artifacts: ArtifactStore::draft(),
        })
    }

    /// Immediately creates `<store_root>/<session_id>/`, acquires the exclusive file lock, writes
    /// line 1 `Header` + `meta.json`, and returns a `SessionStorage::Persisted` handle.
    ///
    /// # Errors
    /// Returns [`StoreError::Invalid`], [`StoreError::Io`], or [`StoreError::Locked`].
    pub fn create_persisted(
        store_root: impl Into<PathBuf>,
        options: CreateSessionOptions,
    ) -> Result<Self, StoreError> {
        let mut log = Self::create_draft(store_root, options)?;
        log.materialize()?;
        Ok(log)
    }

    /// Opens an existing materialized session directory (`<store_root>/<id>/`):
    ///
    /// 1. Acquires an exclusive non-blocking lock on `events.jsonl` (fails fast with `Locked`).
    /// 2. Backs up and truncates any incomplete trailing line into `backups/`.
    /// 3. Cleans orphaned `.*.tmp` files left by crashed writes.
    /// 4. Replays Schema v4 records into [`SessionState`].
    /// 5. Performs deterministic logical recovery (expiring pending approvals, closing unsettled
    ///    tool calls without replaying tools, settling interrupted runs) and refreshes `meta.json`.
    ///
    /// # Errors
    /// Returns [`StoreError::NotFound`], [`StoreError::Locked`],
    /// [`StoreError::UnsupportedSchemaVersion`], [`StoreError::Corrupt`], or [`StoreError::Io`].
    pub fn open(session_dir: impl AsRef<Path>) -> Result<OpenedSession, StoreError> {
        let session_dir = session_dir.as_ref();
        let (mut file_log, loaded) = match FileLog::open(session_dir) {
            Ok(pair) => pair,
            Err(StoreError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
                let id = session_dir
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|s| s.parse::<SessionId>().ok());
                if let Some(id) = id {
                    return Err(StoreError::NotFound(id));
                }
                return Err(StoreError::Io {
                    path: session_dir.to_path_buf(),
                    source,
                });
            }
            Err(err) => return Err(err),
        };

        let truncated_tail_bytes = file_log.repair_tail(loaded.tail)?;
        let _ = clean_orphan_tmp_files(session_dir, false);
        let state = SessionState::replay(loaded.records)?;
        let artifacts = ArtifactStore::persisted(session_dir.join(ARTIFACTS_DIR));

        let (recovery_events, mut recovery_summary) = state.build_recovery_events();
        recovery_summary.truncated_tail_bytes = truncated_tail_bytes;
        let has_recovery = recovery_summary.truncated_tail_bytes > 0
            || recovery_summary.interrupted_runs > 0
            || recovery_summary.expired_approvals > 0;

        let mut log = Self {
            backend: LogBackend::Persisted(file_log),
            state,
            artifacts,
        };
        if !recovery_events.is_empty() {
            log.commit_batch(recovery_events)?;
        }
        log.refresh_meta()?;
        Ok(OpenedSession {
            log,
            recovery: has_recovery.then_some(recovery_summary),
        })
    }

    /// Atomically commits one appendable [`LogEvent`] (validate → materialize if needed →
    /// `sync_data()` → `apply` → refresh `meta.json` at key boundaries).
    ///
    /// # Errors
    /// Returns [`StoreError::Invalid`], [`StoreError::InvalidCompactionBoundary`], or
    /// [`StoreError::Io`].
    pub fn commit(&mut self, event: LogEvent) -> Result<CommittedRecord, StoreError> {
        let mut receipts = self.commit_batch(vec![event])?;
        Ok(receipts
            .pop()
            .expect("single-event batch yields one receipt"))
    }

    /// Pre-validates and atomically commits a sequence of [`LogEvent`]s in a single `write_all`
    /// + `sync_data()` barrier (truncating back on I/O failure).
    ///
    /// # Errors
    /// Returns [`StoreError::Invalid`], [`StoreError::InvalidCompactionBoundary`], or
    /// [`StoreError::Io`].
    pub fn commit_batch(
        &mut self,
        events: Vec<LogEvent>,
    ) -> Result<Vec<CommittedRecord>, StoreError> {
        if events.is_empty() {
            return Ok(Vec::new());
        }

        // Pre-validate every event against a scratch clone so either all succeed or none apply.
        let mut scratch = self.state.clone();
        let mut planned: Vec<(Sequence, Timestamp, LogEvent)> = Vec::with_capacity(events.len());
        let mut next_seq = self.state.record_seq();
        for event in events {
            scratch.validate(&event)?;
            next_seq = next_seq
                .checked_next()
                .ok_or_else(|| StoreError::Invalid("record sequence exhausted".into()))?;
            let ts = Timestamp::now_utc();
            scratch.apply(event.clone(), next_seq, ts.clone());
            planned.push((next_seq, ts, event));
        }

        // Draft mode: keep pure EnvironmentSnapshot buffered in memory; materialize on any other event.
        if matches!(self.backend, LogBackend::Draft(_)) {
            let only_env_snapshots = planned
                .iter()
                .all(|(_, _, ev)| matches!(ev, LogEvent::EnvironmentSnapshot(_)));
            if only_env_snapshots {
                if let LogBackend::Draft(draft) = &mut self.backend {
                    let mut receipts = Vec::with_capacity(planned.len());
                    for (seq, ts, event) in planned {
                        self.state.apply(event.clone(), seq, ts.clone());
                        draft.buffered.push((seq, ts.clone(), event));
                        receipts.push(CommittedRecord {
                            record_seq: seq,
                            timestamp: ts,
                        });
                    }
                    return Ok(receipts);
                }
            } else {
                self.materialize()?;
            }
        }

        let should_refresh_meta = planned.iter().any(|(_, _, ev)| is_meta_boundary(ev));

        if let LogBackend::Persisted(file_log) = &mut self.backend {
            let mut encoded_batch = Vec::new();
            for (seq, ts, event) in &planned {
                let record = LogRecord {
                    schema_version: SCHEMA_VERSION,
                    record_seq: *seq,
                    timestamp: ts.clone(),
                    payload: LogPayload::Event(Box::new(event.clone())),
                };
                encoded_batch.extend_from_slice(&record.encode()?);
            }
            file_log.append_bytes(&encoded_batch)?;
        }

        let mut receipts = Vec::with_capacity(planned.len());
        for (seq, ts, event) in planned {
            self.state.apply(event, seq, ts.clone());
            receipts.push(CommittedRecord {
                record_seq: seq,
                timestamp: ts,
            });
        }

        if should_refresh_meta {
            self.refresh_meta()?;
        }
        Ok(receipts)
    }

    /// Explicitly transitions a `Draft` session into `Persisted`: creates `<store_root>/<id>/`,
    /// acquires the exclusive lock, flushes any buffered artifacts first, writes `[Header, ...]`
    /// with `sync_data()`, and writes `meta.json`.
    ///
    /// Idempotent when already `Persisted`.
    ///
    /// # Errors
    /// Returns [`StoreError::Invalid`] for `Memory` sessions, or [`StoreError::Io`]/[`StoreError::Locked`].
    pub fn materialize(&mut self) -> Result<(), StoreError> {
        let (store_root, header, header_timestamp, buffered) = match &mut self.backend {
            LogBackend::Persisted(_) => return Ok(()),
            LogBackend::Memory => {
                return Err(StoreError::Invalid(
                    "cannot materialize an ephemeral memory session".into(),
                ));
            }
            LogBackend::Draft(draft) => (
                draft.store_root.clone(),
                draft.header.clone(),
                draft.header_timestamp.clone(),
                draft.buffered.clone(),
            ),
        };

        let session_dir = store_root.join(header.session_id.as_str());
        let mut file_log = FileLog::create(&session_dir)?;

        // Write buffered artifacts BEFORE committing references into events.jsonl.
        self.artifacts
            .materialize_to(session_dir.join(ARTIFACTS_DIR))?;

        let mut batch = Vec::new();
        let header_record = LogRecord {
            schema_version: SCHEMA_VERSION,
            record_seq: Sequence::new(1),
            timestamp: header_timestamp,
            payload: LogPayload::Header(Box::new(TaggedHeader::Header(header))),
        };
        batch.extend_from_slice(&header_record.encode()?);
        for (seq, ts, event) in buffered {
            let record = LogRecord {
                schema_version: SCHEMA_VERSION,
                record_seq: seq,
                timestamp: ts,
                payload: LogPayload::Event(Box::new(event)),
            };
            batch.extend_from_slice(&record.encode()?);
        }
        file_log.append_bytes(&batch)?;
        let meta = self.state.to_meta(file_log.len());
        file_log.write_meta(&meta)?;
        self.backend = LogBackend::Persisted(file_log);
        Ok(())
    }

    /// Returns a cheaply cloneable, thread-safe handle to this session's [`ArtifactStore`].
    #[must_use]
    pub fn artifacts(&self) -> ArtifactStore {
        self.artifacts.clone()
    }

    /// Borrows the authoritative in-memory [`SessionState`].
    #[must_use]
    pub const fn state(&self) -> &SessionState {
        &self.state
    }

    /// Returns the current storage representation (`Memory`, `Draft`, or `Persisted`).
    #[must_use]
    pub const fn storage(&self) -> SessionStorage {
        match &self.backend {
            LogBackend::Memory => SessionStorage::Memory,
            LogBackend::Draft(_) => SessionStorage::Draft,
            LogBackend::Persisted(_) => SessionStorage::Persisted,
        }
    }

    /// Returns the on-disk session directory if this log is already `Persisted`.
    #[must_use]
    pub fn session_dir(&self) -> Option<&Path> {
        match &self.backend {
            LogBackend::Persisted(file_log) => Some(file_log.dir()),
            LogBackend::Memory | LogBackend::Draft(_) => None,
        }
    }

    /// Gracefully closes this log: refreshes final `meta.json` and releases the file lock if
    /// `Persisted`; leaves zero disk residue if still `Draft` or `Memory`.
    ///
    /// # Errors
    /// Returns [`StoreError::Io`] if writing the final `meta.json` fails.
    pub fn close(self) -> Result<(), StoreError> {
        if let LogBackend::Persisted(file_log) = &self.backend {
            let meta = self.state.to_meta(file_log.len());
            file_log.write_meta(&meta)?;
        }
        drop(self);
        Ok(())
    }

    fn refresh_meta(&self) -> Result<(), StoreError> {
        if let LogBackend::Persisted(file_log) = &self.backend {
            let meta = self.state.to_meta(file_log.len());
            file_log.write_meta(&meta)?;
        }
        Ok(())
    }
}

fn build_header(options: &CreateSessionOptions) -> Result<(SessionHeader, Timestamp), StoreError> {
    if options.cwd.as_os_str().is_empty() {
        return Err(StoreError::Invalid("cwd must not be empty".into()));
    }
    let canonical_cwd = fs::canonicalize(&options.cwd).unwrap_or_else(|_| options.cwd.clone());
    let workspace = match &options.workspace {
        Some(ws) => ws.clone(),
        None => detect_workspace_identity(&canonical_cwd)?,
    };
    let session_id = options.session_id.clone().unwrap_or_else(fresh_session_id);
    let created_at = Timestamp::now_utc();
    let title = options
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let title_source = title.as_ref().map(|_| TitleSource::User);
    let header = SessionHeader {
        session_id,
        cwd: canonical_cwd.to_string_lossy().into_owned(),
        workspace,
        origin: options.origin.clone(),
        model: options.model.clone(),
        title,
        title_source,
        metadata: options.metadata.clone(),
        created_at: created_at.clone(),
    };
    Ok((header, created_at))
}

fn is_meta_boundary(event: &LogEvent) -> bool {
    matches!(
        event,
        LogEvent::SessionMetadataUpdated(_)
            | LogEvent::EnvironmentSnapshot(_)
            | LogEvent::BranchSelected { .. }
            | LogEvent::RunSettled { .. }
            | LogEvent::HistoryNode {
                node: crate::HistoryNode {
                    kind: NodeKind::Compaction(_),
                    ..
                }
            }
    )
}
