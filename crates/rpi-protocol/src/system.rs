//! System health, server metadata, sanitized public config, and model descriptors.

use crate::permission::PermissionsConfig;
use serde::{Deserialize, Serialize};

/// Response body for `GET /healthz`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct HealthResponse {
    /// Process health status (for example `"ok"`).
    pub status: String,
}

/// Response body for `GET /readyz`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ReadyResponse {
    /// Whether the server is ready to accept new requests.
    pub ready: bool,
    /// Human-readable readiness status (for example `"ready"` or `"shutting_down"`).
    pub status: String,
}

/// Response body for `GET /v1/info`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ServerInfo {
    /// Service name (for example `"rpi-server"`).
    pub name: String,
    /// Running server crate version.
    pub version: String,
    /// Wire protocol version identifier (for example `"v1"`).
    pub protocol_version: String,
    /// Advertised capability/feature flags.
    #[serde(default)]
    pub features: Vec<String>,
    /// Number of sessions currently loaded in memory.
    pub loaded_sessions: usize,
}

/// Sanitized server default configuration returned by `GET /v1/config` (never contains secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PublicConfig {
    /// Default working directory used when `CreateSessionRequest::cwd` is omitted.
    pub default_cwd: String,
    /// Allowed workspace root directories; empty means unrestricted.
    #[serde(default)]
    pub allowed_roots: Vec<String>,
    /// Default model profile identifier, if configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model_id: Option<String>,
    /// Server-enforced permission ceiling merged with client session policies.
    pub permissions_ceiling: PermissionsConfig,
    /// Whether clients are allowed to select `full_access` permission mode.
    pub allow_full_access: bool,
    /// Built-in tool names available by default.
    #[serde(default)]
    pub builtin_tools: Vec<String>,
    /// Default per-run `maxSteps` budget.
    pub default_max_steps: usize,
    /// Default approval deadline in milliseconds, if configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_approval_timeout_ms: Option<u64>,
    /// Idle session auto-unload timeout in seconds, if enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_unload_seconds: Option<u64>,
    /// Loaded configuration file paths ordered from lowest to highest precedence.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub config_files: Vec<String>,
}

/// Model profile identifier reference bound to a session or configuration view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ModelRef {
    /// Configured model profile or remote model identifier.
    pub id: String,
    /// Optional provider name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
}

/// Declarative capability flags exposed for a configured model profile.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ModelCapabilities {
    /// Whether the model accepts image inputs.
    pub image_input: bool,
    /// Whether the model supports reasoning controls and thinking output.
    pub reasoning: bool,
    /// Whether the model supports tool calling.
    pub tool_calling: bool,
}

/// Sanitized model profile descriptor returned by `GET /v1/models` (never contains API keys).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    /// Model profile identifier accepted by session creation APIs.
    pub id: String,
    /// Configured provider name.
    pub provider: String,
    /// Wire API adapter name (for example `"openai-chat"` or `"anthropic-messages"`).
    pub api: String,
    /// Whether this profile is the server's default model.
    #[serde(default)]
    pub is_default: bool,
    /// Informational context window size in tokens, if declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// Maximum output tokens per inference step, if declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    /// Declared model capabilities.
    pub capabilities: ModelCapabilities,
}

/// Model reasoning effort level exposed across session and run options.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    /// Low reasoning effort.
    Low,
    /// Medium reasoning effort.
    Medium,
    /// High reasoning effort.
    High,
}

/// Partial model generation option override for sessions and runs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ModelOptionsPatch {
    /// Optional sampling temperature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    /// Optional maximum output tokens per step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    /// Optional explicit reasoning effort.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<ReasoningEffort>,
}
