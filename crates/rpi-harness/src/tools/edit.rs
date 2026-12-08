use super::files;
use crate::error::tool_failure;
use rpi_agent::{AgentToolResult, BoxFuture, Tool, ToolContext, ToolError, ToolExecutionMode};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use similar::TextDiff;
use std::{path::PathBuf, time::Duration};

/// Arguments for replacing exactly one occurrence in a UTF-8 file.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EditParams {
    /// Absolute path or path relative to the tool's cwd.
    #[schemars(length(min = 1))]
    pub path: String,
    /// Nonempty exact text; overlapping matches also count as ambiguity.
    #[schemars(length(min = 1))]
    pub old_text: String,
    /// Replacement text; may be empty.
    pub new_text: String,
}

/// Edits one unambiguous occurrence and returns a bounded unified diff.
#[derive(Debug, Clone)]
pub struct EditTool {
    cwd: PathBuf,
    max_output_bytes: usize,
}
impl EditTool {
    /// Uses the supplied cwd and diff preview byte budget; paths are not sandboxed.
    pub fn new(cwd: PathBuf, max_output_bytes: usize) -> Self {
        Self {
            cwd,
            max_output_bytes,
        }
    }
}
impl Tool for EditTool {
    type Params = EditParams;
    fn name(&self) -> &str {
        "edit"
    }
    fn description(&self) -> &str {
        "Replace exactly one occurrence of old_text with new_text in a UTF-8 file (up to 16 MiB). Reject missing/ambiguous matches; return a unified diff."
    }
    fn execution_mode(&self) -> Option<ToolExecutionMode> {
        Some(ToolExecutionMode::Sequential)
    }
    fn execute(
        &self,
        params: EditParams,
        cx: ToolContext,
    ) -> BoxFuture<'_, Result<AgentToolResult, ToolError>> {
        Box::pin(async move {
            let path = files::resolve(&self.cwd, &params.path)?;
            let original = files::read(&path).await?;
            let old = &params.old_text;
            let Some(start) = original.find(old).filter(|_| !old.is_empty()) else {
                return Err(ToolError::new("old_text does not occur in the file"));
            };
            // Include overlapping occurrences in ambiguity detection.
            let next = start + original[start..].chars().next().map_or(0, char::len_utf8);
            if original[next..].contains(old) {
                return Err(ToolError::new(
                    "old_text is ambiguous; include more surrounding text",
                ));
            }
            let changed = original.replacen(old, &params.new_text, 1);
            let label = path.to_string_lossy().into_owned();
            let (changed, diff) = tokio::task::spawn_blocking(move || {
                let diff = TextDiff::configure()
                    .timeout(Duration::from_secs(1))
                    .diff_lines(&original, &changed)
                    .unified_diff()
                    .header(&format!("a/{label}"), &format!("b/{label}"))
                    .to_string();
                (changed, diff)
            })
            .await
            .map_err(|e| tool_failure("generate edit diff", e))?;
            if cx.cancellation.is_cancelled() {
                return Err(ToolError::new("edit cancelled before writing"));
            }
            // Once a write begins, await completion even if cancellation arrives.
            tokio::fs::write(&path, changed)
                .await
                .map_err(|e| tool_failure("write edited file", e))?;
            files::result(
                diff,
                json!({"path":path,"replacements":1}),
                self.max_output_bytes,
            )
            .await
        })
    }
}
