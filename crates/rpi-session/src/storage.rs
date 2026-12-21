//! Schema v4 single-session directory layout, exclusive file locks, tail repair, and `meta.json`.

use crate::{
    StoreError, error,
    identity::fresh_session_id,
    record::{LogRecord, SCHEMA_VERSION},
};
use rpi_protocol::{
    Sequence, SessionId, SessionModelRef, SessionOrigin, SessionStatus, Timestamp, TitleSource,
    Usage, WorkspaceIdentity,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

pub(crate) const EVENTS_FILE: &str = "events.jsonl";
pub(crate) const META_FILE: &str = "meta.json";
pub(crate) const ARTIFACTS_DIR: &str = "artifacts";
pub(crate) const BACKUPS_DIR: &str = "backups";

/// ~600B derived summary sidecar written to `ses_xxx/meta.json` for O(1) cold-start listing.
///
/// Never treated as the source of truth: [`crate::SessionStore`] validates `schema_version == 4` and
/// `events_len == stat(events.jsonl).len()` and falls back to lock-free `events.jsonl` replay on
/// any mismatch or corruption.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionMeta {
    /// Must equal [`SCHEMA_VERSION`] (`4`).
    pub schema_version: u32,
    /// Exact byte length of `events.jsonl` when this sidecar was generated (drift guard).
    pub events_len: u64,
    /// Durable commit sequence number at the time this sidecar was generated.
    pub record_seq: Sequence,
    /// Stable session identity (`ses_*`).
    pub session_id: SessionId,
    /// Authoritative session origin (`user`, `fork`, or `subagent`).
    #[serde(default)]
    pub origin: SessionOrigin,
    /// Canonical working directory bound to this session.
    pub cwd: String,
    /// Project identity and Git workspace metadata orthogonal to `cwd`.
    pub workspace: WorkspaceIdentity,
    /// Optional display title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Provenance of [`Self::title`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_source: Option<TitleSource>,
    /// Configured model reference.
    pub model: SessionModelRef,
    /// Persisted inferred status (`idle`, `busy`, or `requires_action`).
    pub status: SessionStatus,
    /// Total number of accepted runs.
    pub run_count: u64,
    /// Number of projected UI items on the active branch.
    pub item_count: u64,
    /// Cumulative token usage across runs.
    pub usage: Usage,
    /// Concise single-line preview of the most recent active-branch message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message_preview: Option<String>,
    /// UTC creation timestamp.
    pub created_at: Timestamp,
    /// UTC last-updated timestamp.
    pub updated_at: Timestamp,
    /// UTC archive timestamp, if archived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<Timestamp>,
}

/// Exclusive write handle on a materialized `ses_xxx/` directory and its locked `events.jsonl`.
#[derive(Debug)]
pub(crate) struct FileLog {
    dir: PathBuf,
    events_path: PathBuf,
    file: File,
    len: u64,
}

pub(crate) struct LoadedFileLog {
    pub records: Vec<LogRecord>,
    pub tail: Option<Tail>,
}

pub(crate) struct Tail {
    valid_end: u64,
    pub bytes: Vec<u8>,
}

impl FileLog {
    /// Atomically initializes a brand-new `ses_xxx/` directory (`0700`) and acquires an exclusive
    /// non-blocking file lock on `events.jsonl` (`0600`).
    pub fn create(session_dir: &Path) -> Result<Self, StoreError> {
        create_durable_directories(session_dir)?;
        let events_path = session_dir.join(EVENTS_FILE);
        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let file = opts
            .open(&events_path)
            .map_err(|source| error::io(&events_path, source))?;
        lock_file(&file, &events_path)?;
        sync_directory(session_dir)?;
        Ok(Self {
            dir: session_dir.to_path_buf(),
            events_path,
            file,
            len: 0,
        })
    }

