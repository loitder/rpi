use super::search::{self, Rows, SearchCommand};
use crate::error::tool_failure;
use base64::{Engine, engine::general_purpose::STANDARD};
use rpi_agent::{AgentToolResult, BoxFuture, Tool, ToolContext, ToolError, ToolExecutionMode};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    ops::ControlFlow,
    path::{Path, PathBuf},
};

// Match Pi's default page size and per-line UTF-16 budget, including emoji.
const DEFAULT_LIMIT: usize = 100;
const MAX_LINE_UNITS: usize = 500;

/// Ripgrep search parameters, matching Pi's grep argument names.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
#[non_exhaustive]
pub struct GrepParams {
    /// Regex or literal text to search for.
    pub pattern: String,
    /// Directory or file, absolute or relative to cwd; defaults to cwd.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// File glob relative to the search root, such as src/**/*.rs or *.rs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glob: Option<String>,
    /// Case-insensitive matching; defaults to false.
    #[serde(default)]
    pub ignore_case: bool,
    /// Treat pattern as literal text rather than regex; defaults to false.
    #[serde(default)]
    pub literal: bool,
    /// Surrounding lines; fractions are floored and negative values become zero.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<f64>,
    /// Match count, default 100; fractions are floored and values below one become one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<f64>,
}

/// Searches via ripgrep JSON events without reopening matching files.
#[derive(Debug, Clone)]
pub struct GrepTool {
    cwd: PathBuf,
    max_output_bytes: usize,
    executable: PathBuf,
}
impl GrepTool {
    /// Uses rg from PATH and a byte budget for complete model-visible rows.
    pub fn new(cwd: PathBuf, max_output_bytes: usize) -> Self {
        Self {
            cwd,
            max_output_bytes,
            executable: "rg".into(),
        }
    }
    /// Selects a managed rg executable; no binaries are downloaded during execution.
    pub fn with_executable(mut self, executable: PathBuf) -> Self {
        self.executable = executable;
        self
    }
}
impl Tool for GrepTool {
    type Params = GrepParams;
    fn name(&self) -> &str {
        "grep"
    }
    fn description(&self) -> &str {
        "Search file contents for a regex or literal pattern. Returns matching lines with paths and line numbers, plus optional context. Respects .gitignore and includes hidden files. Defaults to 100 matches; output is byte-bounded and long lines are truncated to 500 characters."
    }
    fn execution_mode(&self) -> Option<ToolExecutionMode> {
        Some(ToolExecutionMode::Sequential)
    }
    fn execute(
        &self,
        params: GrepParams,
        cx: ToolContext,
    ) -> BoxFuture<'_, Result<AgentToolResult, ToolError>> {
        Box::pin(async move {
            let root = search::root(&self.cwd, params.path.as_deref()).await?;
            let is_directory = tokio::fs::metadata(&root)
                .await
                .map_err(|e| tool_failure("inspect search path", e))?
                .is_dir();
            let limit = search::limit(params.limit, DEFAULT_LIMIT);
            let context = search::context(params.context);
            // --no-config prevents RIPGREP_CONFIG_PATH from silently changing
            // regex, ignore or output semantics. JSON preserves separators in file
            // names and supplies context directly, even for files too large to read.
            // Pi reference: core/tools/grep.ts at 6cf20d5378b7.
            let mut args: Vec<OsString> = [
                "--no-config",
                "--json",
                "--line-number",
                "--color=never",
                "--hidden",
            ]
            .map(OsString::from)
            .to_vec();
            if params.ignore_case {
                args.push("--ignore-case".into());
            }
            if params.literal {
                args.push("--fixed-strings".into());
            }
            if let Some(glob) = params.glob.filter(|g| !g.is_empty()) {
                // Keep rg's whitelist precedence: an explicit positive glob may
                // include gitignored files. A second filter would diverge from Pi.
                let (negation, mut glob) = glob
                    .strip_prefix('!')
                    .map_or(("", glob.as_str()), |g| ("!", g));
                while let Some(rest) = glob.strip_prefix("./") {
                    glob = rest;
                }
                args.push(format!("--glob={negation}{glob}").into());
            }
            if context > 0 {
                args.extend([OsString::from("--context"), context.to_string().into()]);
            }
            args.push("--".into());
            args.push(params.pattern.into());
            // Run inside the search root and search '.': rg anchors globs to cwd,
            // and using an absolute symlink path can otherwise make every glob miss.
            args.push(if is_directory {
                OsString::from(".")
            } else {
                root.as_os_str().to_owned()
            });
            let cwd = if is_directory {
                root.clone()
            } else {
                root.parent().unwrap_or(&self.cwd).to_path_buf()
            };
            let command = SearchCommand {
                executable: self.executable.clone(),
                cwd,
                args,
                delimiter: b'\n',
            };
            let mut matches =
                Matches::new(root, is_directory, limit, context, self.max_output_bytes);
            let exit = command
                .run(&cx.cancellation, |record| matches.accept(record))
                .await?;
            // rg's exit 1 means no matches, not a failed tool invocation.
            if !exit.stopped && !matches!(exit.status.code(), Some(0 | 1)) {
                return Err(ToolError::new(format!(
                    "ripgrep failed ({}): {}",
                    exit.status, exit.stderr
                )));
            }
            if matches.count == 0 {
                return Ok(AgentToolResult::text("No matches found"));
            }
            Ok(matches.finish())
        })
    }
}

