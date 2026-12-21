//! Thread-safe session artifact store supporting Memory, Draft, Persisted, and ReadOnly modes.

use crate::{StoreError, error, identity::fresh_artifact_id, storage::create_durable_directories};
use rpi_protocol::{ArtifactId, ArtifactLinesPage};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
};

/// Default byte quota for artifacts stored inside pure in-memory ephemeral sessions (32 MiB).
pub const DEFAULT_MEMORY_ARTIFACT_LIMIT_BYTES: u64 = 32 * 1024 * 1024;

const SUPPORTED_EXTENSIONS: [(&str, &str, bool); 6] = [
    ("txt", "text/plain; charset=utf-8", true),
    ("json", "application/json", true),
    ("png", "image/png", false),
    ("jpg", "image/jpeg", false),
    ("webp", "image/webp", false),
    ("gif", "image/gif", false),
];

/// Metadata returned when an artifact is durably written into [`ArtifactStore`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredArtifact {
    /// Assigned artifact identifier (`art_*`).
    pub id: ArtifactId,
    /// Exact stored byte length.
    pub bytes: u64,
    /// Total line count for UTF-8 text artifacts (`None` for binary images).
    pub lines: Option<usize>,
    /// Canonical IANA media type.
    pub media_type: String,
}

/// Raw binary artifact payload returned by [`ArtifactStore::read_bytes`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactBlob {
    /// Artifact identifier (`art_*`).
    pub id: ArtifactId,
    /// Canonical IANA media type.
    pub media_type: String,
    /// Raw artifact bytes.
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
struct MemoryArtifact {
    ext: &'static str,
    media_type: &'static str,
    is_text: bool,
    bytes: Vec<u8>,
}

#[derive(Debug)]
enum ArtifactBackend {
    Memory {
        limit_bytes: u64,
        used_bytes: u64,
        items: BTreeMap<ArtifactId, MemoryArtifact>,
    },
    Draft {
        items: BTreeMap<ArtifactId, MemoryArtifact>,
    },
    Persisted {
        dir: PathBuf,
    },
    ReadOnly {
        dir: PathBuf,
    },
}

/// Thread-safe handle to one session's externalized artifacts (`artifacts/`).
///
/// Independent of the `events.jsonl` write lock so parallel tools can atomically persist large
/// outputs or images before committing their [`ArtifactId`] references into `SessionLog`.
#[derive(Debug, Clone)]
pub struct ArtifactStore {
    backend: Arc<RwLock<ArtifactBackend>>,
}

impl ArtifactStore {
    /// Creates an in-memory bounded artifact store for ephemeral sessions.
    #[must_use]
    pub(crate) fn memory(limit_bytes: Option<u64>) -> Self {
        Self {
            backend: Arc::new(RwLock::new(ArtifactBackend::Memory {
                limit_bytes: limit_bytes.unwrap_or(DEFAULT_MEMORY_ARTIFACT_LIMIT_BYTES),
                used_bytes: 0,
                items: BTreeMap::new(),
            })),
        }
    }

    /// Creates a draft artifact store that buffers writes in memory until session materialization.
    #[must_use]
    pub(crate) fn draft() -> Self {
        Self {
            backend: Arc::new(RwLock::new(ArtifactBackend::Draft {
                items: BTreeMap::new(),
            })),
        }
    }

    /// Creates a writable disk-backed artifact store rooted at `<session_dir>/artifacts`.
    #[must_use]
    pub(crate) fn persisted(dir: impl Into<PathBuf>) -> Self {
        Self {
            backend: Arc::new(RwLock::new(ArtifactBackend::Persisted { dir: dir.into() })),
        }
    }

    /// Binds a read-only handle to an existing `<session_dir>/artifacts` directory for lock-free
    /// offline inspection (`SessionStore::artifacts`).
    #[must_use]
    pub fn read_only_dir(artifacts_dir: impl Into<PathBuf>) -> Self {
        Self {
            backend: Arc::new(RwLock::new(ArtifactBackend::ReadOnly {
                dir: artifacts_dir.into(),
            })),
        }
    }

