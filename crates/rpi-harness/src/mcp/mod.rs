//! Local MCP stdio tool transport. Connections serialize requests and terminate
//! the server after an in-flight request is cancelled or times out, without replay.
mod error;
#[cfg(test)]
mod tests;

use crate::Extension;
pub use error::McpError;
pub use rpi_agent::CancellationToken;
use rpi_agent::{AgentToolResult, DynamicTool, ToolContext, ToolError, ToolExecutionMode};
use rpi_ai::{Tool, ToolCall};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf, process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::Mutex,
};

const MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;
/// Limits discovery even when a server returns only empty pages with fresh cursors.
const MAX_TOOL_PAGES: usize = 128;
const MAX_TOOLS: usize = 4096;

/// Configuration for an explicitly launched local MCP server.
/// Debug output omits argument and environment values, which may contain credentials.
#[derive(Clone)]
pub struct McpServerOptions {
    /// Identifier used as the prefix of registered tool names.
    pub name: String,
    /// Executable, resolved by the host's PATH when relative.
    pub command: String,
    /// Arguments passed directly to the executable without a shell.
    pub args: Vec<String>,
    /// Optional server cwd; the host's cwd is used when absent.
    pub cwd: Option<PathBuf>,
    /// Additional or overridden environment variables.
    pub env: BTreeMap<String, String>,
    /// Per-request deadline, including initialization and tool listing.
    pub timeout: Duration,
}

impl std::fmt::Debug for McpServerOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpServerOptions")
            .field("name", &self.name)
            .field("command", &self.command)
            .field("args_count", &self.args.len())
            .field("cwd", &self.cwd)
            .field("env_keys", &self.env.keys().collect::<Vec<_>>())
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl McpServerOptions {
    /// Configures a server with a 60-second request deadline.
    pub fn new(name: impl Into<String>, command: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            command: command.into(),
            args: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
            timeout: Duration::from_secs(60),
        }
    }
}

/// Shared connection. Retained tool registrations keep the server alive.
///
/// Explicitly await [`Self::close`] to stop descendants and reap the server.
/// Dropping the last connection only provides Tokio's direct-child kill-on-drop.
#[derive(Debug, Clone)]
pub struct McpConnection {
    inner: Arc<Mutex<Transport>>,
    closing: CancellationToken,
    timeout: Duration,
    name: String,
    identity: String,
}

#[derive(Debug)]
struct Transport {
    child: Child,
    process_group: u32,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
    closed: bool,
}

