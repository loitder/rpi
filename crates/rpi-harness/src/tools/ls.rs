use super::search::{self, Rows};
use crate::error::tool_failure;
use rpi_agent::{AgentToolResult, BoxFuture, Tool, ToolContext, ToolError, ToolExecutionMode};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use std::path::PathBuf;

const DEFAULT_LIMIT: usize = 500;

/// Directory listing parameters, matching Pi's ls tool.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct LsParams {
    /// Directory to list; defaults to cwd.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Entry count, default 500; fractions are floored, values below one become one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<f64>,
}

/// Lists directory entries, including hidden entries and directory suffixes.
#[derive(Debug, Clone)]
pub struct LsTool {
    cwd: PathBuf,
    max_output_bytes: usize,
}
impl LsTool {
    /// Uses the supplied cwd and a byte budget for complete entry rows.
    pub fn new(cwd: PathBuf, max_output_bytes: usize) -> Self {
        Self {
            cwd,
            max_output_bytes,
        }
    }
}
impl Tool for LsTool {
    type Params = LsParams;
    fn name(&self) -> &str {
        "ls"
    }
    fn description(&self) -> &str {
        "List directory entries sorted alphabetically ignoring case. Includes dotfiles; directories have a '/' suffix. Defaults to 500 entries with byte-bounded output."
    }
    fn execution_mode(&self) -> Option<ToolExecutionMode> {
        Some(ToolExecutionMode::Sequential)
    }
    fn execute(
        &self,
        params: LsParams,
        cx: ToolContext,
    ) -> BoxFuture<'_, Result<AgentToolResult, ToolError>> {
        Box::pin(async move {
            let root = search::root(&self.cwd, params.path.as_deref()).await?;
            let limit = search::limit(params.limit, DEFAULT_LIMIT);
            let mut directory = tokio::fs::read_dir(&root)
                .await
                .map_err(|e| tool_failure("read directory", e))?;
            let mut entries = Vec::new();
            while let Some(entry) = directory
                .next_entry()
                .await
                .map_err(|e| tool_failure("list directory", e))?
            {
                if cx.cancellation.is_cancelled() {
                    return Err(ToolError::new("directory listing cancelled"));
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                entries.push((name.to_lowercase(), name, entry.path()));
            }
            // Pi sorts case-insensitively before paging. A fixed lexical order
            // and exact-name tie-break keep rpi pages stable across host locales.
            entries.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
            let mut count = 0_u64;
            let mut more = false;
            let mut rows = Rows::new(self.max_output_bytes);
            for (_, mut name, path) in entries {
                if cx.cancellation.is_cancelled() {
                    return Err(ToolError::new("directory listing cancelled"));
                }
                // Follow links for the directory marker; tolerate entries removed
                // during listing and broken links, as Pi does, instead of failing
                // an otherwise useful page because the workspace changed.
                let Ok(metadata) = tokio::fs::metadata(path).await else {
                    continue;
                };
                if count == limit {
                    more = true;
                    break;
                }
                if metadata.is_dir() {
                    name.push('/');
                }
                rows.push(&name);
                count += 1;
            }
            if count == 0 {
                return Ok(AgentToolResult::text("(empty directory)"));
            }
            let mut details = json!({});
            let mut notices = Vec::new();
            if more {
                details["entryLimitReached"] = json!(limit);
                notices.push(format!(
                    "{limit} entries limit reached. Use limit={} for more",
                    limit.saturating_mul(2)
                ));
            }
            Ok(rows.finish(details, notices))
        })
    }
}
