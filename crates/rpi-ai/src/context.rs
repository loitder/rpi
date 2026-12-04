//! One call's complete model input; the client stores no conversation history.
use crate::message::Message;
use serde::{Deserialize, Serialize};
/// A tool declaration. The application performs execution and argument schema validation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tool {
    /// Protocol-valid unique name.
    pub name: String,
    /// Model-facing description.
    pub description: String,
    /// JSON Schema object.
    pub parameters: serde_json::Value,
}
/// Complete request input.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Context {
    /// Single top-level instruction.
    pub system_prompt: Option<String>,
    /// Complete history with a result for each tool invocation.
    pub messages: Vec<Message>,
    /// Tools available for this call.
    pub tools: Vec<Tool>,
}
