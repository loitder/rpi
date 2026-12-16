//! Fail-closed executor for Command (stdin/stdout JSON) and HTTP webhook hooks.

use crate::{
    error::HookError,
    hooks::types::{
        CompiledHook, HookEvent, HookHandler, HookPayload, MAX_HOOK_TIMEOUT_MS,
        PermissionRequestHookOutput, PermissionRequestOutcome, PreToolUseHookOutput,
        PreToolUseOutcome,
    },
};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::de::DeserializeOwned;
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
    sync::watch,
};

/// Maximum stderr bytes retained from a failing command hook for diagnostics.
const MAX_STDERR_BYTES: usize = 16 * 1024;

/// Maximum error body bytes retained from a non-2xx HTTP webhook response.
const MAX_HTTP_ERROR_BODY_BYTES: usize = 4 * 1024;

/// Executes matching [`CompiledHook`]s in strict tier order (`Managed` first) with fail-closed semantics.
#[derive(Debug, Clone)]
pub struct HookExecutor {
    http: reqwest::Client,
}

impl Default for HookExecutor {
    fn default() -> Self {
        Self::new()
    }
}

impl HookExecutor {
    /// Creates a new [`HookExecutor`] with a shared rustls-backed HTTP client.
    #[must_use]
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self { http }
    }

    /// Executes all matching `PreToolUse` hooks in strict tier order (`Managed` first).
    ///
    /// **Fail-Closed**: ANY timeout, spawn error, non-zero exit, non-2xx HTTP status, oversized
    /// output, or invalid JSON immediately returns [`PreToolUseOutcome::Denied`].
    pub async fn run_pre_tool_use(
        &self,
        hooks: &[CompiledHook],
        payload: &HookPayload,
        cancel: Option<&watch::Receiver<bool>>,
    ) -> PreToolUseOutcome {
        let matching = select_ordered_hooks(
            hooks,
            HookEvent::PreToolUse,
            &payload.tool_name,
            &payload.tool_action,
        );

        for hook in matching {
            if is_cancelled(cancel) {
                return PreToolUseOutcome::Denied {
                    hook_id: hook.id.clone(),
                    reason: "hook execution cancelled".to_owned(),
                };
            }
            match self
                .invoke_hook::<PreToolUseHookOutput>(hook, payload, cancel)
                .await
            {
                Ok(PreToolUseHookOutput::Continue) => {}
                Ok(PreToolUseHookOutput::Deny { reason }) => {
                    return PreToolUseOutcome::Denied {
                        hook_id: hook.id.clone(),
                        reason,
                    };
                }
                Ok(PreToolUseHookOutput::ModifyInput { updated_args }) => {
                    return PreToolUseOutcome::ModifyInput {
                        hook_id: hook.id.clone(),
                        updated_args,
                    };
                }
                Err(err) => {
                    return PreToolUseOutcome::Denied {
                        hook_id: hook.id.clone(),
                        reason: format!("fail-closed on hook error: {err}"),
                    };
                }
            }
        }

        PreToolUseOutcome::Continue
    }

    /// Executes matching `PermissionRequest` hooks in strict tier order (`Managed` first).
    ///
    /// Returns the first non-`Passthrough` decision (`AllowOnce`, `AllowSession`, or `Denied`).
    /// On ANY hook fault (timeout, crash, non-2xx HTTP, oversized output, or invalid JSON),
    /// immediately returns [`PermissionRequestOutcome::ErrorPassthrough`] without letting lower-tier
    /// hooks auto-allow.
    pub async fn run_permission_request(
        &self,
        hooks: &[CompiledHook],
        payload: &HookPayload,
        cancel: Option<&watch::Receiver<bool>>,
    ) -> PermissionRequestOutcome {
        let matching = select_ordered_hooks(
            hooks,
            HookEvent::PermissionRequest,
            &payload.tool_name,
            &payload.tool_action,
        );

        for hook in matching {
            if is_cancelled(cancel) {
                return PermissionRequestOutcome::ErrorPassthrough {
                    hook_id: hook.id.clone(),
                    reason: "hook execution cancelled".to_owned(),
                };
            }
            match self
                .invoke_hook::<PermissionRequestHookOutput>(hook, payload, cancel)
                .await
            {
                Ok(PermissionRequestHookOutput::Passthrough) => {}
                Ok(PermissionRequestHookOutput::AllowOnce) => {
                    return PermissionRequestOutcome::AllowOnce {
                        hook_id: hook.id.clone(),
                    };
                }
                Ok(PermissionRequestHookOutput::AllowSession) => {
                    return PermissionRequestOutcome::AllowSession {
                        hook_id: hook.id.clone(),
                    };
                }
                Ok(PermissionRequestHookOutput::Deny { reason }) => {
                    return PermissionRequestOutcome::Denied {
                        hook_id: hook.id.clone(),
                        reason,
                    };
                }
                Err(err) => {
                    return PermissionRequestOutcome::ErrorPassthrough {
                        hook_id: hook.id.clone(),
                        reason: err.to_string(),
                    };
                }
            }
        }

        PermissionRequestOutcome::Passthrough
    }

    /// Invokes a single [`CompiledHook`] and deserializes its structured response `T`.
    pub async fn invoke_hook<T: DeserializeOwned>(
        &self,
        hook: &CompiledHook,
        payload: &HookPayload,
        cancel: Option<&watch::Receiver<bool>>,
    ) -> Result<T, HookError> {
        let body_bytes = serde_json::to_vec(payload).map_err(|err| HookError::InvalidConfig {
            hook_id: hook.id.clone(),
            message: format!("failed to serialize hook payload: {err}"),
        })?;

        let raw_output = match &hook.handler {
            HookHandler::Command {
                argv,
                timeout_ms,
                max_output_bytes,
            } => {
                run_command_hook(
                    &hook.id,
                    argv,
                    &body_bytes,
                    (*timeout_ms).min(MAX_HOOK_TIMEOUT_MS),
                    *max_output_bytes,
                    cancel,
                )
                .await?
            }
            HookHandler::Http {
                url,
                headers,
                timeout_ms,
                max_output_bytes,
            } => {
                self.run_http_hook(
                    &hook.id,
                    url,
                    headers,
                    body_bytes,
                    (*timeout_ms).min(MAX_HOOK_TIMEOUT_MS),
                    *max_output_bytes,
                    cancel,
                )
                .await?
            }
        };

        serde_json::from_slice::<T>(&raw_output).map_err(|err| HookError::InvalidResponse {
            hook_id: hook.id.clone(),
            message: format!("invalid JSON response: {err}"),
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_http_hook(
        &self,
        hook_id: &str,
        url: &str,
        headers: &std::collections::BTreeMap<String, String>,
        body_bytes: Vec<u8>,
        timeout_ms: u64,
        max_output_bytes: usize,
        cancel: Option<&watch::Receiver<bool>>,
    ) -> Result<Vec<u8>, HookError> {
        let mut header_map = HeaderMap::new();
        for (name, val) in headers {
            let header_name = HeaderName::from_bytes(name.as_bytes()).map_err(|err| {
                HookError::HttpTransport {
                    hook_id: hook_id.to_owned(),
                    message: format!("invalid header name `{name}`: {err}"),
                }
            })?;
            let header_val =
                HeaderValue::from_str(val).map_err(|err| HookError::HttpTransport {
                    hook_id: hook_id.to_owned(),
                    message: format!("invalid header value for `{name}`: {err}"),
                })?;
            header_map.insert(header_name, header_val);
        }

        let timeout = Duration::from_millis(timeout_ms);
        let request = self
            .http
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .headers(header_map)
            .timeout(timeout)
            .body(body_bytes);

        let fut = async {
            let mut resp = request.send().await.map_err(|err| {
                if err.is_timeout() {
                    HookError::Timeout {
                        hook_id: hook_id.to_owned(),
                        timeout_ms,
                    }
                } else {
                    HookError::HttpTransport {
                        hook_id: hook_id.to_owned(),
                        message: err.to_string(),
                    }
                }
            })?;

            let status = resp.status();
            if !status.is_success() {
                let mut err_buf = Vec::new();
                while let Ok(Some(chunk)) = resp.chunk().await {
                    let remaining = MAX_HTTP_ERROR_BODY_BYTES.saturating_sub(err_buf.len());
                    if remaining == 0 {
                        break;
                    }
                    err_buf.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
                }
                return Err(HookError::HttpStatus {
                    hook_id: hook_id.to_owned(),
                    status: status.as_u16(),
                    body: String::from_utf8_lossy(&err_buf).trim().to_owned(),
                });
            }

            let mut out = Vec::new();
            while let Some(chunk) = resp.chunk().await.map_err(|err| {
                if err.is_timeout() {
                    HookError::Timeout {
                        hook_id: hook_id.to_owned(),
                        timeout_ms,
                    }
                } else {
                    HookError::HttpTransport {
                        hook_id: hook_id.to_owned(),
                        message: err.to_string(),
                    }
                }
            })? {
                if out.len().saturating_add(chunk.len()) > max_output_bytes {
                    return Err(HookError::OutputTooLarge {
                        hook_id: hook_id.to_owned(),
                        limit_bytes: max_output_bytes,
                    });
                }
                out.extend_from_slice(&chunk);
            }
            Ok(out)
        };

        let mut cancel_rx = cancel.cloned();
        let timed = match cancel_rx.as_mut() {
            Some(rx) => {
                tokio::select! {
                    biased;
                    _ = wait_cancelled(rx) => {
                        return Err(HookError::HttpTransport {
                            hook_id: hook_id.to_owned(),
                            message: "cancelled".to_owned(),
                        });
                    }
                    res = tokio::time::timeout(timeout, fut) => res,
                }
            }
            None => tokio::time::timeout(timeout, fut).await,
        };

        match timed {
            Ok(inner) => inner,
            Err(_) => Err(HookError::Timeout {
                hook_id: hook_id.to_owned(),
                timeout_ms,
            }),
        }
    }
}

/// Filters `hooks` matching `(event, tool_name, action)` and orders them strictly by tier
/// (`Managed` first, then `RuntimeCli`, `ProjectLocal`, `ProjectShared`, `UserGlobal`),
/// preserving declaration order within each tier.
fn select_ordered_hooks<'a>(
    hooks: &'a [CompiledHook],
    event: HookEvent,
    tool_name: &str,
    action: &crate::ToolAction,
) -> Vec<&'a CompiledHook> {
    let mut matched: Vec<&'a CompiledHook> = hooks
        .iter()
        .filter(|h| h.matches(event, tool_name, action))
        .collect();
    matched.sort_by(|a, b| b.tier.rank().cmp(&a.tier.rank()));
    matched
}