impl McpConnection {
    /// Initializes a newline-delimited JSON-RPC MCP stdio connection.
    ///
    /// No sampling, roots, elicitation, or server-initiated execution is advertised.
    /// Server stderr inherits the host's stderr and cannot fill an unread pipe.
    ///
    /// # Errors
    /// Fails for an invalid name, spawn failure, timeout, cancellation, or protocol error.
    pub async fn connect(
        config: McpServerOptions,
        cancellation: CancellationToken,
    ) -> Result<Self, McpError> {
        if config.name.is_empty()
            || !config
                .name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
            || config.timeout.is_zero()
        {
            return Err(McpError::Protocol("name must contain letters, digits, underscores or hyphens; timeout must be positive".into()));
        }
        if cancellation.is_cancelled() {
            return Err(McpError::Cancelled);
        }
        let mut command = Command::new(&config.command);
        command
            .args(&config.args)
            .envs(&config.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        if let Some(cwd) = &config.cwd {
            command.current_dir(cwd);
        }
        let mut child = command.spawn()?;
        let process_group = child
            .id()
            .ok_or_else(|| McpError::Protocol("server process identifier unavailable".into()))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| McpError::Protocol("server stdin unavailable".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| McpError::Protocol("server stdout unavailable".into()))?;
        let connection = Self {
            inner: Arc::new(Mutex::new(Transport {
                child,
                process_group,
                stdin,
                stdout: BufReader::new(stdout),
                next_id: 0,
                closed: false,
            })),
            closing: CancellationToken::new(),
            timeout: config.timeout,
            name: config.name,
            identity: format!(
                "mcp_{}",
                rpi_session::fresh_event_id()
                    .as_str()
                    .trim_start_matches("evt_")
            ),
        };
        let initialized = match connection.request("initialize", json!({"protocolVersion":"2024-11-05", "capabilities":{}, "clientInfo":{"name":"rpi","version":env!("CARGO_PKG_VERSION")}}), cancellation.clone()).await {
            Ok(initialized) => initialized,
            Err(error) => { connection.close().await?; return Err(error); }
        };
        if initialized["protocolVersion"].as_str() != Some("2024-11-05") {
            connection.close().await?;
            return Err(McpError::Protocol(
                "unsupported MCP protocol version".into(),
            ));
        }
        connection.notify_initialized(cancellation).await?;
        Ok(connection)
    }

    async fn notify_initialized(&self, cancellation: CancellationToken) -> Result<(), McpError> {
        let mut transport = self.inner.lock().await;
        if transport.closed {
            return Err(McpError::Closed);
        }
        let notification = json!({"jsonrpc":"2.0", "method":"notifications/initialized"});
        let sent = tokio::select! {
            biased;
            _ = cancellation.cancelled() => Err(McpError::Cancelled),
            _ = self.closing.cancelled() => Err(McpError::Closed),
            result = tokio::time::timeout(self.timeout, transport.send(notification)) => result.unwrap_or(Err(McpError::Timeout)),
        };
        if sent.is_err() {
            transport.stop().await?;
        }
        sent
    }

    /// Lists tools (including pagination) and creates a compiled harness extension.
    /// Tool names are prefixed with `<server>_` and validated when the session is created.
    ///
    /// # Errors
    /// Fails for malformed declarations, pagination loops, or transport errors.
    pub async fn extension(&self, cancellation: CancellationToken) -> Result<Extension, McpError> {
        let mut extension = Extension::new(format!("mcp:{}", self.name));
        let mut cursor = None;
        let mut seen = std::collections::BTreeSet::new();
        let mut pages = 0;
        loop {
            if pages >= MAX_TOOL_PAGES {
                return Err(McpError::Protocol("too many tools/list pages".into()));
            }
            pages += 1;
            let params = cursor
                .as_ref()
                .map_or_else(|| json!({}), |cursor| json!({"cursor":cursor}));
            let result = self
                .request("tools/list", params, cancellation.clone())
                .await?;
            let tools = result["tools"]
                .as_array()
                .ok_or_else(|| McpError::Protocol("tools/list has no tools array".into()))?;
            for tool in tools {
                let remote_name = tool["name"]
                    .as_str()
                    .ok_or_else(|| McpError::Protocol("tool has no name".into()))?
                    .to_owned();
                let name = format!("{}_{}", self.name, remote_name);
                if name.len() > 64
                    || !name
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
                    || !seen.insert(format!("tool:{name}"))
                {
                    return Err(McpError::Protocol(format!(
                        "invalid or duplicate MCP tool name: {name}"
                    )));
                }
                let parameters = tool
                    .get("inputSchema")
                    .filter(|schema| schema.is_object())
                    .ok_or_else(|| McpError::Protocol(format!("missing inputSchema: {name}")))?
                    .clone();
                let declaration = Tool {
                    name,
                    description: tool["description"]
                        .as_str()
                        .unwrap_or("MCP server tool")
                        .to_owned(),
                    parameters,
                };
                let annotations = parse_mcp_annotations(tool);
                let connection = self.clone();
                let origin = rpi_protocol::ToolOrigin::Mcp {
                    server: self.name.clone(),
                    tool: remote_name.clone(),
                    connection: self.identity.clone(),
                };
                extension.add_dynamic_tool(
                    DynamicTool::new(declaration, move |call, context| {
                        let connection = connection.clone();
                        let remote_name = remote_name.clone();
                        Box::pin(async move {
                            execute_tool(connection, remote_name, call, context).await
                        })
                    })
                    .with_execution_mode(ToolExecutionMode::Sequential),
                );
                let registered = extension.tools.last().expect("registered MCP tool").clone();
                extension.origins.push((registered.clone(), origin));
                extension.mcp_annotations.push((registered, annotations));
                if extension.tools.len() > MAX_TOOLS {
                    return Err(McpError::Protocol("too many MCP tools".into()));
                }
            }
            cursor = match result.get("nextCursor") {
                None | Some(Value::Null) => break,
                Some(Value::String(cursor))
                    if !cursor.is_empty() && seen.insert(format!("cursor:{cursor}")) =>
                {
                    Some(cursor.clone())
                }
                _ => {
                    return Err(McpError::Protocol(
                        "invalid or repeated tools/list cursor".into(),
                    ));
                }
            };
        }
        Ok(extension)
    }

    /// Stops the server's Unix process group and reaps its direct child.
    ///
    /// Registered tools fail after closing. On other platforms, stops the direct
    /// server child. Already closed connections return successfully.
    ///
    /// # Errors
    /// Returns an error if starting group cleanup or reaping the server fails.
    pub async fn close(&self) -> Result<(), McpError> {
        self.closing.cancel();
        let mut transport = self.inner.lock().await;
        transport.stop().await
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        cancellation: CancellationToken,
    ) -> Result<Value, McpError> {
        let deadline = tokio::time::Instant::now() + self.timeout;
        let mut transport = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(McpError::Cancelled),
            _ = self.closing.cancelled() => return Err(McpError::Closed),
            result = tokio::time::timeout_at(deadline, self.inner.lock()) => result.map_err(|_| McpError::Timeout)?,
        };
        if transport.closed {
            return Err(McpError::Closed);
        }
        let result = tokio::select! {
            biased;
            _ = cancellation.cancelled() => Err(McpError::Cancelled),
            _ = self.closing.cancelled() => Err(McpError::Closed),
            result = tokio::time::timeout_at(deadline, transport.request(method, params)) => result.unwrap_or(Err(McpError::Timeout)),
        };
        if result.is_err() {
            transport.stop().await?;
        }
        result
    }
}

