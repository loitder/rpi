use super::files;
use rpi_agent::{AgentToolResult, BoxFuture, Tool, ToolContext, ToolError, ToolExecutionMode};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use std::{num::NonZeroUsize, path::PathBuf};

/// Arguments for reading a UTF-8 line range.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadParams {
    /// Absolute path or path relative to the tool's cwd.
    #[schemars(length(min = 1))]
    pub path: String,
    /// First line, starting at one; defaults to one.
    #[serde(default = "default_offset")]
    pub offset: NonZeroUsize,
    /// Maximum selected lines; defaults to 2000.
    #[serde(default = "default_limit")]
    pub limit: NonZeroUsize,
}

fn default_offset() -> NonZeroUsize {
    NonZeroUsize::MIN
}
fn default_limit() -> NonZeroUsize {
    NonZeroUsize::new(2000).expect("default line limit is positive")
}

/// Reads bounded UTF-8 files without changing the process working directory.
#[derive(Debug, Clone)]
pub struct ReadTool {
    cwd: PathBuf,
    max_output_bytes: usize,
}

impl ReadTool {
    /// Uses the supplied cwd and preview byte budget; paths are not sandboxed.
    pub fn new(cwd: PathBuf, max_output_bytes: usize) -> Self {
        Self {
            cwd,
            max_output_bytes,
        }
    }
}

impl Tool for ReadTool {
    type Params = ReadParams;
    fn name(&self) -> &str {
        "read"
    }
    fn description(&self) -> &str {
        "Read a UTF-8 file (up to 16 MiB). offset is a 1-based line number; limit defaults to 2000. Large selected output is saved as an artifact."
    }
    fn execution_mode(&self) -> Option<ToolExecutionMode> {
        Some(ToolExecutionMode::Sequential)
    }
    fn execute(
        &self,
        params: ReadParams,
        _: ToolContext,
    ) -> BoxFuture<'_, Result<AgentToolResult, ToolError>> {
        Box::pin(async move {
            let path = files::resolve(&self.cwd, &params.path)?;
            let text = files::read(&path).await?;
            let offset = params.offset.get();
            let limit = params.limit.get();
            let total = text.split_inclusive('\n').count();
            if offset > total.max(1) {
                return Err(ToolError::new(format!(
                    "offset {offset} exceeds file length ({total} lines)"
                )));
            }
            let mut selected: String = text
                .split_inclusive('\n')
                .skip(offset - 1)
                .take(limit)
                .collect();
            let returned = selected.split_inclusive('\n').count();
            let has_more = offset - 1 + returned < total;
            if has_more {
                selected.push_str(&format!(
                    "\n[showing lines {offset}-{} of {total}; continue with offset {}]",
                    offset - 1 + returned,
                    offset + returned
                ));
            }
            files::result(selected, json!({"path":path,"offset":offset,"lines":returned,"total_lines":total,"has_more":has_more}), self.max_output_bytes).await
        })
    }
}