async fn run_command_hook(
    hook_id: &str,
    argv: &[String],
    stdin_payload: &[u8],
    timeout_ms: u64,
    max_output_bytes: usize,
    cancel: Option<&watch::Receiver<bool>>,
) -> Result<Vec<u8>, HookError> {
    let Some(program) = argv.first() else {
        return Err(HookError::InvalidConfig {
            hook_id: hook_id.to_owned(),
            message: "empty command argv".to_owned(),
        });
    };

    let mut command = Command::new(program);
    command
        .args(&argv[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);

    let mut child = command.spawn().map_err(|source| HookError::Spawn {
        hook_id: hook_id.to_owned(),
        command: program.clone(),
        source,
    })?;

    let mut stdin = child.stdin.take();
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| HookError::InvalidConfig {
            hook_id: hook_id.to_owned(),
            message: "hook child stdout unavailable".to_owned(),
        })?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| HookError::InvalidConfig {
            hook_id: hook_id.to_owned(),
            message: "hook child stderr unavailable".to_owned(),
        })?;

    let timeout = Duration::from_millis(timeout_ms);
    let hook_id_owned = hook_id.to_owned();

    let run_io = async {
        let write_fut = async {
            if let Some(mut handle) = stdin.take() {
                if let Err(err) = handle.write_all(stdin_payload).await
                    && err.kind() != std::io::ErrorKind::BrokenPipe
                {
                    return Err(HookError::Io {
                        hook_id: hook_id_owned.clone(),
                        context: "writing stdin".to_owned(),
                        source: err,
                    });
                }
                let _ = handle.shutdown().await;
            }
            Ok(())
        };

        let stdout_fut = read_capped_strict(stdout, max_output_bytes, &hook_id_owned);
        let stderr_fut = read_capped_lossy(stderr, MAX_STDERR_BYTES);

        let (write_res, stdout_res, stderr_bytes) = tokio::join!(write_fut, stdout_fut, stderr_fut);
        write_res?;
        let stdout_bytes = stdout_res?;
        let status = child.wait().await.map_err(|source| HookError::Io {
            hook_id: hook_id_owned.clone(),
            context: "waiting for hook exit".to_owned(),
            source,
        })?;

        if !status.success() {
            return Err(HookError::NonZeroExit {
                hook_id: hook_id_owned.clone(),
                code: status.code(),
                stderr: String::from_utf8_lossy(&stderr_bytes).trim().to_owned(),
            });
        }

        Ok(stdout_bytes)
    };

    let mut cancel_rx = cancel.cloned();
    let outcome = match cancel_rx.as_mut() {
        Some(rx) => {
            tokio::select! {
                biased;
                _ = wait_cancelled(rx) => Err(HookError::Io {
                    hook_id: hook_id.to_owned(),
                    context: "cancelled".to_owned(),
                    source: std::io::Error::new(std::io::ErrorKind::Interrupted, "cancelled"),
                }),
                timed = tokio::time::timeout(timeout, run_io) => match timed {
                    Ok(res) => res,
                    Err(_) => Err(HookError::Timeout {
                        hook_id: hook_id.to_owned(),
                        timeout_ms,
                    }),
                }
            }
        }
        None => match tokio::time::timeout(timeout, run_io).await {
            Ok(res) => res,
            Err(_) => Err(HookError::Timeout {
                hook_id: hook_id.to_owned(),
                timeout_ms,
            }),
        },
    };

    if outcome.is_err() {
        kill_process_group(&mut child).await;
    }

    outcome
}

