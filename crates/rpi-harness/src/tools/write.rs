use super::files;
use crate::error::tool_failure;
use rpi_agent::{AgentToolResult, BoxFuture, Tool, ToolContext, ToolError, ToolExecutionMode};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use std::path::PathBuf;

/// Arguments for creating or overwriting a UTF-8 file.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WriteParams {
    /// Absolute path or path relative to the tool's cwd.
    #[schemars(length(min = 1))]
    pub path: String,
    /// Complete replacement content.
    pub content: String,
}

/// Writes files and creates missing parent directories.
#[derive(Debug, Clone)]
pub struct WriteTool {
    cwd: PathBuf,
}

impl WriteTool {
    /// Uses the supplied cwd; paths are governed by session permission policy.
    #[must_use]
    pub fn new(cwd: PathBuf) -> Self {
        Self { cwd }
    }
}

impl Tool for WriteTool {
    type Params = WriteParams;
    fn name(&self) -> &str {
        "write"
    }
    fn description(&self) -> &str {
        "Create or overwrite a UTF-8 file, creating missing parent directories. Returns bytes written."
    }
    fn execution_mode(&self) -> Option<ToolExecutionMode> {
        Some(ToolExecutionMode::Sequential)
    }
    fn execute(
        &self,
        params: WriteParams,
        cx: ToolContext,
    ) -> BoxFuture<'_, Result<AgentToolResult, ToolError>> {
        Box::pin(async move {
            let path = files::resolve(&self.cwd, &params.path)?;
            if cx.cancellation.is_cancelled() {
                return Err(ToolError::new("write cancelled before writing"));
            }
            if let Some(parent) = path.parent() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .map_err(|e| tool_failure("create parent directories", e))?;
            }
            // Once filesystem mutation begins, await completion even on cancellation.
            tokio::fs::write(&path, &params.content)
                .await
                .map_err(|e| tool_failure("write file", e))?;
            Ok(AgentToolResult {
                content: format!("wrote {} bytes to {}", params.content.len(), path.display()),
                details: Some(json!({ "path": path, "bytes_written": params.content.len() })),
                ..Default::default()
            })
        })
    }
}
