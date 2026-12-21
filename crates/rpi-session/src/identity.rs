//! Single-source prefixed ID generation and Git workspace identity detection.

use crate::StoreError;
use rpi_protocol::{ApprovalId, ArtifactId, ItemId, RunId, SessionId, WorkspaceIdentity};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn timestamp_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

fn fresh_suffix() -> String {
    let ts = timestamp_ms();
    let pid = std::process::id();
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{ts:012x}_{pid:04x}_{seq:06x}")
}

/// Generates a globally unique, time-ordered session identifier (`ses_*`).
#[must_use]
pub fn fresh_session_id() -> SessionId {
    SessionId::from_suffix(fresh_suffix()).expect("generated session suffix is always valid")
}

/// Generates a globally unique, time-ordered approval identifier (`apr_*`).
#[must_use]
pub fn fresh_approval_id() -> ApprovalId {
    ApprovalId::from_suffix(fresh_suffix()).expect("generated approval suffix is always valid")
}

/// Generates a globally unique, time-ordered SSE event identifier (`evt_*`).
#[must_use]
pub fn fresh_event_id() -> String {
    format!("evt_{}", fresh_suffix())
}

/// Generates a unique artifact identifier (`art_*`).
#[must_use]
pub fn fresh_artifact_id() -> ArtifactId {
    ArtifactId::from_suffix(fresh_suffix()).expect("generated artifact suffix is always valid")
}

/// Constructs a session-scoped monotonic run identifier (`run_000001`, ...).
#[must_use]
pub fn run_id_for_number(n: u64) -> RunId {
    RunId::from_suffix(format!("{n:06}")).expect("numeric run suffix is always valid")
}

/// Extracts the numeric counter from a run identifier if it uses our decimal format.
#[must_use]
pub fn parse_run_number(id: &RunId) -> Option<u64> {
    id.suffix().parse::<u64>().ok()
}

/// Constructs a session-scoped monotonic item identifier (`itm_000001`, ...).
#[must_use]
pub fn item_id_for_number(n: u64) -> ItemId {
    ItemId::from_suffix(format!("{n:06}")).expect("numeric item suffix is always valid")
}

/// Extracts the numeric counter from an item identifier if it uses our decimal format.
#[must_use]
pub fn parse_item_number(id: &ItemId) -> Option<u64> {
    id.suffix().parse::<u64>().ok()
}

/// Computes a stable [`WorkspaceIdentity`] for `cwd` without mutating any repository state.
///
/// - For Git repositories (including nested subdirectories and Git worktrees), uses
///   `git:<root_commit_12>` derived from the earliest root commit so every subdirectory and
///   worktree shares the same `project_id`. Empty repositories without commits fall back to
///   `git:<sha256_12(canonical_common_dir)>`.
/// - For non-Git directories, uses `dir:<sha256_12(canonical_cwd)>`.
///
/// # Errors
/// Returns [`StoreError::Invalid`] if `cwd` is empty.
pub fn detect_workspace_identity(cwd: &Path) -> Result<WorkspaceIdentity, StoreError> {
    if cwd.as_os_str().is_empty() {
        return Err(StoreError::Invalid("cwd must not be empty".into()));
    }
    let canonical = fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    if canonical.is_dir()
        && let Some(git_identity) = detect_git_workspace(&canonical)
    {
        return Ok(git_identity);
    }
    Ok(WorkspaceIdentity {
        project_id: format!("dir:{}", sha256_12(canonical.to_string_lossy().as_bytes())),
        repo_root: None,
        git_branch: None,
    })
}

fn detect_git_workspace(dir: &Path) -> Option<WorkspaceIdentity> {
    let toplevel = git_stdout(dir, &["rev-parse", "--show-toplevel"])?;
    let repo_root_path = PathBuf::from(&toplevel);
    let canonical_root = fs::canonicalize(&repo_root_path).unwrap_or(repo_root_path);
    let repo_root = canonical_root.to_string_lossy().into_owned();

    // Use the oldest root commit so all worktrees and clones of the same repo share one projectId.
    let project_id = if let Some(roots) =
        git_stdout(&canonical_root, &["rev-list", "--max-parents=0", "HEAD"])
        && let Some(first_commit) = roots
            .lines()
            .next()
            .map(str::trim)
            .filter(|s| s.len() >= 12)
    {
        format!("git:{}", &first_commit[..12])
    } else if let Some(common_dir) = git_stdout(&canonical_root, &["rev-parse", "--git-common-dir"])
    {
        let common_path = if Path::new(&common_dir).is_absolute() {
            PathBuf::from(common_dir)
        } else {
            canonical_root.join(common_dir)
        };
        let canonical_common = fs::canonicalize(&common_path).unwrap_or(common_path);
        format!(
            "git:{}",
            sha256_12(canonical_common.to_string_lossy().as_bytes())
        )
    } else {
        format!("git:{}", sha256_12(repo_root.as_bytes()))
    };

    let git_branch = git_stdout(&canonical_root, &["rev-parse", "--abbrev-ref", "HEAD"])
        .filter(|branch| !branch.is_empty() && branch != "HEAD");

    Some(WorkspaceIdentity {
        project_id,
        repo_root: Some(repo_root),
        git_branch,
    })
}

fn git_stdout(dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn sha256_12(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(12);
    for byte in &digest[..6] {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}