    /// Atomically flushes any buffered Draft artifacts to `dir` and switches this store to
    /// `Persisted` mode so all existing clones write to disk going forward.
    pub(crate) fn materialize_to(&self, dir: PathBuf) -> Result<(), StoreError> {
        let mut guard = self.backend.write().expect("artifact store lock poisoned");
        let buffered = match &mut *guard {
            ArtifactBackend::Draft { items } => std::mem::take(items),
            ArtifactBackend::Persisted { .. } => return Ok(()),
            ArtifactBackend::Memory { .. } | ArtifactBackend::ReadOnly { .. } => {
                return Err(StoreError::Invalid(
                    "cannot materialize non-draft artifact store".into(),
                ));
            }
        };
        create_durable_directories(&dir)?;
        for (id, item) in buffered {
            write_file_atomic(&dir, &id, item.ext, &item.bytes)?;
        }
        *guard = ArtifactBackend::Persisted { dir };
        Ok(())
    }

    /// Atomically writes a UTF-8 text artifact (`.txt`).
    ///
    /// # Errors
    /// Returns [`StoreError::ArtifactLimitExceeded`] if an in-memory session exceeds its quota,
    /// or [`StoreError::Io`] on disk write failure.
    pub fn write_text(&self, content: &str) -> Result<StoredArtifact, StoreError> {
        let lines = count_lines(content);
        let id = fresh_artifact_id();
        self.write_raw(
            id.clone(),
            "txt",
            "text/plain; charset=utf-8",
            true,
            content.as_bytes(),
        )?;
        Ok(StoredArtifact {
            id,
            bytes: content.len() as u64,
            lines: Some(lines),
            media_type: "text/plain; charset=utf-8".into(),
        })
    }

    /// Atomically writes a JSON artifact (`.json`), such as a `FrozenEnvironment` snapshot.
    ///
    /// # Errors
    /// Returns [`StoreError::Invalid`] if serialization fails, [`StoreError::ArtifactLimitExceeded`]
    /// if in-memory quota is exceeded, or [`StoreError::Io`] on disk write failure.
    pub fn write_json<T: Serialize>(&self, value: &T) -> Result<StoredArtifact, StoreError> {
        let encoded = serde_json::to_string(value).map_err(|err| {
            StoreError::Invalid(format!("failed to serialize json artifact: {err}"))
        })?;
        let lines = count_lines(&encoded);
        let id = fresh_artifact_id();
        self.write_raw(
            id.clone(),
            "json",
            "application/json",
            true,
            encoded.as_bytes(),
        )?;
        Ok(StoredArtifact {
            id,
            bytes: encoded.len() as u64,
            lines: Some(lines),
            media_type: "application/json".into(),
        })
    }

    /// Atomically writes an image binary artifact using the closed image MIME allowlist
    /// (`image/png`, `image/jpeg`, `image/webp`, `image/gif`).
    ///
    /// # Errors
    /// Returns [`StoreError::UnsupportedMediaType`] for disallowed MIME types,
    /// [`StoreError::ArtifactLimitExceeded`] on memory quota overflow, or [`StoreError::Io`].
    pub fn write_image(
        &self,
        media_type: &str,
        bytes: &[u8],
    ) -> Result<StoredArtifact, StoreError> {
        let (ext, canonical_mime) = image_mime_spec(media_type)?;
        let id = fresh_artifact_id();
        self.write_raw(id.clone(), ext, canonical_mime, false, bytes)?;
        Ok(StoredArtifact {
            id,
            bytes: bytes.len() as u64,
            lines: None,
            media_type: canonical_mime.into(),
        })
    }

