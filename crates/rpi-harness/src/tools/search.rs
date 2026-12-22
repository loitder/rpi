//! Shared search mechanics follow Pi's grep/find/ls contracts:
//! <https://github.com/badlogic/pi-mono/tree/6cf20d5378b764e6115faf5aba250a998765401e/packages/coding-agent/src/core/tools>
use crate::error::tool_failure;
use rpi_agent::{AgentToolResult, CancellationToken, ToolError};
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    ops::ControlFlow,
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader},
    process::Command,
};

// Pi accepts numeric counts, floors fractions and clamps limits below one.
// Keep decimal/exponent formatting out of command arguments, as rg/fd expect integers.
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
// rg emits a complete matching source line in one JSON record. Bound a malformed
// or enormous record independently of the model preview instead of exhausting RAM.
const MAX_RECORD_BYTES: usize = 16 * 1024 * 1024;
const MAX_SEARCH_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
const MAX_DIAGNOSTIC_BYTES: usize = 8192;

pub(super) fn limit(value: Option<f64>, default: usize) -> u64 {
    value
        .unwrap_or(default as f64)
        .floor()
        .clamp(1.0, MAX_SAFE_INTEGER as f64) as u64
}
pub(super) fn context(value: Option<f64>) -> u64 {
    value
        .unwrap_or(0.0)
        .floor()
        .clamp(0.0, MAX_SAFE_INTEGER as f64) as u64
}

pub(super) async fn root(cwd: &Path, input: Option<&str>) -> Result<PathBuf, ToolError> {
    let path = cwd.join(input.filter(|p| !p.is_empty()).unwrap_or("."));
    // An absolute, normalized root keeps fd path-glob anchoring independent of the
    // host cwd. rg still searches '.' within that root to handle symlinked roots.
    tokio::fs::canonicalize(&path)
        .await
        .map_err(|e| tool_failure(&format!("access {}", path.display()), e))
}

pub(super) fn posix(path: &Path) -> String {
    #[cfg(windows)]
    {
        path.to_string_lossy().replace('\\', "/")
    }
    #[cfg(not(windows))]
    {
        path.to_string_lossy().into_owned()
    }
}

/// A bounded prefix of complete rows; search pages can be rerun with narrower
/// filters, so they need neither partial path/line references nor unbounded files.
pub(super) struct Rows {
    text: String,
    max_bytes: usize,
    total_bytes: usize,
    total_lines: usize,
    output_lines: usize,
    truncated: bool,
}
impl Rows {
    pub fn new() -> Self {
        Self {
            text: String::new(),
            max_bytes: MAX_SEARCH_OUTPUT_BYTES,
            total_bytes: 0,
            total_lines: 0,
            output_lines: 0,
            truncated: false,
        }
    }
    pub fn push(&mut self, line: &str) {
        let bytes = line.len().saturating_add(usize::from(self.total_lines > 0));
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.total_lines += 1;
        if !self.truncated && self.total_bytes <= self.max_bytes {
            if self.output_lines > 0 {
                self.text.push('\n');
            }
            self.text.push_str(line);
            self.output_lines += 1;
        } else {
            self.truncated = true;
        }
    }
    pub fn finish(self, mut details: Value, mut notices: Vec<String>) -> AgentToolResult {
        if self.truncated {
            notices.push(format!(
                "{} bytes limit reached; refine the query or increase the output budget",
                self.max_bytes
            ));
            details["truncation"] = json!({
                "truncated": true, "truncatedBy": "bytes", "totalLines": self.total_lines,
                "totalBytes": self.total_bytes, "outputLines": self.output_lines,
                "outputBytes": self.text.len(), "maxBytes": self.max_bytes,
                "firstLineExceedsLimit": self.output_lines == 0,
            });
        }
        let mut content = self.text;
        if !notices.is_empty() {
            content.push_str(&format!("\n\n[{}]", notices.join(". ")));
        }
        let details = if details.as_object().is_some_and(|v| !v.is_empty()) {
            Some(details)
        } else {
            None
        };
        AgentToolResult {
            content,
            details,
            ..Default::default()
        }
    }
}

