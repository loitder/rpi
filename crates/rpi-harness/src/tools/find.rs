use super::search::{self, Rows, SearchCommand};
use rpi_agent::{AgentToolResult, BoxFuture, Tool, ToolContext, ToolError, ToolExecutionMode};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use std::{
    ffi::OsString,
    ops::ControlFlow,
    path::{Path, PathBuf},
};

const DEFAULT_LIMIT: usize = 1000;

/// Glob search parameters, matching Pi's find tool.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct FindParams {
    /// Relative path glob, or a basename glob such as *.rs to match at any depth.
    pub pattern: String,
    /// Directory to search; defaults to cwd.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Result count, default 1000; fractions are floored, values below one become one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<f64>,
}

/// Finds paths via fd, respecting ignore rules and returning relative names.
#[derive(Debug, Clone)]
pub struct FindTool {
    cwd: PathBuf,
    max_output_bytes: usize,
    executable: PathBuf,
}
impl FindTool {
    /// Uses fd from PATH and a byte budget for complete result rows.
    pub fn new(cwd: PathBuf, max_output_bytes: usize) -> Self {
        Self {
            cwd,
            max_output_bytes,
            executable: "fd".into(),
        }
    }
    /// Selects a managed fd executable; use an absolute path for external installs.
    pub fn with_executable(mut self, executable: PathBuf) -> Self {
        self.executable = executable;
        self
    }
}
impl Tool for FindTool {
    type Params = FindParams;
    fn name(&self) -> &str {
        "find"
    }
    fn description(&self) -> &str {
        "Find files and directories by glob, respecting .gitignore and including hidden entries. Returns paths relative to the search directory. A basename glob matches at any depth; path globs are rooted at the search directory. Defaults to 1000 results with bounded output. Lowercase patterns ignore case. Requires fd."
    }
    fn execution_mode(&self) -> Option<ToolExecutionMode> {
        Some(ToolExecutionMode::Sequential)
    }
    fn execute(
        &self,
        params: FindParams,
        cx: ToolContext,
    ) -> BoxFuture<'_, Result<AgentToolResult, ToolError>> {
        Box::pin(async move {
            let root = search::root(&self.cwd, params.path.as_deref()).await?;
            let limit = search::limit(params.limit, DEFAULT_LIMIT);
            // NUL framing keeps a newline inside a filename from becoming two
            // results. It preserves Pi's path semantics without line-split loss.
            let mut args: Vec<OsString> = ["--color=never", "--hidden", "--print0"]
                .map(OsString::from)
                .to_vec();
            // Pi enables .gitignore outside repositories too, but leaves fd's
            // repository-aware default inside them so nested repos keep boundaries.
            if !inside_repository(&root).await {
                args.push("--no-require-git".into());
            }
            let mut pattern = params.pattern;
            #[cfg(windows)]
            {
                pattern = pattern.replace('\\', "/");
            }
            while let Some(rest) = pattern.strip_prefix("./") {
                pattern = rest.to_owned();
            }
            let path_pattern = pattern.contains('/');
            let ignore_case = pattern == pattern.to_lowercase();
            if path_pattern {
                args.push("--full-path".into());
                if !Path::new(&pattern).is_absolute() {
                    // fd full-path globs see absolute paths. Prefix an escaped root
                    // to keep 'src/*.rs' out of 'pkg/src', and decide smart case
                    // from the user's pattern rather than uppercase cwd components.
                    let mut escaped = String::new();
                    for ch in search::posix(&root).trim_end_matches('/').chars() {
                        if "\\*?[]{}".contains(ch) {
                            escaped.push('\\');
                        }
                        escaped.push(ch);
                    }
                    pattern = format!("{escaped}/{pattern}");
                    if ignore_case {
                        args.push("--ignore-case".into());
                    }
                }
            }
            // Probe one result past the page so an exact-size result set does not
            // falsely tell the model to keep increasing its limit (Pi #7121).
            args.extend([
                OsString::from("--glob"),
                "--max-results".into(),
                limit.saturating_add(1).to_string().into(),
                "--".into(),
                pattern.into(),
                root.as_os_str().to_owned(),
            ]);
            let mut count = 0_u64;
            let mut more = false;
            let mut rows = Rows::new(self.max_output_bytes);
            let command = SearchCommand {
                executable: self.executable.clone(),
                cwd: root.clone(),
                args,
                delimiter: 0,
            };
            let exit = command
                .run(&cx.cancellation, |record| {
                    if count == limit {
                        more = true;
                        return Ok(ControlFlow::Break(()));
                    }
                    let raw = String::from_utf8_lossy(record);
                    let path = Path::new(raw.as_ref());
                    let relative = path.strip_prefix(&root).unwrap_or(path);
                    let mut result = search::posix(relative);
                    // fd marks directories with a trailing slash, which Path components
                    // remove. Preserve it so users can distinguish files without stat.
                    if (raw.ends_with('/') || raw.ends_with(std::path::MAIN_SEPARATOR))
                        && !result.ends_with('/')
                    {
                        result.push('/');
                    }
                    rows.push(&result);
                    count += 1;
                    Ok(ControlFlow::Continue(()))
                })
                .await?;
            if !exit.stopped && !exit.status.success() && count == 0 {
                return Err(ToolError::new(format!(
                    "fd failed ({}): {}",
                    exit.status, exit.stderr
                )));
            }
            if count == 0 {
                return Ok(AgentToolResult::text("No files found matching pattern"));
            }
            let mut details = json!({});
            let mut notices = Vec::new();
            if more {
                details["resultLimitReached"] = json!(limit);
                notices.push(format!(
                    "{limit} results limit reached. Use limit={} for more, or refine pattern",
                    limit.saturating_mul(2)
                ));
            }
            Ok(rows.finish(details, notices))
        })
    }
}

async fn inside_repository(root: &Path) -> bool {
    for directory in root.ancestors() {
        if tokio::fs::symlink_metadata(directory.join(".git"))
            .await
            .is_ok()
        {
            return true;
        }
    }
    false
}