    /// Opens an existing `ses_xxx/` directory, acquires an exclusive non-blocking lock on
    /// `events.jsonl`, verifies the path was not concurrently renamed away by a deleter, and
    /// parses all complete NDJSON lines plus any trailing incomplete tail.
    pub fn open(session_dir: &Path) -> Result<(Self, LoadedFileLog), StoreError> {
        let events_path = session_dir.join(EVENTS_FILE);
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&events_path)
            .map_err(|source| error::io(&events_path, source))?;
        lock_file(&file, &events_path)?;
        // Guard against delete-vs-open TOCTOU: if another process renamed `session_dir` to
        // `.deleting-*` right before we locked the fd, `events_path` no longer exists.
        if !events_path.exists() {
            return Err(error::io(
                &events_path,
                std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "session directory removed concurrently",
                ),
            ));
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|source| error::io(&events_path, source))?;
        let len = bytes.len() as u64;
        let (records, tail) = parse_bytes(&bytes)?;
        Ok((
            Self {
                dir: session_dir.to_path_buf(),
                events_path,
                file,
                len,
            },
            LoadedFileLog { records, tail },
        ))
    }

    /// Reads complete Schema v4 records without acquiring any write lock or modifying disk.
    /// Trailing partial bytes (from a crash or concurrent in-flight append) are safely ignored.
    pub fn read_readonly(session_dir: &Path) -> Result<(Vec<LogRecord>, u64), StoreError> {
        let events_path = session_dir.join(EVENTS_FILE);
        let mut file =
            File::open(&events_path).map_err(|source| error::io(&events_path, source))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|source| error::io(&events_path, source))?;
        let len = bytes.len() as u64;
        let (records, _ignored_tail) = parse_bytes(&bytes)?;
        Ok((records, len))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    /// Appends one or more pre-encoded NDJSON lines in a single `write_all` + `sync_data()`.
    /// On write failure, best-effort truncates back to the pre-write length so no partial line
    /// remains on disk.
    pub fn append_bytes(&mut self, bytes: &[u8]) -> Result<(), StoreError> {
        let prev_len = self.len;
        if let Err(source) = self
            .file
            .write_all(bytes)
            .and_then(|()| self.file.sync_data())
        {
            let _ = self.file.set_len(prev_len);
            let _ = self.file.seek(SeekFrom::End(0));
            return Err(error::io(&self.events_path, source));
        }
        self.len = prev_len.saturating_add(bytes.len() as u64);
        Ok(())
    }

    /// Backs up any trailing incomplete bytes into `backups/tail-<ts>.jsonl`, truncates
    /// `events.jsonl` to `valid_end`, and seeks to EOF.
    pub fn repair_tail(&mut self, tail: Option<Tail>) -> Result<u64, StoreError> {
        let mut truncated_bytes = 0;
        if let Some(tail) = tail {
            truncated_bytes = tail.bytes.len() as u64;
            let backups_dir = self.dir.join(BACKUPS_DIR);
            create_durable_directories(&backups_dir)?;
            let ts = Timestamp::now_utc().as_str().replace([':', '-', '.'], "");
            let backup =
                backups_dir.join(format!("tail-{ts}-{}.jsonl", fresh_session_id().suffix()));
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = opts
                .open(&backup)
                .map_err(|source| error::io(&backup, source))?;
            file.write_all(&tail.bytes)
                .and_then(|()| file.sync_all())
                .map_err(|source| error::io(&backup, source))?;
            sync_directory(&backups_dir)?;
            self.file
                .set_len(tail.valid_end)
                .and_then(|()| self.file.sync_data())
                .map_err(|source| error::io(&self.events_path, source))?;
            self.len = tail.valid_end;
        }
        self.file
            .seek(SeekFrom::End(0))
            .map_err(|source| error::io(&self.events_path, source))?;
        Ok(truncated_bytes)
    }

    /// Atomically writes `meta.json` inside this session directory.
    pub fn write_meta(&self, meta: &SessionMeta) -> Result<(), StoreError> {
        write_meta_atomic(&self.dir, meta)
    }
}

impl Drop for FileLog {
    fn drop(&mut self) {
        // Explicit unlock ensures forked child processes never inherit an open lock before exec.
        let _ = self.file.unlock();
    }
}

/// Atomically writes `ses_xxx/meta.json` via `.meta.<nonce>.tmp` -> `sync_data` -> `rename`.
pub(crate) fn write_meta_atomic(session_dir: &Path, meta: &SessionMeta) -> Result<(), StoreError> {
    let bytes = serde_json::to_vec(meta)
        .map_err(|err| StoreError::Invalid(format!("failed to serialize session meta: {err}")))?;
    let tmp_path = session_dir.join(format!(".meta.{}.tmp", fresh_session_id().suffix()));
    let final_path = session_dir.join(META_FILE);
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(&tmp_path)
        .map_err(|source| error::io(&tmp_path, source))?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_data())
        .map_err(|source| error::io(&tmp_path, source))?;
    drop(file);
    fs::rename(&tmp_path, &final_path).map_err(|source| error::io(&final_path, source))?;
    sync_directory(session_dir)?;
    Ok(())
}

/// Reads `ses_xxx/meta.json` only if it is valid Schema v4 and matches `actual_events_len`.
pub(crate) fn read_fresh_meta(session_dir: &Path, actual_events_len: u64) -> Option<SessionMeta> {
    let meta_path = session_dir.join(META_FILE);
    let bytes = fs::read(&meta_path).ok()?;
    let meta: SessionMeta = serde_json::from_slice(&bytes).ok()?;
    if meta.schema_version == SCHEMA_VERSION && meta.events_len == actual_events_len {
        Some(meta)
    } else {
        None
    }
}

