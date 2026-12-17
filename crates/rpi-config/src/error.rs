//! Centralized error types for `rpi-config`.

use std::path::PathBuf;
use thiserror::Error;

/// Errors raised while discovering, parsing, validating, expanding, or persisting `rpi` configs.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ConfigError {
    /// Failed to perform filesystem I/O on a configuration or trust-store file.
    #[error("failed to access configuration file `{path}`: {source}")]
    Io {
        /// Target file or directory path.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Failed to parse TOML syntax or unknown/invalid fields in a configuration file.
    #[error("failed to parse configuration file `{path}`: {source}")]
    Parse {
        /// Path of the offending TOML file.
        path: PathBuf,
        /// Underlying TOML deserialization error.
        #[source]
        source: toml::de::Error,
    },

    /// Failed to serialize updated TOML contents during persistence.
    #[error("failed to serialize configuration file `{path}`: {source}")]
    Serialize {
        /// Target file path.
        path: PathBuf,
        /// Underlying TOML serialization error.
        #[source]
        source: toml::ser::Error,
    },

    /// Configuration or trust-store file declared an unsupported schema version.
    #[error("unsupported config version {found} in `{path}` (expected {expected})")]
    UnsupportedVersion {
        /// Path of the offending file.
        path: PathBuf,
        /// Version declared in the file.
        found: u32,
        /// Supported schema version.
        expected: u32,
    },

    /// Project-level configuration declared a host-only `[server]` section.
    #[error("`[server]` section in `{path}` is not allowed in project configuration")]
    DisallowedServerSection {
        /// Path of the project configuration file.
        path: PathBuf,
    },

    /// Referenced `${ENV_VAR}` placeholder was unset or empty.
    #[error("environment variable `{var}` referenced by `{field}` is not set or empty")]
    MissingEnvVar {
        /// Environment variable name inside `${...}`.
        var: String,
        /// Configuration field path referencing the variable.
        field: String,
    },

    /// User-global persistence was requested without a discoverable home directory.
    #[error("cannot resolve user-global config path: home directory is unavailable")]
    MissingHomeDir,

    /// Underlying policy rule compilation error from `rpi-policy`.
    #[error("invalid policy configuration: {0}")]
    Policy(#[from] rpi_policy::PolicyConfigError),

    /// General structural or semantic configuration error.
    #[error("{0}")]
    Invalid(String),
}
