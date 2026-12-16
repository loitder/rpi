//! Centralized error types for `rpi-cli`.

use thiserror::Error;

/// CLI-specific error kinds mapped to canonical process exit codes.
#[derive(Debug, Error)]
pub(crate) enum CliError {
    /// Invalid CLI arguments or missing required prompt (exit code `2`).
    #[error("{0}")]
    InvalidArgument(String),
    /// Invalid interactive command or user input (exit code `1` or TUI notice).
    #[error("{0}")]
    InvalidInput(String),
}

impl CliError {
    /// Constructs an argument-validation error (exit code `2`).
    pub(crate) fn invalid_arg(message: impl Into<String>) -> Self {
        Self::InvalidArgument(message.into())
    }

    /// Constructs an interactive input error.
    pub(crate) fn invalid_input(message: impl Into<String>) -> Self {
        Self::InvalidInput(message.into())
    }
}