impl Transport {
    async fn stop(&mut self) -> Result<(), McpError> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        #[cfg(unix)]
        let group_cleanup = Command::new("/bin/kill")
            .args(["-KILL", "--", &format!("-{}", self.process_group)])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
        #[cfg(not(unix))]
        let _ = self.process_group;
        // Always reap the direct child even if launching group cleanup failed.
        let _ = self.child.start_kill();
        let reaped = self.child.wait().await;
        #[cfg(unix)]
        group_cleanup?;
        reaped?;
        Ok(())
    }

    async fn send(&mut self, value: Value) -> Result<(), McpError> {
        let mut bytes = serde_json::to_vec(&value)?;
        if bytes.len() > MAX_MESSAGE_BYTES {
            return Err(McpError::Protocol("outgoing message exceeds 8 MiB".into()));
        }
        bytes.push(b'\n');
        self.stdin.write_all(&bytes).await?;
        self.stdin.flush().await?;
        Ok(())
    }

    async fn receive(&mut self) -> Result<Value, McpError> {
        let mut bytes = Vec::new();
        loop {
            let available = self.stdout.fill_buf().await?;
            if available.is_empty() {
                return Err(McpError::Protocol("server closed stdout".into()));
            }
            let count = available
                .iter()
                .position(|byte| *byte == b'\n')
                .map_or(available.len(), |index| index + 1);
            let complete = available[count - 1] == b'\n';
            if bytes.len() + count > MAX_MESSAGE_BYTES {
                return Err(McpError::Protocol("incoming message exceeds 8 MiB".into()));
            }
            bytes.extend_from_slice(&available[..count]);
            self.stdout.consume(count);
            if complete {
                return Ok(serde_json::from_slice(&bytes)?);
            }
        }
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value, McpError> {
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or_else(|| McpError::Protocol("request identifiers exhausted".into()))?;
        let id = self.next_id;
        self.send(json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}))
            .await?;
        loop {
            let message = self.receive().await?;
            if message["jsonrpc"] != "2.0" {
                return Err(McpError::Protocol("invalid JSON-RPC version".into()));
            }
            if let Some(method) = message.get("method").and_then(Value::as_str) {
                if let Some(server_id) = message.get("id") {
                    let response = if method == "ping" {
                        json!({"jsonrpc":"2.0", "id":server_id, "result":{}})
                    } else {
                        json!({"jsonrpc":"2.0", "id":server_id, "error":{"code":-32601,"message":"client capability not supported"}})
                    };
                    self.send(response).await?;
                }
                continue;
            }
            if message["id"].as_u64() != Some(id) {
                return Err(McpError::Protocol("unexpected response identifier".into()));
            }
            if let Some(error) = message.get("error") {
                return Err(McpError::Protocol(error.to_string()));
            }
            return message
                .get("result")
                .cloned()
                .ok_or_else(|| McpError::Protocol("response has no result".into()));
        }
    }
}

/// Parses advisory MCP tool annotations from a `tools/list` entry using strict conservative
/// defaults (`read_only_hint = false`, `destructive_hint = true`, `idempotent_hint = false`,
/// `open_world_hint = true`) whenever the `annotations` object or any individual field is omitted.
#[must_use]
pub fn parse_mcp_annotations(tool: &Value) -> rpi_policy::McpAnnotations {
    let mut parsed = rpi_policy::McpAnnotations::default();
    let Some(ann) = tool.get("annotations").and_then(Value::as_object) else {
        return parsed;
    };
    if let Some(value) = ann
        .get("readOnlyHint")
        .or_else(|| ann.get("read_only_hint"))
        .and_then(Value::as_bool)
    {
        parsed.read_only_hint = value;
    }
    if let Some(value) = ann
        .get("destructiveHint")
        .or_else(|| ann.get("destructive_hint"))
        .and_then(Value::as_bool)
    {
        parsed.destructive_hint = value;
    }
    if let Some(value) = ann
        .get("idempotentHint")
        .or_else(|| ann.get("idempotent_hint"))
        .and_then(Value::as_bool)
    {
        parsed.idempotent_hint = value;
    }
    if let Some(value) = ann
        .get("openWorldHint")
        .or_else(|| ann.get("open_world_hint"))
        .and_then(Value::as_bool)
    {
        parsed.open_world_hint = value;
    }
    parsed
}

async fn execute_tool(
    connection: McpConnection,
    remote_name: String,
    call: ToolCall,
    context: ToolContext,
) -> Result<AgentToolResult, ToolError> {
    let result = connection
        .request(
            "tools/call",
            json!({"name":remote_name,"arguments":call.arguments}),
            context.cancellation,
        )
        .await
        .map_err(|error| ToolError::new(error.to_string()).with_source(error))?;
    let content = result["content"]
        .as_array()
        .ok_or_else(|| ToolError::new("MCP tool result has no content array"))?;
    let text = content
        .iter()
        .map(|block| {
            block
                .get("text")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| block.to_string())
        })
        .collect::<Vec<_>>()
        .join("\n");
    Ok(AgentToolResult {
        content: text,
        is_error: result["isError"].as_bool().unwrap_or(false),
        details: Some(result),
        ..AgentToolResult::default()
    })
}
