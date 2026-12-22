//! One call's complete model input; the client stores no conversation history.

use crate::message::Message;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// A tool declaration. The application performs execution and argument schema validation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tool {
    /// Protocol-valid unique name.
    pub name: String,
    /// Model-facing description.
    pub description: String,
    /// JSON Schema object.
    pub parameters: Value,
}

/// One structured static system instruction segment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemBlock {
    /// Instruction text for this segment.
    pub text: String,
    /// Whether adapters supporting explicit prompt caching should attach an ephemeral cache breakpoint here.
    #[serde(default)]
    pub cache_breakpoint: bool,
}

impl SystemBlock {
    /// Creates a system segment with `cache_breakpoint` disabled.
    #[must_use]
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            cache_breakpoint: false,
        }
    }

    /// Sets whether an explicit cache breakpoint is attached to this segment.
    #[must_use]
    pub fn with_cache_breakpoint(mut self, enabled: bool) -> Self {
        self.cache_breakpoint = enabled;
        self
    }
}

/// Optional server-side context editing directives for native Anthropic Messages endpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnthropicContextEditing {
    /// Input token threshold triggering `clear_tool_uses_20250919`.
    pub trigger_input_tokens: u64,
    /// Number of most recent tool uses to preserve intact.
    pub keep_tool_uses: u32,
    /// Minimum input tokens cleared per server-side edit pass.
    pub clear_at_least_tokens: u64,
    /// Number of most recent assistant thinking turns preserved by `clear_thinking_20251015`.
    pub keep_thinking_turns: u32,
}

/// Cross-protocol prompt-caching and server-side context-editing hints.
///
/// Each protocol adapter consumes supported hints and ignores inapplicable fields.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheHints {
    /// Attach explicit ephemeral cache breakpoints to the last tool declaration and last message block.
    pub cache_breakpoints: bool,
    /// Optional deterministic session routing key for OpenAI-compatible prompt caching.
    pub prompt_cache_key: Option<String>,
    /// Optional native Anthropic server-side context editing configuration.
    pub anthropic_context_editing: Option<AnthropicContextEditing>,
}

/// Complete stateless request input for a single model invocation.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Context {
    /// Ordered static system instruction segments.
    pub system: Vec<SystemBlock>,
    /// Complete history with a result for each tool invocation.
    pub messages: Vec<Message>,
    /// Tools available for this call.
    pub tools: Vec<Tool>,
    /// Protocol-specific prompt caching and context-editing hints.
    #[serde(default)]
    pub cache: CacheHints,
}

/// Recursively rebuilds a JSON value with all object keys sorted lexicographically.
///
/// Ensures tool parameter JSON Schemas serialize to 100% deterministic byte sequences
/// regardless of upstream schema map construction order.
#[must_use]
pub fn canonicalize_json_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut sorted = Vec::with_capacity(map.len());
            for (k, v) in map {
                sorted.push((k.clone(), canonicalize_json_value(v)));
            }
            sorted.sort_by(|a, b| a.0.cmp(&b.0));
            let mut out = Map::with_capacity(sorted.len());
            for (k, v) in sorted {
                out.insert(k, v);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_json_value).collect()),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn canonicalize_json_value_produces_identical_bytes_for_permuted_nested_objects() {
        let a = json!({
            "type": "object",
            "required": ["path", "offset"],
            "additionalProperties": false,
            "properties": {
                "path": { "type": "string", "description": "file path" },
                "offset": { "minimum": 1, "type": "integer" }
            }
        });
        let b: Value = serde_json::from_str(
            r#"{"properties":{"offset":{"type":"integer","minimum":1},"path":{"description":"file path","type":"string"}},"additionalProperties":false,"required":["path","offset"],"type":"object"}"#,
        )
        .unwrap();

        let ca = canonicalize_json_value(&a);
        let cb = canonicalize_json_value(&b);
        assert_eq!(ca, cb);
        assert_eq!(
            serde_json::to_string(&ca).unwrap(),
            serde_json::to_string(&cb).unwrap()
        );
    }

    #[test]
    fn system_block_builder_toggles_cache_breakpoint() {
        let plain = SystemBlock::new("base rules");
        assert_eq!(plain.text, "base rules");
        assert!(!plain.cache_breakpoint);

        let cached = plain.with_cache_breakpoint(true);
        assert!(cached.cache_breakpoint);
    }
}