    /// Reads raw UTF-8 lines from a text artifact starting at 1-based `offset` up to `limit` lines.
    ///
    /// # Errors
    /// Returns [`StoreError::Invalid`] if `offset == 0` or `limit == 0`,
    /// [`StoreError::ArtifactNotFound`] if missing, or [`StoreError::NonTextArtifact`] if binary.
    pub fn read_lines(
        &self,
        id: &ArtifactId,
        offset: usize,
        limit: usize,
    ) -> Result<ArtifactLinesPage, StoreError> {
        if offset == 0 {
            return Err(StoreError::Invalid("offset must be 1-based (>= 1)".into()));
        }
        if limit == 0 {
            return Err(StoreError::Invalid("limit must be positive".into()));
        }
        let (media_type, is_text, bytes) = self.load_entry(id)?;
        if !is_text {
            return Err(StoreError::NonTextArtifact(id.clone()));
        }
        let text = String::from_utf8(bytes).map_err(|_| StoreError::NonTextArtifact(id.clone()))?;
        let total_bytes = text.len() as u64;
        let all_lines: Vec<&str> = split_lines(&text);
        let total_lines = all_lines.len();
        let start_idx = offset.saturating_sub(1);
        let page_lines: Vec<String> = all_lines
            .into_iter()
            .skip(start_idx)
            .take(limit)
            .map(str::to_owned)
            .collect();
        let has_more = start_idx.saturating_add(page_lines.len()) < total_lines;
        Ok(ArtifactLinesPage {
            artifact_id: id.clone(),
            media_type,
            total_bytes,
            total_lines,
            offset,
            limit,
            has_more,
            lines: page_lines,
        })
    }

    /// Reads raw bytes and canonical media type of an artifact.
    ///
    /// # Errors
    /// Returns [`StoreError::ArtifactNotFound`] if the artifact does not exist, or [`StoreError::Io`].
    pub fn read_bytes(&self, id: &ArtifactId) -> Result<ArtifactBlob, StoreError> {
        let (media_type, _is_text, bytes) = self.load_entry(id)?;
        Ok(ArtifactBlob {
            id: id.clone(),
            media_type,
            bytes,
        })
    }

    /// Reads and deserializes a JSON artifact (for example a `FrozenEnvironment`).
    ///
    /// # Errors
    /// Returns [`StoreError::ArtifactNotFound`], [`StoreError::NonTextArtifact`], or
    /// [`StoreError::Invalid`] if JSON decoding fails.
    pub fn read_json<T: DeserializeOwned>(&self, id: &ArtifactId) -> Result<T, StoreError> {
        let (_media_type, is_text, bytes) = self.load_entry(id)?;
        if !is_text {
            return Err(StoreError::NonTextArtifact(id.clone()));
        }
        serde_json::from_slice(&bytes)
            .map_err(|err| StoreError::Invalid(format!("invalid json artifact {id}: {err}")))
    }

    /// Hard-links (falling back to atomic copy across filesystems) artifact `id` into `target_dir`.
    pub(crate) fn link_or_copy_to(
        &self,
        id: &ArtifactId,
        target_dir: &Path,
    ) -> Result<(), StoreError> {
        let guard = self.backend.read().expect("artifact store lock poisoned");
        match &*guard {
            ArtifactBackend::Persisted { dir } | ArtifactBackend::ReadOnly { dir } => {
                let (src_path, ext, _) = find_artifact_file(dir, id)?;
                create_durable_directories(target_dir)?;
                let dst_path = target_dir.join(format!("{id}.{ext}"));
                if dst_path.exists() {
                    return Ok(());
                }
                if fs::hard_link(&src_path, &dst_path).is_ok() {
                    sync_dir(target_dir)?;
                    return Ok(());
                }
                let bytes = fs::read(&src_path).map_err(|source| error::io(&src_path, source))?;
                write_file_atomic(target_dir, id, ext, &bytes)
            }
            ArtifactBackend::Memory { items, .. } | ArtifactBackend::Draft { items } => {
                let item = items
                    .get(id)
                    .ok_or_else(|| StoreError::ArtifactNotFound(id.clone()))?;
                create_durable_directories(target_dir)?;
                write_file_atomic(target_dir, id, item.ext, &item.bytes)
            }
        }
    }

