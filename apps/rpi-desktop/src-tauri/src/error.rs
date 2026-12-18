//! Centralized error types and structured IPC error serialization for `rpi-desktop`.

use rpi_client::{ClientError, DaemonError};
use rpi_config::ConfigError;
use serde::Serialize;
use std::path::PathBuf;

/// Structured IPC error payload returned to the TypeScript frontend.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IpcErrorPayload {
    /// Machine-readable error code (for example `"session_locked"`, `"session_busy"`, `"version_mismatch"`).
    pub code: String,
    /// Human-readable error message safe for direct UI display.
    pub message: String,
    /// Optional HTTP-style category (`"conflict_error"`, `"authentication_error"`, etc.).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_type: Option<String>,
    /// Whether retrying without changing inputs may succeed.
    pub retryable: bool,
    /// Optional structured metadata (for example version mismatch details or daemon log tail).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

/// Centralized desktop host error converted cleanly into [`IpcErrorPayload`].
#[derive(Debug, thiserror::Error)]
pub enum DesktopError {
    /// No active control-plane connection has been established yet.
    #[error("not connected to any rpi server")]
    NotConnected,
    /// Invalid user input, session ID, or profile configuration.
    #[error("{0}")]
    InvalidInput(String),
    /// Missing `$RPI_HOME` or `$HOME` environment directory.
    #[error("could not resolve $RPI_HOME or $HOME directory")]
    MissingHome,
    /// Control-plane client error from `rpi-client`.
    #[error(transparent)]
    Client(#[from] ClientError),
    /// Local daemon startup, probe, or lifecycle error.
    #[error(transparent)]
    Daemon(#[from] DaemonError),
    /// Host configuration parsing or validation error.
    #[error(transparent)]
    Config(#[from] ConfigError),
    /// OS keychain storage failure.
    #[error("keychain error: {0}")]
    Keychain(String),
    /// Filesystem I/O failure for `desktop.json` or `config.toml`.
    #[error("filesystem error ({path}): {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// Internal Tauri runtime failure.
    #[error("desktop runtime error: {0}")]
    Runtime(String),
}

impl DesktopError {
    /// Projects this error into the structured frontend [`IpcErrorPayload`].
    #[must_use]
    pub fn to_payload(&self) -> IpcErrorPayload {
        match self {
            Self::NotConnected => IpcErrorPayload {
                code: "not_connected".into(),
                message: self.to_string(),
                error_type: Some("connection_error".into()),
                retryable: true,
                details: None,
            },
            Self::InvalidInput(msg) => IpcErrorPayload {
                code: "invalid_input".into(),
                message: msg.clone(),
                error_type: Some("invalid_request_error".into()),
                retryable: false,
                details: None,
            },
            Self::MissingHome => IpcErrorPayload {
                code: "missing_home".into(),
                message: self.to_string(),
                error_type: Some("configuration_error".into()),
                retryable: false,
                details: None,
            },
            Self::Client(err) => match err {
                ClientError::Api(body) => IpcErrorPayload {
                    code: body.code.clone(),
                    message: body.message.clone(),
                    error_type: Some(format!("{:?}", body.error_type)),
                    retryable: body.retryable,
                    details: body.details.clone().map(serde_json::Value::Object),
                },
                ClientError::Transport(msg) => IpcErrorPayload {
                    code: "transport_error".into(),
                    message: msg.clone(),
                    error_type: Some("transport_error".into()),
                    retryable: true,
                    details: None,
                },
                ClientError::Protocol(msg) => IpcErrorPayload {
                    code: "protocol_error".into(),
                    message: msg.clone(),
                    error_type: Some("protocol_error".into()),
                    retryable: false,
                    details: None,
                },
                ClientError::InvalidEndpoint(msg) => IpcErrorPayload {
                    code: "invalid_endpoint".into(),
                    message: msg.clone(),
                    error_type: Some("invalid_request_error".into()),
                    retryable: false,
                    details: None,
                },
                _ => IpcErrorPayload {
                    code: "client_error".into(),
                    message: err.to_string(),
                    error_type: None,
                    retryable: false,
                    details: None,
                },
            },
            Self::Daemon(err) => match err {
                DaemonError::VersionMismatch { running, expected } => IpcErrorPayload {
                    code: "version_mismatch".into(),
                    message: err.to_string(),
                    error_type: Some("version_mismatch".into()),
                    retryable: false,
                    details: Some(serde_json::json!({
                        "running": running,
                        "expected": expected,
                    })),
                },
                DaemonError::ExitedEarly { status, log_tail } => IpcErrorPayload {
                    code: "daemon_exited_early".into(),
                    message: err.to_string(),
                    error_type: Some("daemon_error".into()),
                    retryable: true,
                    details: Some(serde_json::json!({
                        "status": status,
                        "logTail": log_tail,
                    })),
                },
                DaemonError::StartupTimeout { socket, log_tail } => IpcErrorPayload {
                    code: "daemon_startup_timeout".into(),
                    message: err.to_string(),
                    error_type: Some("daemon_error".into()),
                    retryable: true,
                    details: Some(serde_json::json!({
                        "socket": socket.display().to_string(),
                        "logTail": log_tail,
                    })),
                },
                DaemonError::Client(client_err) => Self::Client(client_err.clone()).to_payload(),
                other => IpcErrorPayload {
                    code: "daemon_error".into(),
                    message: other.to_string(),
                    error_type: Some("daemon_error".into()),
                    retryable: true,
                    details: None,
                },
            },
            Self::Config(err) => IpcErrorPayload {
                code: "config_error".into(),
                message: err.to_string(),
                error_type: Some("configuration_error".into()),
                retryable: false,
                details: None,
            },
            Self::Keychain(msg) => IpcErrorPayload {
                code: "keychain_error".into(),
                message: msg.clone(),
                error_type: Some("keychain_error".into()),
                retryable: false,
                details: None,
            },
            Self::Io { .. } => IpcErrorPayload {
                code: "io_error".into(),
                message: self.to_string(),
                error_type: Some("io_error".into()),
                retryable: false,
                details: None,
            },
            Self::Runtime(msg) => IpcErrorPayload {
                code: "runtime_error".into(),
                message: msg.clone(),
                error_type: Some("runtime_error".into()),
                retryable: false,
                details: None,
            },
        }
    }
}

impl Serialize for DesktopError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.to_payload().serialize(serializer)
    }
}
