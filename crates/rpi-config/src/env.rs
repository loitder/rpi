//! Environment placeholder expansion, tilde expansion, path canonicalization, and atomic writes.

use crate::error::ConfigError;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

/// Expands `${ENV_VAR}` placeholders in a secret configuration string using process env vars.
///
/// Placeholder names may contain only ASCII letters, digits, and `_`. Any referenced variable
/// that is unset or empty returns [`ConfigError::MissingEnvVar`].
///
/// # Errors
/// Returns [`ConfigError::MissingEnvVar`] if a referenced variable is unset or empty, or
/// [`ConfigError::Invalid`] if a `${...}` placeholder is malformed.
pub fn expand_env_vars(raw: &str, field: &str) -> Result<String, ConfigError> {
    expand_env_vars_with(raw, field, |key| std::env::var(key).ok())
}

/// Deterministic variant of [`expand_env_vars`] accepting an explicit environment lookup closure.
///
/// # Errors
/// Returns [`ConfigError::MissingEnvVar`] if a referenced variable is unset or empty, or
/// [`ConfigError::Invalid`] if a `${...}` placeholder is malformed.
pub fn expand_env_vars_with(
    raw: &str,
    field: &str,
    env: impl Fn(&str) -> Option<String>,
) -> Result<String, ConfigError> {
    let mut output = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find("${") {
        output.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find('}') else {
            return Err(ConfigError::Invalid(format!(
                "unclosed `${{...}}` placeholder in `{field}`"
            )));
        };
        let var_name = &after_open[..end];
        if var_name.is_empty()
            || !var_name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(ConfigError::Invalid(format!(
                "invalid environment variable name `{var_name}` in `{field}`"
            )));
        }
        let value =
            env(var_name)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| ConfigError::MissingEnvVar {
                    var: var_name.to_owned(),
                    field: field.to_owned(),
                })?;
        output.push_str(&value);
        rest = &after_open[end + 1..];
    }
    output.push_str(rest);
    Ok(output)
}

/// Expands a leading `~` or `~/` prefix using `home_dir`, leaving all other paths untouched.
#[must_use]
pub(crate) fn expand_tilde(path: &Path, home_dir: Option<&Path>) -> PathBuf {
    let Some(home) = home_dir else {
        return path.to_path_buf();
    };
    let Some(raw) = path.to_str() else {
        return path.to_path_buf();
    };
    if raw == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return home.join(rest);
    }
    path.to_path_buf()
}

/// Canonicalizes `path` when possible, falling back to the original path for non-existent targets.
#[must_use]
pub(crate) fn canonicalize_best_effort(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Writes `contents` to `path` via a sibling temp file, `sync_all`, and atomic rename.
pub(crate) fn atomic_write_string(path: &Path, contents: &str) -> Result<(), ConfigError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|source| ConfigError::Io {
        path: parent.to_path_buf(),
        source,
    })?;

    let mut tmp = NamedTempFile::new_in(parent).map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    tmp.write_all(contents.as_bytes())
        .map_err(|source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    tmp.as_file().sync_all().map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    tmp.persist(path).map_err(|err| ConfigError::Io {
        path: path.to_path_buf(),
        source: err.error,
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn expand_env_vars_handles_full_embedded_missing_empty_and_malformed() {
        let vars: HashMap<&str, &str> = HashMap::from([
            ("API_KEY", "sk-secret-123"),
            ("EMPTY_VAR", ""),
            ("SUFFIX", "tail"),
        ]);
        let lookup = |k: &str| vars.get(k).map(|v| (*v).to_owned());

        assert_eq!(
            expand_env_vars_with("${API_KEY}", "providers.anthropic.api_key", lookup).unwrap(),
            "sk-secret-123"
        );
        assert_eq!(
            expand_env_vars_with("prefix-${API_KEY}-${SUFFIX}", "server.token", lookup).unwrap(),
            "prefix-sk-secret-123-tail"
        );
        assert_eq!(
            expand_env_vars_with("literal-key", "providers.anthropic.api_key", lookup).unwrap(),
            "literal-key"
        );

        let missing = expand_env_vars_with("${MISSING_KEY}", "providers.anthropic.api_key", lookup)
            .unwrap_err();
        assert!(matches!(
            missing,
            ConfigError::MissingEnvVar { ref var, ref field }
                if var == "MISSING_KEY" && field == "providers.anthropic.api_key"
        ));

        let empty = expand_env_vars_with("${EMPTY_VAR}", "server.token", lookup).unwrap_err();
        assert!(matches!(
            empty,
            ConfigError::MissingEnvVar { ref var, ref field }
                if var == "EMPTY_VAR" && field == "server.token"
        ));

        let unclosed = expand_env_vars_with("${API_KEY", "server.token", lookup).unwrap_err();
        assert!(matches!(unclosed, ConfigError::Invalid(_)));

        let bad_name = expand_env_vars_with("${BAD-NAME}", "server.token", lookup).unwrap_err();
        assert!(matches!(bad_name, ConfigError::Invalid(_)));
    }
}
