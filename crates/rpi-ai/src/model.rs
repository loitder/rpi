//! Explicit protocol, model identity, capabilities, and compatibility settings.
use crate::provider::Compatibility;
use serde::{Deserialize, Serialize};

/// A supported wire protocol; independent of the provider's name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ApiKind {
    /// OpenAI Chat Completions.
    #[serde(rename = "openai-chat")]
    OpenAiChat,
    /// Anthropic Messages.
    AnthropicMessages,
}
/// Registry identity, unique within a client.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ModelKey {
    /// Configured provider identifier.
    pub provider: String,
    /// Remote model identifier.
    pub id: String,
}
/// Capabilities explicitly declared by the application.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ModelCapabilities {
    /// Accept user images.
    pub image_input: bool,
    /// Accept reasoning controls (subject to adapter support).
    pub reasoning: bool,
    /// Accept tool declarations and histories.
    pub tool_calling: bool,
}
/// A model's declarative configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Model {
    /// Provider and remote identifier.
    pub key: ModelKey,
    /// Wire protocol.
    pub api: ApiKind,
    /// Informational context capacity; no automatic truncation is performed.
    pub context_window: Option<u32>,
    /// Declared maximum output, and default for protocols requiring one.
    pub max_output_tokens: Option<u32>,
    /// Explicit model abilities.
    pub capabilities: ModelCapabilities,
    /// Explicit protocol variations.
    pub compatibility: Compatibility,
}
impl Model {
    /// Creates a text model with conservative capability defaults.
    pub fn new(provider: impl Into<String>, id: impl Into<String>, api: ApiKind) -> Self {
        Self {
            key: ModelKey {
                provider: provider.into(),
                id: id.into(),
            },
            api,
            context_window: None,
            max_output_tokens: None,
            capabilities: ModelCapabilities::default(),
            compatibility: Compatibility::Default,
        }
    }
}
