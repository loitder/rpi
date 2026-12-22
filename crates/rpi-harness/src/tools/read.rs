use super::files;
use crate::error::tool_failure;
use rpi_agent::{AgentToolResult, BoxFuture, Tool, ToolContext, ToolError, ToolExecutionMode};
use rpi_protocol::ArtifactId;
use rpi_session::{ArtifactStore, StoreError};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use std::{num::NonZeroUsize, path::PathBuf};

/// Arguments for reading a UTF-8 line range from a workspace file or session `artifact://art_*` URI.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadParams {
    /// Absolute path, path relative to the tool's cwd, or session `artifact://art_*` URI.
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

fn has_artifact_scheme(raw: &str) -> bool {
    raw.get(..11)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("artifact://"))
}

/// Reads bounded UTF-8 workspace files or paginated session `artifact://art_*` text outputs.
#[derive(Debug, Clone)]
pub struct ReadTool {
    cwd: PathBuf,
    artifacts: Option<ArtifactStore>,
}

impl ReadTool {
    /// Binds [`ReadTool`] to `cwd` and the owning session's [`ArtifactStore`].
    #[must_use]
    pub fn new(cwd: PathBuf, artifacts: ArtifactStore) -> Self {
        Self {
            cwd,
            artifacts: Some(artifacts),
        }
    }

    /// Creates a [`ReadTool`] without an attached session [`ArtifactStore`] (workspace files only).
    #[must_use]
    pub fn without_artifacts(cwd: PathBuf) -> Self {
        Self {
            cwd,
            artifacts: None,
        }
    }
}

impl Tool for ReadTool {
    type Params = ReadParams;
    fn name(&self) -> &str {
        "read"
    }
    fn description(&self) -> &str {
        "Read a UTF-8 file (up to 16 MiB) or a session artifact (`artifact://art_*`). offset is a 1-based line number; limit defaults to 2000."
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
            let offset = params.offset.get();
            let limit = params.limit.get();

            if has_artifact_scheme(&params.path) {
                if !rpi_policy::is_valid_artifact_uri(&params.path) {
                    return Err(ToolError::new(format!(
                        "invalid artifact URI: {}",
                        params.path
                    )));
                }
                let raw_id = &params.path["artifact://".len()..];
                let id = ArtifactId::try_new(raw_id)
                    .map_err(|e| tool_failure("invalid artifact id", e))?;
                let artifacts = self.artifacts.clone().ok_or_else(|| {
                    ToolError::new("session artifact store is not available for artifact:// reads")
                })?;
                let read_outcome =
                    tokio::task::spawn_blocking(move || artifacts.read_lines(&id, offset, limit))
                        .await
                        .map_err(|e| tool_failure("read artifact task", e))?;
                return match read_outcome {
                    Ok(page) => {
                        if offset > page.total_lines.max(1) {
                            return Err(ToolError::new(format!(
                                "offset {offset} exceeds artifact length ({} lines)",
                                page.total_lines
                            )));
                        }
                        let returned = page.lines.len();
                        let mut selected = page.lines.join("\n");
                        if page.has_more {
                            selected.push_str(&format!(
                                "\n[showing lines {offset}-{} of {}; continue with offset {}]",
                                offset - 1 + returned,
                                page.total_lines,
                                offset + returned
                            ));
                        }
                        Ok(AgentToolResult {
                            content: selected,
                            details: Some(json!({
                                "artifact_id": page.artifact_id,
                                "media_type": page.media_type,
                                "offset": offset,
                                "lines": returned,
                                "total_lines": page.total_lines,
                                "total_bytes": page.total_bytes,
                                "has_more": page.has_more,
                            })),
                            ..Default::default()
                        })
                    }
                    Err(StoreError::NonTextArtifact(art_id)) => Ok(AgentToolResult::text(format!(
                        "[artifact://{art_id} is a non-text binary media artifact and cannot be read as UTF-8 lines]"
                    ))),
                    Err(StoreError::ArtifactNotFound(art_id)) => Err(ToolError::new(format!(
                        "artifact not found in current session: artifact://{art_id}"
                    ))),
                    Err(err) => Err(tool_failure("read artifact", err)),
                };
            }

            let path = files::resolve(&self.cwd, &params.path)?;
            let text = files::read(&path).await?;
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
            Ok(AgentToolResult {
                content: selected,
                details: Some(json!({
                    "path": path,
                    "offset": offset,
                    "lines": returned,
                    "total_lines": total,
                    "has_more": has_more,
                })),
                ..Default::default()
            })
        })
    }
}
