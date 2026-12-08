use crate::error::tool_failure;
use rpi_agent::ToolError;
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;
use tokio::io::AsyncWriteExt;

/// Collects raw output with bounded memory, spilling to a file on truncation.
///
/// Chunk boundaries do not affect UTF-8 decoding. Invalid bytes are replaced in
/// the preview; retained artifacts contain the original bytes. Drop cleans up
/// unfinished artifacts. After any I/O error, discard the capture.
#[derive(Debug)]
pub struct OutputCapture {
    limit: usize,
    preview: Vec<u8>,
    bytes: usize,
    file: Option<(NamedTempFile, tokio::fs::File)>,
}

impl OutputCapture {
    /// Sets the maximum encoded preview bytes, excluding the truncation notice.
    /// Zero is allowed and retains any nonempty output as an artifact.
    pub fn new(max_output_bytes: usize) -> Self {
        Self {
            limit: max_output_bytes,
            preview: Vec::new(),
            bytes: 0,
            file: None,
        }
    }

    async fn spill(&mut self) -> Result<(), ToolError> {
        if self.file.is_none() {
            let artifact = tempfile::Builder::new()
                .prefix("rpi-output-")
                .tempfile()
                .map_err(|e| tool_failure("create output artifact", e))?;
            let mut file = tokio::fs::File::from_std(
                artifact
                    .reopen()
                    .map_err(|e| tool_failure("open artifact", e))?,
            );
            file.write_all(&self.preview)
                .await
                .map_err(|e| tool_failure("write artifact", e))?;
            self.file = Some((artifact, file));
        }
        Ok(())
    }

    /// Appends raw bytes, retaining the complete stream if the preview overflows.
    ///
    /// # Errors
    /// Returns artifact I/O failures or a byte-count overflow. Discard the capture
    /// on error; partially written output must not be presented as complete.
    pub async fn push(&mut self, bytes: &[u8]) -> Result<(), ToolError> {
        let total = self
            .bytes
            .checked_add(bytes.len())
            .ok_or_else(|| ToolError::new("output byte count overflow"))?;
        if total > self.limit {
            self.spill().await?;
        }
        if let Some((_, file)) = &mut self.file {
            file.write_all(bytes)
                .await
                .map_err(|e| tool_failure("write artifact", e))?;
        }
        let remaining = self.limit.saturating_sub(self.preview.len());
        self.preview
            .extend_from_slice(&bytes[..bytes.len().min(remaining)]);
        self.bytes = total;
        Ok(())
    }

    /// Finishes the preview and retains a complete artifact only when truncated.
    /// Artifacts survive the capture and session; the caller or OS may delete them.
    ///
    /// # Errors
    /// Returns failures flushing or retaining the output artifact.
    pub async fn finish(mut self) -> Result<CapturedOutput, ToolError> {
        let mut raw_preview = self.preview.as_slice();
        // An incomplete scalar at a truncated boundary is omitted, not replaced.
        if self.bytes > self.preview.len()
            && let Err(error) = std::str::from_utf8(raw_preview)
            && error.error_len().is_none()
        {
            raw_preview = &raw_preview[..error.valid_up_to()];
        }
        let mut text = String::from_utf8_lossy(raw_preview).into_owned();
        if text.len() > self.limit {
            // Replacement characters may expand invalid bytes beyond the budget.
            let mut end = self.limit;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            self.spill().await?;
        }
        let artifact = if let Some((artifact, mut file)) = self.file {
            file.flush()
                .await
                .map_err(|e| tool_failure("flush artifact", e))?;
            drop(file);
            let (_, path) = artifact
                .keep()
                .map_err(|e| tool_failure("retain output artifact", e.error))?;
            Some(path)
        } else {
            None
        };
        Ok(CapturedOutput {
            text,
            bytes: self.bytes,
            artifact,
        })
    }
}

/// A bounded UTF-8 preview and, when truncated, a retained full-output artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedOutput {
    text: String,
    bytes: usize,
    artifact: Option<PathBuf>,
}

impl CapturedOutput {
    /// Captures complete text using the same limits as streaming byte capture.
    ///
    /// # Errors
    /// Returns failures creating, writing or retaining an output artifact.
    pub async fn text(text: &str, max_output_bytes: usize) -> Result<Self, ToolError> {
        let mut capture = OutputCapture::new(max_output_bytes);
        capture.push(text.as_bytes()).await?;
        capture.finish().await
    }

    /// Preview without the truncation notice.
    pub fn preview(&self) -> &str {
        &self.text
    }
    /// Total original bytes, before UTF-8 replacement or truncation.
    pub fn bytes(&self) -> usize {
        self.bytes
    }
    /// Whether the model preview omits output because of the byte budget.
    pub fn is_truncated(&self) -> bool {
        self.artifact.is_some()
    }
    /// Full raw output file, retained only when the preview was truncated.
    pub fn artifact(&self) -> Option<&Path> {
        self.artifact.as_deref()
    }
    /// Model-visible preview with the full-output location when truncated.
    pub fn display(&self) -> String {
        match &self.artifact {
            Some(path) => format!(
                "{}\n[truncated; full output ({} bytes): {}]",
                self.text,
                self.bytes,
                path.display()
            ),
            None => self.text.clone(),
        }
    }
}
