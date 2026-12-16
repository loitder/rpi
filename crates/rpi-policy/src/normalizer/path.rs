//! Path security normalizer: tilde/env expansion, ancestor-first symlink resolution,
//! component-boundary workspace containment, and built-in sensitive path detection.

use crate::normalizer::NormalizeContext;
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

/// Result of safely normalizing a filesystem path against a [`NormalizeContext`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedPath {
    /// Original unexpanded raw path string.
    pub raw_path: String,
    /// Best-effort canonicalized path (exact when `resolved == true`).
    pub canonical_path: PathBuf,
    /// True iff `canonical_path` is strictly inside the canonical workspace root by path component.
    pub in_workspace: bool,
    /// True if the target matches built-in sensitive path protections or failed closed.
    pub is_sensitive: bool,
    /// True if all existing ancestors and symlinks resolved cleanly without dangling links or errors.
    pub resolved: bool,
}

/// Normalizes `raw` against `ctx` using ancestor-first symlink resolution.
///
/// Security guarantees:
/// - Expands leading `~` / `~/` and `$VAR` / `${VAR}` from `ctx`.
/// - Resolves relative paths against `ctx.cwd` (never process global cwd).
/// - Resolves symlinks component-by-component BEFORE collapsing `..`, preventing symlink+`..` escape.
/// - Fails closed (`resolved = false`, `in_workspace = false`, `is_sensitive = true`) on dangling
///   symlinks or unresolvable filesystem errors.
/// - Uses component-level `Path::starts_with` for `in_workspace` (preventing `/repo` matching `/repo-evil`).
#[must_use]
pub fn normalize_path(raw: &str, ctx: &NormalizeContext) -> NormalizedPath {
    let expanded = expand_path_vars(raw, ctx);
    let candidate = PathBuf::from(&expanded);

    let effective_cwd = if ctx.cwd.as_os_str().is_empty() {
        ctx.workspace_root.clone()
    } else if ctx.cwd.is_absolute() {
        ctx.cwd.clone()
    } else {
        ctx.workspace_root.join(&ctx.cwd)
    };

    let absolute = if candidate.is_absolute() {
        candidate
    } else {
        effective_cwd.join(candidate)
    };

    let canonical_workspace = canonicalize_ancestor_first(&ctx.workspace_root)
        .unwrap_or_else(|_| lexical_fallback(&ctx.workspace_root));
    let home_dir = ctx.effective_home_dir();

    match canonicalize_ancestor_first(&absolute) {
        Ok(canonical_path) => {
            let in_workspace = !canonical_workspace.as_os_str().is_empty()
                && canonical_path.starts_with(&canonical_workspace);
            let is_sensitive =
                is_sensitive_path(&canonical_path, &canonical_workspace, home_dir.as_deref());
            NormalizedPath {
                raw_path: raw.to_owned(),
                canonical_path,
                in_workspace,
                is_sensitive,
                resolved: true,
            }
        }
        Err(_) => NormalizedPath {
            raw_path: raw.to_owned(),
            canonical_path: lexical_fallback(&absolute),
            in_workspace: false,
            is_sensitive: true,
            resolved: false,
        },
    }
}

/// Expands leading `~` / `~/` and `$VAR` / `${VAR}` references using `ctx`.
#[must_use]
pub fn expand_path_vars(raw: &str, ctx: &NormalizeContext) -> String {
    let after_tilde = if raw == "~" {
        ctx.effective_home_dir()
            .map(|h| h.to_string_lossy().into_owned())
            .unwrap_or_else(|| raw.to_owned())
    } else if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(home) = ctx.effective_home_dir() {
            let home_str = home.to_string_lossy();
            let trimmed = home_str.trim_end_matches(['/', '\\']);
            format!("{trimmed}/{rest}")
        } else {
            raw.to_owned()
        }
    } else {
        raw.to_owned()
    };

    expand_env_vars(&after_tilde, ctx)
}

