/// MCP transport, protocol, initialization, or server failure.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum McpError {
    /// Process or pipe operation failed.
    #[error("MCP transport failed: {0}")]
    Io(#[from] std::io::Error),
    /// Received an invalid JSON message.
    #[error("invalid MCP JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// Server violated the supported protocol or returned an error.
    #[error("MCP protocol error: {0}")]
    Protocol(String),
    /// Client deadline expired, possibly while waiting for another request's lock.
    #[error("MCP request timed out")]
    Timeout,
    /// Operation cancelled, possibly before acquiring the transport lock.
    #[error("MCP request cancelled")]
    Cancelled,
    /// Previously failed or explicitly closed transport.
    #[error("MCP server is closed")]
    Closed,
}
