use super::CapturedOutput;
use crate::error::tool_failure;
use rpi_agent::{AgentToolResult, ToolError};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use tokio::io::AsyncReadExt;

// Keep read/edit memory bounded; callers can use bash for larger/binary files.
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

pub(super) fn resolve(cwd: &Path, path: &str) -> Result<PathBuf, ToolError> {
    if path.is_empty() {
        return Err(ToolError::new("path must not be empty"));
    }
    Ok(cwd.join(path))
}

pub(super) async fn read(path: &Path) -> Result<String, ToolError> {
    let mut bytes = Vec::new();
    tokio::fs::File::open(path)
        .await
        .map_err(|e| tool_failure("open file", e))?
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|e| tool_failure("read file", e))?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(ToolError::new(
            "file exceeds 16 MiB; use bash to inspect a smaller range",
        ));
    }
    String::from_utf8(bytes).map_err(|e| tool_failure("file is not UTF-8", e))
}

pub(super) async fn result(
    text: String,
    mut details: Value,
    limit: usize,
) -> Result<AgentToolResult, ToolError> {
    let output = CapturedOutput::text(&text, limit).await?;
    details["output_bytes"] = json!(output.bytes());
    details["artifact"] = json!(output.artifact());
    Ok(AgentToolResult {
        details: Some(details),
        ..AgentToolResult::text(output.display())
    })
}