async fn kill_process_group(child: &mut Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        let _ = Command::new("/bin/kill")
            .args(["-KILL", "--", &format!("-{pid}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }
    let _ = child.start_kill();
    let _ = child.wait().await;
}

async fn read_capped_strict<R: AsyncRead + Unpin>(
    mut reader: R,
    limit: usize,
    hook_id: &str,
) -> Result<Vec<u8>, HookError> {
    let mut out = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = reader
            .read(&mut chunk)
            .await
            .map_err(|source| HookError::Io {
                hook_id: hook_id.to_owned(),
                context: "reading stdout".to_owned(),
                source,
            })?;
        if n == 0 {
            break;
        }
        if out.len().saturating_add(n) > limit {
            return Err(HookError::OutputTooLarge {
                hook_id: hook_id.to_owned(),
                limit_bytes: limit,
            });
        }
        out.extend_from_slice(&chunk[..n]);
    }
    Ok(out)
}

async fn read_capped_lossy<R: AsyncRead + Unpin>(mut reader: R, limit: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut chunk = [0u8; 2048];
    while let Ok(n) = reader.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        let remaining = limit.saturating_sub(out.len());
        if remaining > 0 {
            out.extend_from_slice(&chunk[..n.min(remaining)]);
        }
    }
    out
}

fn is_cancelled(rx: Option<&watch::Receiver<bool>>) -> bool {
    rx.is_some_and(|r| *r.borrow())
}

async fn wait_cancelled(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
    std::future::pending::<()>().await;
}