/// Removes orphaned `.*.tmp` files inside `session_dir` and `session_dir/artifacts/`.
/// Returns `(removed_count, reclaimed_bytes)`.
pub(crate) fn clean_orphan_tmp_files(
    session_dir: &Path,
    dry_run: bool,
) -> Result<(usize, u64), StoreError> {
    let mut count = 0usize;
    let mut bytes = 0u64;
    for dir in [session_dir.to_path_buf(), session_dir.join(ARTIFACTS_DIR)] {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(source) => return Err(error::io(&dir, source)),
        };
        for entry in entries {
            let entry = entry.map_err(|source| error::io(&dir, source))?;
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with('.') && name.ends_with(".tmp") && path.is_file() {
                let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
                if !dry_run {
                    let _ = fs::remove_file(&path);
                }
                count += 1;
                bytes = bytes.saturating_add(len);
            }
        }
    }
    Ok((count, bytes))
}

/// Two-step lock-checked atomic deletion of a `ses_xxx/` directory.
///
/// 1. Acquires an exclusive non-blocking lock on `events.jsonl` (fails fast with `Locked` if active).
/// 2. While holding the lock, atomically renames `ses_xxx/` to a sibling hidden directory
///    `.deleting-ses_xxx-<nonce>/` and syncs the parent directory.
/// 3. Recursively removes the hidden directory and releases the lock.
pub(crate) fn delete_session_dir_locked(session_dir: &Path) -> Result<u64, StoreError> {
    let events_path = session_dir.join(EVENTS_FILE);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&events_path)
        .map_err(|source| error::io(&events_path, source))?;
    lock_file(&file, &events_path)?;

    let reclaimed = dir_size_bytes(session_dir);
    let parent_dir = parent(session_dir);
    let dir_name = session_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("session");
    let staging_dir = parent_dir.join(format!(
        ".deleting-{dir_name}-{}",
        fresh_session_id().suffix()
    ));

    #[cfg(unix)]
    {
        fs::rename(session_dir, &staging_dir).map_err(|source| error::io(session_dir, source))?;
        sync_directory(parent_dir)?;
        fs::remove_dir_all(&staging_dir).map_err(|source| error::io(&staging_dir, source))?;
        let _ = file.unlock();
        drop(file);
    }
    #[cfg(not(unix))]
    {
        let _ = file.unlock();
        drop(file);
        fs::rename(session_dir, &staging_dir).map_err(|source| error::io(session_dir, source))?;
        fs::remove_dir_all(&staging_dir).map_err(|source| error::io(&staging_dir, source))?;
    }
    Ok(reclaimed)
}

/// Checks if `session_dir/events.jsonl` is currently locked by another owner without modifying it.
pub(crate) fn try_lock_session(session_dir: &Path) -> Result<File, StoreError> {
    let events_path = session_dir.join(EVENTS_FILE);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&events_path)
        .map_err(|source| error::io(&events_path, source))?;
    lock_file(&file, &events_path)?;
    Ok(file)
}

pub(crate) fn dir_size_bytes(path: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            total = total.saturating_add(dir_size_bytes(&p));
        } else if let Ok(meta) = entry.metadata() {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

fn parse_bytes(bytes: &[u8]) -> Result<(Vec<LogRecord>, Option<Tail>), StoreError> {
    let valid_end = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    let mut records = Vec::new();
    for (index, line) in bytes[..valid_end.saturating_sub(1)]
        .split(|b| *b == b'\n')
        .filter(|_| valid_end > 0)
        .enumerate()
    {
        records.push(LogRecord::decode(line, index as u64 + 1)?);
    }
    let tail = (valid_end < bytes.len()).then(|| Tail {
        valid_end: valid_end as u64,
        bytes: bytes[valid_end..].to_vec(),
    });
    Ok((records, tail))
}

pub(crate) fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

pub(crate) fn sync_directory(path: &Path) -> Result<(), StoreError> {
    File::open(path)
        .and_then(|file| file.sync_all())
        .map_err(|source| error::io(path, source))
}

pub(crate) fn create_durable_directories(directory: &Path) -> Result<(), StoreError> {
    let mut missing = Vec::new();
    let mut candidate = directory;
    loop {
        match fs::metadata(candidate) {
            Ok(_) => break,
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => {
                missing.push(candidate.to_owned());
                candidate = candidate
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or(Path::new("."));
            }
            Err(source) => return Err(error::io(candidate, source)),
        }
    }
    fs::create_dir_all(directory).map_err(|source| error::io(directory, source))?;
    for created in missing.iter().rev() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Restrict newly created session storage directories to owner-only access (0700).
            fs::set_permissions(created, fs::Permissions::from_mode(0o700))
                .map_err(|source| error::io(created, source))?;
        }
        let parent_dir = parent(created);
        sync_directory(parent_dir)?;
        sync_directory(created)?;
    }
    Ok(())
}

fn lock_file(file: &File, path: &Path) -> Result<(), StoreError> {
    match file.try_lock() {
        Ok(()) => Ok(()),
        Err(std::fs::TryLockError::WouldBlock) => Err(StoreError::Locked(path.into())),
        Err(std::fs::TryLockError::Error(source)) => Err(error::io(path, source)),
    }
}
