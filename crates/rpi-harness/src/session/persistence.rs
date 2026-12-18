//! JSONL ownership, locking, synchronization, read-only scanning, and physical tail repair.
use super::{identity::fresh_session_id, record::Record};
use crate::{SessionError, error};
use std::{
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

#[derive(Debug)]
pub(crate) enum Storage {
    Memory,
    Jsonl(FileLog),
}

#[derive(Debug)]
pub(crate) struct FileLog {
    file: File,
    path: PathBuf,
}

pub(crate) struct Loaded {
    pub records: Vec<Record>,
    pub tail: Option<Tail>,
}

pub(crate) struct Tail {
    valid_end: u64,
    pub bytes: Vec<u8>,
}

impl Storage {
    pub fn create(path: &Path) -> Result<Self, SessionError> {
        create_durable_directories(parent(path))?;
        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // Session logs live in `$RPI_HOME/sessions` and contain prompts and tool output;
            // restrict newly created files to owner read/write on Unix.
            opts.mode(0o600);
        }
        let file = opts.open(path).map_err(|source| error::io(path, source))?;
        lock_file(&file, path)?;
        Ok(Self::Jsonl(FileLog {
            file,
            path: path.into(),
        }))
    }

    pub fn open(path: &Path) -> Result<(Self, Loaded), SessionError> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|source| error::io(path, source))?;
        lock_file(&file, path)?;
        let mut log = FileLog {
            file,
            path: path.into(),
        };
        let mut bytes = Vec::new();
        log.file
            .read_to_end(&mut bytes)
            .map_err(|source| error::io(path, source))?;
        let (records, tail) = parse_bytes(&bytes)?;
        Ok((Self::Jsonl(log), Loaded { records, tail }))
    }

    /// Reads complete JSONL records without acquiring any write lock or modifying the file.
    ///
    /// Trailing partial bytes (from a crash or concurrent in-flight write) are safely ignored.
    pub fn read_readonly(path: &Path) -> Result<Vec<Record>, SessionError> {
        let mut file = File::open(path).map_err(|source| error::io(path, source))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|source| error::io(path, source))?;
        let (records, _ignored_tail) = parse_bytes(&bytes)?;
        Ok(records)
    }

    /// Reads only the first complete JSONL record without loading the rest of the file.
    ///
    /// Used by `SessionStore::list_persisted` to pre-filter by immutable `Header.cwd` before
    /// replaying large unrelated session transcripts.
    pub fn read_first_record_readonly(path: &Path) -> Result<Option<Record>, SessionError> {
        let file = File::open(path).map_err(|source| error::io(path, source))?;
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        let n = reader
            .read_until(b'\n', &mut line)
            .map_err(|source| error::io(path, source))?;
        if n == 0 || line.last() != Some(&b'\n') {
            return Ok(None);
        }
        line.pop();
        Ok(Some(Record::decode(&line, 1)?))
    }

    pub fn append(&mut self, record: &Record) -> Result<(), SessionError> {
        let bytes = record.encode()?;
        if let Self::Jsonl(log) = self {
            log.file
                .write_all(&bytes)
                .and_then(|()| log.file.sync_data())
                .map_err(|source| error::io(&log.path, source))?;
        }
        Ok(())
    }

    pub fn sync_parent(&self) -> Result<(), SessionError> {
        if let Self::Jsonl(log) = self {
            sync_directory(parent(&log.path))?;
        }
        Ok(())
    }

    /// Acquires an exclusive non-blocking lock on `path` and permanently deletes it.
    ///
    /// Fails with [`SessionError::Locked`] if another live owner holds the file lock, preventing
    /// concurrent deletion of an active session log across processes.
    pub fn delete_locked(path: &Path) -> Result<(), SessionError> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|source| error::io(path, source))?;
        lock_file(&file, path)?;
        #[cfg(unix)]
        {
            // Unlinking while holding the advisory lock prevents another process from opening the
            // same path concurrently; releasing the lock happens when `file` drops.
            std::fs::remove_file(path).map_err(|source| error::io(path, source))?;
            drop(file);
        }
        #[cfg(not(unix))]
        {
            let _ = file.unlock();
            drop(file);
            std::fs::remove_file(path).map_err(|source| error::io(path, source))?;
        }
        sync_directory(parent(path))?;
        Ok(())
    }

    pub fn repair_tail(&mut self, tail: Option<Tail>) -> Result<u64, SessionError> {
        let mut truncated_bytes = 0;
        if let Self::Jsonl(log) = self {
            if let Some(tail) = tail {
                truncated_bytes = tail.bytes.len() as u64;
                let backup = log
                    .path
                    .with_extension(format!("tail-{}.jsonl", fresh_session_id()));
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
                sync_directory(parent(&log.path))?;
                log.file
                    .set_len(tail.valid_end)
                    .and_then(|()| log.file.sync_data())
                    .map_err(|source| error::io(&log.path, source))?;
            }
            log.file
                .seek(SeekFrom::End(0))
                .map_err(|source| error::io(&log.path, source))?;
        }
        Ok(truncated_bytes)
    }
}

fn parse_bytes(bytes: &[u8]) -> Result<(Vec<Record>, Option<Tail>), SessionError> {
    let valid_end = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    let mut records = Vec::new();
    for (index, line) in bytes[..valid_end.saturating_sub(1)]
        .split(|b| *b == b'\n')
        .filter(|_| valid_end > 0)
        .enumerate()
    {
        records.push(Record::decode(line, index as u64 + 1)?);
    }
    let tail = (valid_end < bytes.len()).then(|| Tail {
        valid_end: valid_end as u64,
        bytes: bytes[valid_end..].to_vec(),
    });
    Ok((records, tail))
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn sync_directory(path: &Path) -> Result<(), SessionError> {
    File::open(path)
        .and_then(|file| file.sync_all())
        .map_err(|source| error::io(path, source))
}

impl Drop for FileLog {
    fn drop(&mut self) {
        // A fork can briefly inherit this open file description before exec.
        let _ = self.file.unlock();
    }
}

fn create_durable_directories(directory: &Path) -> Result<(), SessionError> {
    let mut missing = Vec::new();
    let mut candidate = directory;
    loop {
        match std::fs::metadata(candidate) {
            Ok(_) => break,
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => {
                missing.push(candidate.to_owned());
                candidate = candidate
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                    .unwrap_or(Path::new("."));
            }
            Err(source) => return Err(error::io(candidate, source)),
        }
    }
    std::fs::create_dir_all(directory).map_err(|source| error::io(directory, source))?;
    for created in missing.iter().rev() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Restrict newly created session storage directories to owner-only access.
            std::fs::set_permissions(created, std::fs::Permissions::from_mode(0o700))
                .map_err(|source| error::io(created, source))?;
        }
        let parent = created
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        File::open(parent)
            .and_then(|file| file.sync_all())
            .map_err(|source| error::io(parent, source))?;
        File::open(created)
            .and_then(|file| file.sync_all())
            .map_err(|source| error::io(created, source))?;
    }
    Ok(())
}

fn lock_file(file: &File, path: &Path) -> Result<(), SessionError> {
    match file.try_lock() {
        Ok(()) => Ok(()),
        Err(std::fs::TryLockError::WouldBlock) => Err(SessionError::Locked(path.into())),
        Err(std::fs::TryLockError::Error(source)) => Err(error::io(path, source)),
    }
}
