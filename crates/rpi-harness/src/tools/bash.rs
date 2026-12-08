use super::{CapturedOutput, OutputCapture};
use crate::error::tool_failure;
use rpi_agent::{
    AgentToolResult, BoxFuture, Tool, ToolContext, ToolError, ToolExecutionMode, ToolUpdateSink,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use std::{
    num::NonZeroU64,
    path::PathBuf,
    process::{ExitStatus, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};

/// Arguments for a shell command bounded by the tool's configured deadline.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BashParams {
    /// Nonempty bash script evaluated with the host environment.
    #[schemars(length(min = 1))]
    pub command: String,
    /// Optional shorter timeout; cannot increase the configured deadline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "NonZeroU64")]
    pub timeout_seconds: Option<NonZeroU64>,
}

/// Executes local bash commands, awaiting process-group and pipe cleanup.
#[derive(Debug, Clone)]
pub struct BashTool {
    cwd: PathBuf,
    max_output_bytes: usize,
    timeout: Duration,
}
impl BashTool {
    /// Sets cwd, combined stdout/stderr preview bytes and maximum command time.
    /// cwd does not sandbox commands; each output stream receives half the budget.
    pub fn new(cwd: PathBuf, max_output_bytes: usize, timeout: Duration) -> Self {
        Self {
            cwd,
            max_output_bytes,
            timeout,
        }
    }
}
impl Tool for BashTool {
    type Params = BashParams;
    fn name(&self) -> &str {
        "bash"
    }
    fn description(&self) -> &str {
        "Run bash in session cwd with inherited environment. Returns stdout, stderr, exit code, timeout/cancellation, and full output artifacts when truncated. timeout_seconds can shorten the session limit."
    }
    fn execution_mode(&self) -> Option<ToolExecutionMode> {
        Some(ToolExecutionMode::Sequential)
    }
    fn execute(
        &self,
        params: BashParams,
        cx: ToolContext,
    ) -> BoxFuture<'_, Result<AgentToolResult, ToolError>> {
        Box::pin(async move {
            if params.command.is_empty() {
                return Err(ToolError::new("command must not be empty"));
            }
            let command = &params.command;
            let timeout = params
                .timeout_seconds
                .map(|v| Duration::from_secs(v.get()))
                .unwrap_or(self.timeout)
                .min(self.timeout);
            let mut process = Command::new("bash");
            process
                .args(["--noprofile", "--norc", "-c", command])
                .current_dir(&self.cwd)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            #[cfg(unix)]
            process.process_group(0);
            let mut child = process.spawn().map_err(|e| tool_failure("spawn bash", e))?;
            let pid = child
                .id()
                .ok_or_else(|| ToolError::new("bash has no process id"))?;
            let stdout = child
                .stdout
                .take()
                .ok_or_else(|| ToolError::new("missing stdout pipe"))?;
            let stderr = child
                .stderr
                .take()
                .ok_or_else(|| ToolError::new("missing stderr pipe"))?;
            let mut cancelled = false;
            let mut timed_out = false;
            // Poll drains and wait together without spawning tasks that could outlive the run.
            let (status, stdout, stderr) = {
                let execution = async {
                    tokio::join!(
                        async {
                            let status = child
                                .wait()
                                .await
                                .map_err(|e| tool_failure("wait for bash", e));
                            // Stop background descendants as soon as the shell exits,
                            // including children that still hold inherited output pipes.
                            kill_pid(pid).await?;
                            status
                        },
                        capture(
                            stdout,
                            self.max_output_bytes / 2,
                            "stdout",
                            cx.on_update.clone()
                        ),
                        capture(
                            stderr,
                            self.max_output_bytes / 2,
                            "stderr",
                            cx.on_update.clone()
                        ),
                    )
                };
                tokio::pin!(execution);
                tokio::select! {
                    result = &mut execution => result,
                    _ = cx.cancellation.cancelled() => {
                        cancelled = true;
                        // Borrow of child belongs to execution, so kill by group identity here.
                        kill_pid(pid).await?;
                        execution.await
                    }
                    _ = tokio::time::sleep(timeout) => {
                        timed_out = true;
                        kill_pid(pid).await?;
                        execution.await
                    }
                }
            };
            let status: ExitStatus = status?;
            let stdout = stdout?;
            let stderr = stderr?;
            let state = if cancelled {
                "cancelled"
            } else if timed_out {
                "timed out"
            } else {
                "exited"
            };
            Ok(AgentToolResult {
                content: format!(
                    "bash {state}; exit code: {:?}\nstdout:\n{}\nstderr:\n{}",
                    status.code(),
                    stdout.display(),
                    stderr.display()
                ),
                details: Some(json!({
                    "exit_code": status.code(),
                    "cancelled": cancelled,
                    "timed_out": timed_out,
                    "stdout_bytes": stdout.bytes(),
                    "stderr_bytes": stderr.bytes(),
                    "stdout_artifact": stdout.artifact(),
                    "stderr_artifact": stderr.artifact(),
                })),
                is_error: cancelled || timed_out || !status.success(),
                terminate: false,
            })
        })
    }
}

async fn capture(
    mut reader: impl AsyncRead + Unpin,
    limit: usize,
    stream: &str,
    updates: ToolUpdateSink,
) -> Result<CapturedOutput, ToolError> {
    let mut output = OutputCapture::new(limit);
    let mut buffer = [0; 8192];
    loop {
        let count = reader
            .read(&mut buffer)
            .await
            .map_err(|e| tool_failure("read command output", e))?;
        if count == 0 {
            break;
        }
        output.push(&buffer[..count]).await?;
        // Display delivery is best-effort and never controls process cleanup.
        let _ = updates
            .send(json!({"stream":stream,"text":String::from_utf8_lossy(&buffer[..count])}))
            .await;
    }
    output.finish().await
}

async fn kill_pid(pid: u32) -> Result<(), ToolError> {
    #[cfg(unix)]
    {
        Command::new("/bin/kill")
            .args(["-KILL", "--", &format!("-{pid}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .map_err(|e| tool_failure("kill command process group", e))?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        Err(ToolError::new(
            "bash cancellation requires Unix process groups",
        ))
    }
}
