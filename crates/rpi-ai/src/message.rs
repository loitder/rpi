//! Serializable complete messages and separate, non-replayable generation drafts.
use crate::{model::ApiKind, usage::Usage};
use serde::{Deserialize, Serialize};
/// A complete, replayable history entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role", content = "message", rename_all = "snake_case")]
pub enum Message {
    /// User input.
    User(UserMessage),
    /// Successfully completed model response.
    Assistant(AssistantMessage),
    /// Application-produced tool output.
    ToolResult(ToolResultMessage),
}
/// User input, in display order.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UserMessage {
    /// Ordered text and images.
    pub content: Vec<UserContent>,
}
/// A user input block.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum UserContent {
    /// Visible text.
    Text(String),
    /// Inline base64 image; never fetched or resized by the SDK.
    Image {
        /// Image media type.
        mime_type: String,
        /// Base64 image bytes.
        data: String,
    },
}
/// Provenance used to decide whether protocol metadata may be replayed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageOrigin {
    /// Configured provider.
    pub provider: String,
    /// Source wire protocol.
    pub api: ApiKind,
    /// Source model.
    pub model: String,
    /// Normalized API prefix without credentials.
    pub endpoint: String,
}
/// Opaque protocol-tagged replay information; not display text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum ReplayMetadata {
    /// Anthropic signature for a thinking block.
    AnthropicSignature(String),
    /// Anthropic encrypted/redacted thinking data.
    AnthropicRedacted(String),
}
/// A visible thinking block with optional same-origin replay information.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThinkingContent {
    /// Provider-supplied visible thinking.
    pub text: String,
    /// Opaque protocol data.
    pub replay: Option<ReplayMetadata>,
}
/// A complete invocation; only validated JSON objects are represented here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    /// Invocation identity.
    pub id: String,
    /// Declared tool name.
    pub name: String,
    /// Parsed JSON object (business schema validation belongs to the application).
    pub arguments: serde_json::Map<String, serde_json::Value>,
}
/// A successfully closed response block.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum AssistantContent {
    /// Visible response text.
    Text(String),
    /// Visible thinking and replay signature.
    Thinking(ThinkingContent),
    /// Opaque thinking data.
    RedactedThinking(ReplayMetadata),
    /// Complete tool invocation.
    ToolCall(ToolCall),
}
/// Successful server termination; generation failures are separate errors.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    /// Natural completion.
    Stop,
    /// Output limit reached.
    Length,
    /// Model requests application tool execution.
    ToolUse,
    /// Server content filtering.
    ContentFilter,
    /// Another explicitly supplied server reason.
    Other(String),
}
/// One complete successful model response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssistantMessage {
    /// Source identity.
    pub origin: MessageOrigin,
    /// Blocks in order of first appearance.
    pub content: Vec<AssistantContent>,
    /// Last known usage snapshot.
    pub usage: Usage,
    /// Server-provided termination reason.
    pub stop_reason: StopReason,
}
impl AssistantMessage {
    /// Concatenates visible text blocks, excluding thinking and tools.
    pub fn text(&self) -> String {
        self.content
            .iter()
            .filter_map(|b| match b {
                AssistantContent::Text(t) => Some(t.as_str()),
                _ => None,
            })
            .collect()
    }
}
/// Application output corresponding to exactly one earlier invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolResultMessage {
    /// Invocation ID.
    pub tool_call_id: String,
    /// Text output.
    pub content: String,
    /// Whether tool execution failed; independent of model generation errors.
    pub is_error: bool,
}
/// An unfinished block, intentionally distinct from replayable content.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DraftContent {
    /// Incomplete text.
    Text {
        /// Received text.
        text: String,
    },
    /// Incomplete visible thinking.
    Thinking {
        /// Received thinking.
        text: String,
    },
    /// Redacted thinking awaiting metadata.
    RedactedThinking,
    /// Raw fragments, never executable.
    ToolCall {
        /// Received ID fragments.
        id: String,
        /// Received name fragments.
        name: String,
        /// Unparsed JSON fragments.
        arguments: String,
    },
}
/// State of a single indexed block in a partial response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PartialBlockContent {
    /// Block is still open.
    Open(DraftContent),
    /// Block closed successfully.
    Closed(AssistantContent),
}
/// An indexed draft or complete block.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PartialBlock {
    /// Original global content index.
    pub index: usize,
    /// Completion state and received content.
    pub content: PartialBlockContent,
}
/// Diagnostic/recovery snapshot; cannot be inserted into a request history.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PartialAssistantMessage {
    /// Expected source even if connection failed.
    pub origin: MessageOrigin,
    /// Accepted blocks and unfinished fragments.
    pub blocks: Vec<PartialBlock>,
    /// Last accepted usage snapshot.
    pub usage: Usage,
}