    fn write_raw(
        &self,
        id: ArtifactId,
        ext: &'static str,
        media_type: &'static str,
        is_text: bool,
        bytes: &[u8],
    ) -> Result<(), StoreError> {
        let mut guard = self.backend.write().expect("artifact store lock poisoned");
        match &mut *guard {
            ArtifactBackend::Memory {
                limit_bytes,
                used_bytes,
                items,
            } => {
                let size = bytes.len() as u64;
                if used_bytes.saturating_add(size) > *limit_bytes {
                    return Err(StoreError::ArtifactLimitExceeded {
                        limit_bytes: *limit_bytes,
                    });
                }
                *used_bytes = used_bytes.saturating_add(size);
                items.insert(
                    id,
                    MemoryArtifact {
                        ext,
                        media_type,
                        is_text,
                        bytes: bytes.to_vec(),
                    },
                );
                Ok(())
            }
            ArtifactBackend::Draft { items } => {
                items.insert(
                    id,
                    MemoryArtifact {
                        ext,
                        media_type,
                        is_text,
                        bytes: bytes.to_vec(),
                    },
                );
                Ok(())
            }
            ArtifactBackend::Persisted { dir } => {
                create_durable_directories(dir)?;
                write_file_atomic(dir, &id, ext, bytes)
            }
            ArtifactBackend::ReadOnly { .. } => Err(StoreError::Invalid(
                "cannot write to a read-only artifact store".into(),
            )),
        }
    }

    fn load_entry(&self, id: &ArtifactId) -> Result<(String, bool, Vec<u8>), StoreError> {
        let guard = self.backend.read().expect("artifact store lock poisoned");
        match &*guard {
            ArtifactBackend::Memory { items, .. } | ArtifactBackend::Draft { items } => {
                let item = items
                    .get(id)
                    .ok_or_else(|| StoreError::ArtifactNotFound(id.clone()))?;
                Ok((item.media_type.to_owned(), item.is_text, item.bytes.clone()))
            }
            ArtifactBackend::Persisted { dir } | ArtifactBackend::ReadOnly { dir } => {
                let (path, _ext, (media_type, is_text)) = find_artifact_file(dir, id)?;
                let bytes = fs::read(&path).map_err(|source| error::io(&path, source))?;
                Ok((media_type.to_owned(), is_text, bytes))
            }
        }
    }
}

fn find_artifact_file(
    dir: &Path,
    id: &ArtifactId,
) -> Result<(PathBuf, &'static str, (&'static str, bool)), StoreError> {
    for (ext, media_type, is_text) in SUPPORTED_EXTENSIONS {
        let candidate = dir.join(format!("{id}.{ext}"));
        if candidate.is_file() {
            return Ok((candidate, ext, (media_type, is_text)));
        }
    }
    Err(StoreError::ArtifactNotFound(id.clone()))
}

fn image_mime_spec(media_type: &str) -> Result<(&'static str, &'static str), StoreError> {
    let normalized = media_type
        .split(';')
        .next()
        .unwrap_or(media_type)
        .trim()
        .to_ascii_lowercase();
    match normalized.as_str() {
        "image/png" => Ok(("png", "image/png")),
        "image/jpeg" | "image/jpg" => Ok(("jpg", "image/jpeg")),
        "image/webp" => Ok(("webp", "image/webp")),
        "image/gif" => Ok(("gif", "image/gif")),
        _ => Err(StoreError::UnsupportedMediaType(media_type.to_owned())),
    }
}

fn write_file_atomic(
    dir: &Path,
    id: &ArtifactId,
    ext: &str,
    bytes: &[u8],
) -> Result<(), StoreError> {
    let tmp_path = dir.join(format!(".{id}.tmp"));
    let final_path = dir.join(format!("{id}.{ext}"));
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
    file.write_all(bytes)
        .and_then(|()| file.sync_data())
        .map_err(|source| error::io(&tmp_path, source))?;
    drop(file);
    fs::rename(&tmp_path, &final_path).map_err(|source| error::io(&final_path, source))?;
    sync_dir(dir)?;
    Ok(())
}

fn sync_dir(dir: &Path) -> Result<(), StoreError> {
    File::open(dir)
        .and_then(|file| file.sync_all())
        .map_err(|source| error::io(dir, source))
}

fn split_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    text.lines().collect()
}

fn count_lines(text: &str) -> usize {
    if text.is_empty() {
        0
    } else {
        text.lines().count()
    }
}
