//! Serializable generation options and independent runtime controls.
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio_util::sync::CancellationToken;
/// Explicit reasoning effort, only accepted by supporting adapters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningLevel {
    /// Low effort.
    Low,
    /// Medium effort.
    Medium,
    /// High effort.
    High,
}
/// Tool selection for one response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolChoice {
    /// Provider chooses whether to call tools.
    Auto,
    /// Disable tools.
    None,
    /// Require some tool.
    Required,
    /// Require a declared tool.
    Named(String),
}
/// Typed model options. Unsupported explicit choices fail before network I/O.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RequestOptions {
    /// Sampling temperature.
    pub temperature: Option<f32>,
    /// Positive output token limit.
    pub max_tokens: Option<u32>,
    /// Reasoning effort.
    pub reasoning: Option<ReasoningLevel>,
    /// Tool selection.
    pub tool_choice: Option<ToolChoice>,
}
/// Per-request cancellation and timeout, beginning at first polling.
#[derive(Debug, Clone, Default)]
pub struct RequestControl {
    /// Total elapsed time, including consumer pauses.
    pub timeout: Option<Duration>,
    /// Independently created by default; explicitly share for grouped cancellation.
    pub cancellation: CancellationToken,
}
/// Hard response memory bounds, applied before appending received data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceLimits {
    /// Maximum raw SSE event bytes (default 1 MiB).
    pub max_sse_event_bytes: usize,
    /// Maximum response bytes (default 16 MiB).
    pub max_response_bytes: usize,
    /// Maximum content blocks (default 1024).
    pub max_blocks: usize,
    /// Maximum JSON argument bytes per tool (default 1 MiB).
    pub max_tool_arguments_bytes: usize,
}
impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            max_sse_event_bytes: 1024 * 1024,
            max_response_bytes: 16 * 1024 * 1024,
            max_blocks: 1024,
            max_tool_arguments_bytes: 1024 * 1024,
        }
    }
}