pub(super) struct SearchCommand {
    pub executable: PathBuf,
    pub cwd: PathBuf,
    pub args: Vec<OsString>,
    pub delimiter: u8,
}

pub(super) struct SearchExit {
    pub status: ExitStatus,
    pub stopped: bool,
    pub stderr: String,
}

impl SearchCommand {
    /// Spawn directly instead of invoking a shell: glob/regex text stays data,
    /// and cancellation can kill and await the exact process that owns the pipes.
    pub async fn run(
        self,
        cancellation: &CancellationToken,
        mut on_record: impl FnMut(&[u8]) -> Result<ControlFlow<()>, ToolError>,
    ) -> Result<SearchExit, ToolError> {
        if cancellation.is_cancelled() {
            return Err(ToolError::new("search cancelled before execution"));
        }
        let mut child = Command::new(&self.executable)
            .args(&self.args)
            .current_dir(&self.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| {
                tool_failure(
                    &format!(
                        "start {}; install it or configure the tool executable",
                        self.executable.display()
                    ),
                    e,
                )
            })?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| ToolError::new("missing search stdout"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| ToolError::new("missing search stderr"))?;
        let execution = async {
            let records = async {
                let mut reader = BufReader::new(stdout);
                let mut record = Vec::new();
                loop {
                    if !read_record(&mut reader, self.delimiter, &mut record).await? {
                        return Ok(false);
                    }
                    if on_record(&record)?.is_break() {
                        return Ok(true);
                    }
                }
            };
            let outcome = tokio::select! {
                result = records => result,
                _ = cancellation.cancelled() => Err(ToolError::new("search cancelled")),
            };
            if !matches!(outcome, Ok(false)) {
                // A limit, parse error or cancellation must still reap the child.
                // Returning on the signal alone would leave work outside the run.
                let _ = child.start_kill();
                let status = child
                    .wait()
                    .await
                    .map_err(|e| tool_failure("wait for search", e))?;
                return outcome.map(|_| (status, true));
            }
            let status = tokio::select! {
                status = child.wait() => status.map_err(|e| tool_failure("wait for search", e))?,
                _ = cancellation.cancelled() => {
                    let _ = child.start_kill();
                    child.wait().await.map_err(|e| tool_failure("wait for cancelled search", e))?;
                    return Err(ToolError::new("search cancelled"));
                }
            };
            Ok((status, false))
        };
        // Drain stderr concurrently even after its preview fills: an unread pipe
        // could otherwise prevent the child from exiting and stall cancellation.
        let (outcome, stderr) = tokio::join!(execution, diagnostic(stderr));
        let (status, stopped) = outcome?;
        Ok(SearchExit {
            status,
            stopped,
            stderr: stderr?,
        })
    }
}

async fn read_record(
    reader: &mut (impl AsyncBufRead + Unpin),
    delimiter: u8,
    record: &mut Vec<u8>,
) -> Result<bool, ToolError> {
    record.clear();
    loop {
        let chunk = reader
            .fill_buf()
            .await
            .map_err(|e| tool_failure("read search output", e))?;
        if chunk.is_empty() {
            return Ok(!record.is_empty());
        }
        let end = chunk.iter().position(|b| *b == delimiter);
        let count = end.unwrap_or(chunk.len());
        if record.len().saturating_add(count) > MAX_RECORD_BYTES {
            return Err(ToolError::new(
                "search output record exceeds 16 MiB; narrow the query",
            ));
        }
        record.extend_from_slice(&chunk[..count]);
        reader.consume(count + usize::from(end.is_some()));
        if end.is_some() {
            return Ok(true);
        }
    }
}

async fn diagnostic(mut reader: impl AsyncRead + Unpin) -> Result<String, ToolError> {
    let mut preview = Vec::new();
    let mut chunk = [0; 4096];
    loop {
        let count = reader
            .read(&mut chunk)
            .await
            .map_err(|e| tool_failure("read search diagnostic", e))?;
        if count == 0 {
            break;
        }
        preview.extend_from_slice(&chunk[..count.min(MAX_DIAGNOSTIC_BYTES - preview.len())]);
    }
    Ok(String::from_utf8_lossy(&preview).trim().to_owned())
}