#[derive(Deserialize)]
struct RgText {
    text: Option<String>,
    bytes: Option<String>,
}
impl RgText {
    fn decode(self) -> Result<String, ToolError> {
        if let Some(text) = self.text {
            return Ok(text);
        }
        // rg encodes non-UTF-8 paths/lines as base64, so text-only decoding would
        // silently drop real matches. Replacement affects display, never the file.
        let bytes = STANDARD
            .decode(
                self.bytes
                    .ok_or_else(|| ToolError::new("ripgrep text is missing"))?,
            )
            .map_err(|e| tool_failure("decode ripgrep bytes", e))?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}
#[derive(Deserialize)]
struct MatchData {
    path: RgText,
    lines: RgText,
    line_number: u64,
}

struct Matches {
    root: PathBuf,
    is_directory: bool,
    limit: u64,
    context: u64,
    count: u64,
    more: bool,
    lines_truncated: bool,
    last_file: String,
    trailing_end: u64,
    rows: Rows,
}
impl Matches {
    fn new(root: PathBuf, is_directory: bool, limit: u64, context: u64, bytes: usize) -> Self {
        Self {
            root,
            is_directory,
            limit,
            context,
            count: 0,
            more: false,
            lines_truncated: false,
            last_file: String::new(),
            trailing_end: 0,
            rows: Rows::new(bytes),
        }
    }
    fn accept(&mut self, record: &[u8]) -> Result<ControlFlow<()>, ToolError> {
        let mut event: Value =
            serde_json::from_slice(record).map_err(|e| tool_failure("parse ripgrep event", e))?;
        let is_match = event["type"] == "match";
        if !is_match && event["type"] != "context" {
            return Ok(ControlFlow::Continue(()));
        }
        let data: MatchData = serde_json::from_value(event["data"].take())
            .map_err(|e| tool_failure("parse ripgrep match", e))?;
        let path = data.path.decode()?;
        let line = data.line_number;
        let text = data.lines.decode()?;
        if self.count < self.limit {
            self.push(&path, line, &text, is_match);
            if is_match {
                self.count += 1;
                if self.count == self.limit {
                    self.trailing_end = line.saturating_add(self.context);
                }
            }
            return Ok(ControlFlow::Continue(()));
        }
        let in_window = path == self.last_file && line <= self.trailing_end;
        // Extra matches inside the last match's context are rendered as context:
        // honor the match count without losing the requested trailing lines.
        if in_window {
            self.push(&path, line, &text, false);
        }
        // Seeing exactly N matches does not prove truncation. Look for N+1 before
        // reporting a limit, then finish the last selected match's context window.
        if is_match {
            self.more = true;
        }
        if self.more && !(in_window && line < self.trailing_end) {
            Ok(ControlFlow::Break(()))
        } else {
            Ok(ControlFlow::Continue(()))
        }
    }
    fn push(&mut self, path: &str, number: u64, text: &str, is_match: bool) {
        self.last_file = path.to_owned();
        let path = Path::new(path);
        let display = if self.is_directory {
            path.strip_prefix(&self.root).unwrap_or(path)
        } else {
            path.file_name().map(Path::new).unwrap_or(path)
        };
        let display = display.strip_prefix(".").unwrap_or(display);
        let display = search::posix(display);
        let text = text.strip_suffix('\n').unwrap_or(text);
        let text = text.strip_suffix('\r').unwrap_or(text);
        let end = text
            .char_indices()
            .scan(0, |units, (offset, ch)| {
                *units += ch.len_utf16();
                Some((offset + ch.len_utf8(), *units))
            })
            .take_while(|(_, units)| *units <= MAX_LINE_UNITS)
            .last()
            .map_or(0, |(end, _)| end);
        let text = if end < text.len() {
            self.lines_truncated = true;
            format!("{}... [truncated]", &text[..end])
        } else {
            text.to_owned()
        };
        if is_match {
            self.rows.push(&format!("{display}:{number}: {text}"));
        } else {
            self.rows.push(&format!("{display}-{number}- {text}"));
        }
    }
    fn finish(self) -> AgentToolResult {
        let mut details = json!({});
        let mut notices = Vec::new();
        if self.more {
            details["matchLimitReached"] = json!(self.limit);
            notices.push(format!(
                "{} matches limit reached. Use limit={} for more, or refine pattern",
                self.limit,
                self.limit.saturating_mul(2)
            ));
        }
        if self.lines_truncated {
            details["linesTruncated"] = json!(true);
            notices
                .push("Some lines truncated to 500 characters. Use read to see full lines".into());
        }
        self.rows.finish(details, notices)
    }
}