fn expand_env_vars(input: &str, ctx: &NormalizeContext) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < chars.len() {
        if chars[i] == '$' && i + 1 < chars.len() {
            if chars[i + 1] == '{' {
                if let Some(close_rel) = chars[i + 2..].iter().position(|&c| c == '}') {
                    let var_name: String = chars[i + 2..i + 2 + close_rel].iter().collect();
                    if is_valid_env_name(&var_name)
                        && let Some(val) = ctx.lookup_env(&var_name)
                    {
                        out.push_str(&val);
                        i = i + 2 + close_rel + 1;
                        continue;
                    }
                }
            } else if is_env_start(chars[i + 1]) {
                let start = i + 1;
                let mut end = start + 1;
                while end < chars.len() && is_env_continue(chars[end]) {
                    end += 1;
                }
                let var_name: String = chars[start..end].iter().collect();
                if let Some(val) = ctx.lookup_env(&var_name) {
                    out.push_str(&val);
                    i = end;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }

    out
}

const fn is_env_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

const fn is_env_continue(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn is_valid_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if is_env_start(first) => chars.all(is_env_continue),
        _ => false,
    }
}

/// Resolves an absolute path component-by-component, canonicalizing every existing prefix and
/// symlink BEFORE processing subsequent `..` components.
///
/// Dangling symlinks or permission/IO errors return `Err` so callers can fail closed.
pub fn canonicalize_ancestor_first(abs_path: &Path) -> Result<PathBuf, String> {
    let mut current = PathBuf::new();

    for component in abs_path.components() {
        match component {
            Component::Prefix(prefix) => current.push(prefix.as_os_str()),
            Component::RootDir => current.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                // `current` is already physically canonicalized for all existing prefixes,
                // so popping here operates on the real physical parent directory.
                current.pop();
            }
            Component::Normal(seg) => {
                let candidate = current.join(seg);
                match fs::symlink_metadata(&candidate) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            // Verify target exists; dangling or looping symlinks fail closed.
                            fs::metadata(&candidate).map_err(|err| {
                                format!(
                                    "dangling or unresolvable symlink `{}`: {err}",
                                    candidate.display()
                                )
                            })?;
                        }
                        current = fs::canonicalize(&candidate).map_err(|err| {
                            format!("failed to canonicalize `{}`: {err}", candidate.display())
                        })?;
                    }
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        // Missing component (e.g. creating a new file or nested directory).
                        current.push(seg);
                    }
                    Err(err) => {
                        return Err(format!(
                            "failed to inspect `{}`: {err}",
                            candidate.display()
                        ));
                    }
                }
            }
        }
    }

    Ok(current)
}

fn lexical_fallback(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    out
}

/// Checks whether `canonical_path` matches the built-in sensitive path protection list.
///
/// Protected patterns:
/// - Repository metadata: `.git/hooks/**`, `.git/config`, `.git/HEAD`, `.rpi/**`
/// - Secret & key files: `**/.env`, `**/.env.*`, `**/*.pem`, `**/*.key`
/// - User credentials: `~/.ssh/**`, `~/.aws/**`, `~/.gnupg/**`, `~/.kube/**`, `~/.npmrc`, `~/.netrc`
#[must_use]
pub fn is_sensitive_path(
    canonical_path: &Path,
    canonical_workspace: &Path,
    home_dir: Option<&Path>,
) -> bool {
    // 1. Filename-level secret checks anywhere on the filesystem.
    if let Some(file_name) = canonical_path.file_name().and_then(|s| s.to_str()) {
        if file_name == ".env" || file_name.starts_with(".env.") {
            return true;
        }
        let lower = file_name.to_ascii_lowercase();
        if lower.ends_with(".pem") || lower.ends_with(".key") {
            return true;
        }
    }

    // 2. Repository-sensitive subtrees anywhere in the path (`.git/hooks/**`, `.git/config`, `.git/HEAD`, `.rpi/**`).
    let segments: Vec<&str> = canonical_path
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => s.to_str(),
            _ => None,
        })
        .collect();

    for (idx, &seg) in segments.iter().enumerate() {
        if seg == ".rpi" {
            return true;
        }
        if seg == ".git"
            && let Some(&next) = segments.get(idx + 1)
            && matches!(next, "hooks" | "config" | "HEAD")
        {
            return true;
        }
    }

    // Also explicitly check workspace-relative paths for `.git/hooks`, `.git/config`, `.git/HEAD`, `.rpi`.
    if !canonical_workspace.as_os_str().is_empty()
        && let Ok(rel) = canonical_path.strip_prefix(canonical_workspace)
        && (rel.starts_with(".git/hooks")
            || rel == Path::new(".git/config")
            || rel == Path::new(".git/HEAD")
            || rel.starts_with(".rpi"))
    {
        return true;
    }

    // 3. Home-directory credential paths (check both raw home_dir and canonicalized home_dir).
    if let Some(home) = home_dir {
        if matches_home_sensitive(canonical_path, home) {
            return true;
        }
        if let Ok(canon_home) = fs::canonicalize(home)
            && canon_home != home
            && matches_home_sensitive(canonical_path, &canon_home)
        {
            return true;
        }
    }

    false
}

