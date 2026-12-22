//! Trusted tool registration provenance and model-facing tool declarations.

use serde::{Deserialize, Serialize};

/// Trusted tool registration provenance, independent of model-facing tool names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ToolOrigin {
    /// Built-in harness tool.
    Builtin,
    /// Compiled extension tool.
    #[serde(rename_all = "camelCase")]
    Extension {
        /// Registered extension name.
        name: String,
    },
    /// Remote Model Context Protocol (MCP) tool bound to one live connection.
    #[serde(rename_all = "camelCase")]
    Mcp {
        /// Configured MCP server name.
        server: String,
        /// Original remote tool name.
        tool: String,
        /// Connection identity; never reused across reconnects.
        connection: String,
    },
    /// Dynamically registered tool introduced at runtime.
    Dynamic,
}

/// Declaration of one tool registered in a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ToolDeclaration {
    /// Model-facing tool name.
    pub name: String,
    /// Trusted registration provenance.
    pub origin: ToolOrigin,
    /// Tool description shown to the model.
    pub description: String,
    /// Optional JSON Schema describing tool input parameters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameters: Option<serde_json::Value>,
}
