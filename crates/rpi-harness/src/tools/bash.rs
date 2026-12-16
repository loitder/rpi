use super::{CapturedOutput, OutputCapture};
use crate::error::tool_failure;
use rpi_agent::{
    AgentToolResult, BoxFuture, CancellationToken, Tool, ToolContext, ToolError, ToolExecutionMode,
    ToolUpdateSink,
};
use rpi_policy::{SandboxMode, SandboxProfile, SandboxRuntime, ShellExecSpec};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use std::{
    num::NonZeroU64,
    path::PathBuf,
    process::{ExitStatus, Stdio},
    sync::Arc,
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
    sandbox: Option<(SandboxProfile, Arc<dyn SandboxRuntime>)>,
}
impl BashTool {
    /// Sets cwd, combined stdout/stderr preview bytes and maximum command time.
    /// cwd does not sandbox commands; each output stream receives half the budget.
    pub fn new(cwd: PathBuf, max_output_bytes: usize, timeout: Duration) -> Self {
        Self {
            cwd,
            max_output_bytes,
            timeout,
            sandbox: None,
        }
    }

    /// Creates a [`BashTool`] executing commands through an OS [`SandboxRuntime`] under `profile`.
    pub fn with_sandbox(
        cwd: PathBuf,
        max_output_bytes: usize,
        timeout: Duration,
        profile: SandboxProfile,
        runtime: Arc<dyn SandboxRuntime>,
    ) -> Self {
        Self {
            cwd,
            max_output_bytes,
            timeout,
            sandbox: Some((profile, runtime)),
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

            if let Some((profile, runtime)) = &self.sandbox
                && profile.mode != SandboxMode::Unrestricted
            {
                return self
                    .execute_sandboxed(
                        command,
                        timeout,
                        profile,
                        runtime,
                        &cx.cancellation,
                        Some(&cx.on_update),
                    )
                    .await;
            }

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

impl BashTool {
    async fn execute_sandboxed(
        &self,
        command: &str,
        timeout: Duration,
        profile: &SandboxProfile,
        runtime: &Arc<dyn SandboxRuntime>,
        cancellation: &CancellationToken,
        on_update: Option<&ToolUpdateSink>,
    ) -> Result<AgentToolResult, ToolError> {
        let spec = ShellExecSpec::new(command, &self.cwd)
            .with_timeout(timeout)
            .with_max_output_bytes(self.max_output_bytes);

        let exec_outcome = tokio::select! {
            res = runtime.execute(&spec, profile) => Some(res),
            _ = cancellation.cancelled() => None,
        };

        let Some(exec_res) = exec_outcome else {
            return Ok(AgentToolResult {
                content: "bash cancelled; exit code: None\nstdout:\n\nstderr:\n".to_owned(),
                details: Some(json!({
                    "exit_code": null,
                    "cancelled": true,
                    "timed_out": false,
                    "stdout_bytes": 0,
                    "stderr_bytes": 0,
                    "stdout_artifact": null,
                    "stderr_artifact": null,
                    "sandbox_violation": null,
                })),
                is_error: true,
                terminate: false,
            });
        };

        let output = exec_res.map_err(|err| ToolError::new(format!("sandboxed bash: {err}")))?;
        let per_stream_limit = self.max_output_bytes / 2;

        let mut stdout_cap = OutputCapture::new(per_stream_limit);
        if !output.stdout.is_empty() {
            stdout_cap.push(&output.stdout).await?;
            if let Some(sink) = on_update {
                let _ = sink
                    .send(json!({
                        "stream": "stdout",
                        "text": String::from_utf8_lossy(&output.stdout),
                    }))
                    .await;
            }
        }
        let stdout = stdout_cap.finish().await?;

        let mut stderr_cap = OutputCapture::new(per_stream_limit);
        if !output.stderr.is_empty() {
            stderr_cap.push(&output.stderr).await?;
            if let Some(sink) = on_update {
                let _ = sink
                    .send(json!({
                        "stream": "stderr",
                        "text": String::from_utf8_lossy(&output.stderr),
                    }))
                    .await;
            }
        }
        let stderr = stderr_cap.finish().await?;

        let state = if output.cancelled {
            "cancelled"
        } else if output.timed_out {
            "timed out"
        } else {
            "exited"
        };
        let exit_code_opt = if output.cancelled || output.timed_out {
            None
        } else {
            Some(output.exit_code)
        };

        Ok(AgentToolResult {
            content: format!(
                "bash {state}; exit code: {:?}\nstdout:\n{}\nstderr:\n{}",
                exit_code_opt,
                stdout.display(),
                stderr.display()
            ),
            details: Some(json!({
                "exit_code": exit_code_opt,
                "cancelled": output.cancelled,
                "timed_out": output.timed_out,
                "stdout_bytes": stdout.bytes(),
                "stderr_bytes": stderr.bytes(),
                "stdout_artifact": stdout.artifact(),
                "stderr_artifact": stderr.artifact(),
                "sandbox_violation": output.violation,
            })),
            is_error: output.cancelled || output.timed_out || output.exit_code != 0,
            terminate: false,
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

#[cfg(test)]
mod tests {
    use super::*;
    use rpi_agent::CancellationToken;
    use rpi_policy::{
        SandboxAvailability, SandboxCapability, SandboxError, SandboxExecOutput, SandboxFuture,
        SandboxProfileBuilder, SandboxViolation,
    };

    #[derive(Debug)]
    struct ViolationStubRuntime;

    impl SandboxRuntime for ViolationStubRuntime {
        fn probe_capabilities(&self) -> SandboxAvailability {
            SandboxAvailability::Full {
                backend: "stub".to_owned(),
                notes: vec![],
            }
        }

        fn execute<'a>(
            &'a self,
            _cmd: &'a ShellExecSpec,
            _profile: &'a SandboxProfile,
        ) -> SandboxFuture<'a, Result<SandboxExecOutput, SandboxError>> {
            Box::pin(async move {
                Ok(SandboxExecOutput {
                    exit_code: 7,
                    stdout: Vec::new(),
                    stderr: b"curl: (7) Network is unreachable\n".to_vec(),
                    timed_out: false,
                    cancelled: false,
                    violation: Some(SandboxViolation {
                        capability: SandboxCapability::NetworkAccess,
                        reason: "outbound network blocked".to_owned(),
                        raw_evidence: "Network is unreachable".to_owned(),
                    }),
                })
            })
        }
    }

    #[tokio::test]
    async fn bash_tool_with_sandbox_surfaces_sandbox_violation_in_details() {
        let dir = tempfile::tempdir().unwrap();
        let profile = SandboxProfileBuilder::new(SandboxMode::default(), dir.path()).build();
        let runtime: Arc<dyn SandboxRuntime> = Arc::new(ViolationStubRuntime);
        let tool = BashTool::with_sandbox(
            dir.path().to_path_buf(),
            16 * 1024,
            Duration::from_secs(10),
            profile.clone(),
            Arc::clone(&runtime),
        );
        let cancel = CancellationToken::new();
        let result = tool
            .execute_sandboxed(
                "curl https://example.com",
                Duration::from_secs(10),
                &profile,
                &runtime,
                &cancel,
                None,
            )
            .await
            .unwrap();
        assert!(result.is_error);
        let details = result.details.expect("must return details");
        assert_eq!(details["exit_code"], 7);
        assert_eq!(
            details["sandbox_violation"]["capability"]["kind"],
            "network_access"
        );
    }
}
