use crate::{SessionError, error};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};
use tokio::io::AsyncReadExt;

/// A loaded AGENTS file and its canonical workspace-relative precedence.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct InstructionSource {
    /// Absolute source path, ordered from global `$RPI_HOME` and filesystem root toward session cwd.
    pub path: PathBuf,
    /// UTF-8 instructions loaded when the session was created.
    pub content: String,
}

// Bound startup reads so accidentally huge instruction files fail explicitly.
const MAX_INSTRUCTION_BYTES: u64 = 256 * 1024;

pub(crate) async fn load(
    cwd: &Path,
    global_instruction_files: &[PathBuf],
) -> Result<Vec<InstructionSource>, SessionError> {
    let mut candidate_paths = global_instruction_files.to_vec();
    let mut directories: Vec<_> = cwd.ancestors().collect();
    directories.reverse();
    for directory in directories {
        candidate_paths.push(directory.join("AGENTS.md"));
    }

    let mut seen = HashSet::new();
    let mut sources = Vec::new();
    for path in candidate_paths {
        let canonical = tokio::fs::canonicalize(&path)
            .await
            .unwrap_or_else(|_| path.clone());
        if !seen.insert(canonical) {
            continue;
        }
        let file = match tokio::fs::File::open(&path).await {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(error::io(path, e)),
        };
        let mut bytes = Vec::new();
        file.take(MAX_INSTRUCTION_BYTES + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|e| error::io(&path, e))?;
        if bytes.len() as u64 > MAX_INSTRUCTION_BYTES {
            return Err(SessionError::Invalid(format!(
                "{} exceeds 256 KiB",
                path.display()
            )));
        }
        let content = String::from_utf8(bytes)
            .map_err(|e| SessionError::Invalid(format!("{} is not UTF-8: {e}", path.display())))?;
        sources.push(InstructionSource { path, content });
    }
    Ok(sources)
}