fn matches_home_sensitive(canonical_path: &Path, home: &Path) -> bool {
    let Ok(rel) = canonical_path.strip_prefix(home) else {
        return false;
    };
    rel.starts_with(".ssh")
        || rel.starts_with(".aws")
        || rel.starts_with(".gnupg")
        || rel.starts_with(".kube")
        || rel == Path::new(".npmrc")
        || rel == Path::new(".netrc")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn resolves_workspace_files_and_rejects_sibling_prefix() {
        let parent = TempDir::new().unwrap();
        let ws = parent.path().join("repo");
        let evil = parent.path().join("repo-evil");
        fs::create_dir_all(ws.join("src")).unwrap();
        fs::create_dir_all(&evil).unwrap();
        fs::write(ws.join("src/main.rs"), "fn main() {}").unwrap();
        fs::write(evil.join("a.txt"), "secret").unwrap();

        let ctx = NormalizeContext::for_workspace(ws.clone());
        let inside = normalize_path("src/main.rs", &ctx);
        assert!(inside.resolved);
        assert!(inside.in_workspace);
        assert!(!inside.is_sensitive);

        let sibling = normalize_path("../repo-evil/a.txt", &ctx);
        assert!(sibling.resolved);
        assert!(!sibling.in_workspace);
    }

    #[test]
    fn expands_tilde_and_env_and_detects_sensitive_credentials() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("ws");
        let fake_home = tmp.path().join("home");
        fs::create_dir_all(&ws).unwrap();
        fs::create_dir_all(fake_home.join(".ssh")).unwrap();
        fs::write(fake_home.join(".ssh/id_rsa"), "PRIVATE").unwrap();

        let mut ctx = NormalizeContext::for_workspace(ws);
        ctx.home_dir = Some(fake_home.clone());
        ctx.env.insert(
            "MY_HOME".to_owned(),
            fake_home.to_string_lossy().into_owned(),
        );

        let tilde = normalize_path("~/.ssh/id_rsa", &ctx);
        assert!(tilde.resolved);
        assert!(!tilde.in_workspace);
        assert!(tilde.is_sensitive);

        let env_ref = normalize_path("$MY_HOME/.ssh/id_rsa", &ctx);
        assert!(env_ref.resolved);
        assert!(!env_ref.in_workspace);
        assert!(env_ref.is_sensitive);
    }

    #[cfg(unix)]
    #[test]
    fn resolves_symlinks_before_dotdot_and_fails_closed_on_dangling_links() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("ws");
        let outside = tmp.path().join("outside");
        let outside_sub = outside.join("sub");
        fs::create_dir_all(&ws).unwrap();
        fs::create_dir_all(&outside_sub).unwrap();
        fs::write(outside.join("secret.txt"), "top secret").unwrap();

        // Symlink inside workspace -> outside/sub; accessing `link/../secret.txt` escapes workspace!
        symlink(&outside_sub, ws.join("link")).unwrap();
        // Dangling symlink inside workspace -> non-existent target.
        symlink(outside.join("does-not-exist"), ws.join("dangling")).unwrap();

        let ctx = NormalizeContext::for_workspace(ws.clone());

        let escaped = normalize_path("link/../secret.txt", &ctx);
        assert!(escaped.resolved);
        assert!(!escaped.in_workspace);

        let new_via_symlink = normalize_path("link/brand_new.txt", &ctx);
        assert!(new_via_symlink.resolved);
        assert!(!new_via_symlink.in_workspace);

        let dangling = normalize_path("dangling", &ctx);
        assert!(!dangling.resolved);
        assert!(!dangling.in_workspace);
        assert!(dangling.is_sensitive);
    }
}
