//! Deterministic request views; original histories remain unchanged.

use crate::{
    error::RequestError,
    message::{
        AssistantContent, AssistantMessage, Message, MessageOrigin, ReplayMetadata,
        ToolResultMessage, UserContent, UserMessage,
    },
    model::{ApiKind, Model},
};
use base64::Engine;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

/// Resolved target identity and capabilities, without credentials.
#[derive(Debug, Clone)]
pub struct ResolvedModel {
    /// Validated model configuration.
    pub model: Model,
    /// Canonical target source identity.
    pub origin: MessageOrigin,
}

/// Deterministic summary of transformations applied while adapting history for a target model.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TransformReport {
    /// Number of thinking / redacted-thinking blocks retained for signed same-origin replay.
    pub thinking_retained_count: usize,
    /// Number of thinking / redacted-thinking blocks stripped for cross-origin or non-Anthropic targets.
    pub thinking_stripped_count: usize,
    /// Number of tool call identifiers remapped due to cross-step reuse or charset incompatibility.
    pub remapped_call_ids: usize,
    /// Number of assistant messages omitted because no blocks remained after filtering.
    pub dropped_empty_assistants: usize,
}

/// Target-adapted message sequence paired with its [`TransformReport`].
#[derive(Debug, Clone, PartialEq)]
pub struct TransformedMessages {
    /// Adapted messages ready for wire encoding.
    pub messages: Vec<Message>,
    /// Accounting report of retained/stripped thinking blocks and remapped call IDs.
    pub report: TransformReport,
}

enum ParsedEntry<'a> {
    User(&'a UserMessage),
    Step {
        step_idx: usize,
        assistant: &'a AssistantMessage,
        results: HashMap<String, &'a ToolResultMessage>,
    },
}

struct OpenStep<'a> {
    step_idx: usize,
    assistant: &'a AssistantMessage,
    pending: HashSet<String>,
    results: HashMap<String, &'a ToolResultMessage>,
}

fn valid_id(id: &str, api: ApiKind) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.bytes().all(|b| {
            b.is_ascii_alphanumeric() || b == b'_' || (api == ApiKind::OpenAiChat && b == b'-')
        })
}

fn target_id(id: &str, used: &mut HashSet<String>) -> String {
    let digest = Sha256::digest(id.as_bytes());
    let mut candidate = String::from("call_");
    for byte in &digest[..24] {
        use std::fmt::Write;
        write!(candidate, "{byte:02x}").expect("writing into a string cannot fail");
    }
    let base = candidate.clone();
    let mut suffix = 0_u64;
    while !used.insert(candidate.clone()) {
        suffix += 1;
        candidate = format!("{base}_{suffix}");
    }
    candidate
}

/// Validates conversation history and produces an idempotent copy adapted to `target`.
///
/// - **Within a single step** (one [`Message::Assistant`] and its immediately following
///   [`Message::ToolResult`]s): empty `call.id`, empty `call.name`, duplicate `call.id` within the
///   same assistant message, orphan/duplicate tool results, or missing tool results return
///   [`RequestError::ToolHistory`].
/// - **Across steps**: if a step reuses a `call.id` seen in an earlier step or uses characters
///   invalid for `target.model.api`, both `ToolCall.id` and its paired `ToolResult.tool_call_id`
///   are deterministically remapped without colliding with valid first-occurrence IDs.
/// - **Thinking replay**: retained only when `assistant.origin == target.origin` and
///   `target.model.api == ApiKind::AnthropicMessages` with compatible replay metadata; otherwise
///   stripped and counted in [`TransformReport::thinking_stripped_count`].
///
/// # Errors
/// Returns [`RequestError`] when tool call/result pairing or image data is invalid, or when
/// `target` lacks required capabilities (`image_input`, `tool_calling`).
pub fn transform_messages(
    messages: &[Message],
    target: &ResolvedModel,
) -> Result<TransformedMessages, RequestError> {
    let bad = |s: &str| RequestError::ToolHistory(s.into());
    let mut entries: Vec<ParsedEntry<'_>> = Vec::with_capacity(messages.len());
    let mut current_step: Option<OpenStep<'_>> = None;
    let mut next_step_idx = 0_usize;
    let mut has_tool_calls = false;

    // 1. Validate per-step tool pairing and target model input capabilities.
    for message in messages {
        match message {
            Message::ToolResult(result) => {
                let Some(open) = &mut current_step else {
                    return Err(bad("orphan tool result"));
                };
                if !open.pending.remove(&result.tool_call_id) {
                    if open.results.contains_key(&result.tool_call_id) {
                        return Err(bad("duplicate tool result"));
                    }
                    return Err(bad("orphan tool result"));
                }
                open.results.insert(result.tool_call_id.clone(), result);
            }
            Message::Assistant(assistant) => {
                if let Some(open) = current_step.take() {
                    if !open.pending.is_empty() {
                        return Err(bad("tool results must precede the next message"));
                    }
                    entries.push(ParsedEntry::Step {
                        step_idx: open.step_idx,
                        assistant: open.assistant,
                        results: open.results,
                    });
                }

                let mut pending = HashSet::new();
                for block in &assistant.content {
                    if let AssistantContent::ToolCall(call) = block {
                        if call.id.is_empty()
                            || call.name.is_empty()
                            || !pending.insert(call.id.clone())
                        {
                            return Err(bad("empty or duplicate tool call identity"));
                        }
                        has_tool_calls = true;
                    }
                }
                current_step = Some(OpenStep {
                    step_idx: next_step_idx,
                    assistant,
                    pending,
                    results: HashMap::new(),
                });
                next_step_idx += 1;
            }
            Message::User(user) => {
                if let Some(open) = current_step.take() {
                    if !open.pending.is_empty() {
                        return Err(bad("missing results before user message"));
                    }
                    entries.push(ParsedEntry::Step {
                        step_idx: open.step_idx,
                        assistant: open.assistant,
                        results: open.results,
                    });
                }
                for content in &user.content {
                    if let UserContent::Image { mime_type, data } = content {
                        if !target.model.capabilities.image_input {
                            return Err(RequestError::Unsupported("image input".into()));
                        }
                        if !matches!(
                            mime_type.as_str(),
                            "image/png" | "image/jpeg" | "image/gif" | "image/webp"
                        ) || data.is_empty()
                            || base64::engine::general_purpose::STANDARD
                                .decode(data)
                                .is_err()
                        {
                            return Err(RequestError::Invalid(
                                "image MIME type or base64 data".into(),
                            ));
                        }
                    }
                }
                entries.push(ParsedEntry::User(user));
            }
        }
    }

    if let Some(open) = current_step.take() {
        if !open.pending.is_empty() {
            return Err(bad("missing tool results"));
        }
        entries.push(ParsedEntry::Step {
            step_idx: open.step_idx,
            assistant: open.assistant,
            results: open.results,
        });
    }

    if has_tool_calls && !target.model.capabilities.tool_calling {
        return Err(RequestError::Unsupported("tool history".into()));
    }

    // 2. Pre-reserve all valid raw IDs across all steps so remapped IDs never collide with later valid IDs.
    let mut used_ids: HashSet<String> = HashSet::new();
    for entry in &entries {
        if let ParsedEntry::Step { assistant, .. } = entry {
            for block in &assistant.content {
                if let AssistantContent::ToolCall(call) = block
                    && valid_id(&call.id, target.model.api)
                {
                    used_ids.insert(call.id.clone());
                }
            }
        }
    }

    // 3. Emit adapted messages, remapping invalid or cross-step duplicate IDs and accounting thinking blocks.
    let mut kept_first_occurrence: HashSet<String> = HashSet::new();
    let mut output = Vec::with_capacity(messages.len());
    let mut report = TransformReport::default();

    for entry in entries {
        match entry {
            ParsedEntry::User(user) => output.push(Message::User(user.clone())),
            ParsedEntry::Step {
                step_idx,
                assistant,
                results,
            } => {
                let mut step_id_map: HashMap<String, String> = HashMap::new();
                for block in &assistant.content {
                    if let AssistantContent::ToolCall(call) = block {
                        let mapped_id = if valid_id(&call.id, target.model.api)
                            && kept_first_occurrence.insert(call.id.clone())
                        {
                            call.id.clone()
                        } else {
                            report.remapped_call_ids += 1;
                            target_id(&format!("{step_idx}:{}", call.id), &mut used_ids)
                        };
                        step_id_map.insert(call.id.clone(), mapped_id);
                    }
                }

                let same = assistant.origin == target.origin;
                let mut filtered_blocks = Vec::with_capacity(assistant.content.len());
                for block in &assistant.content {
                    match block {
                        AssistantContent::Thinking(thinking) => {
                            let retain = same
                                && target.model.api == ApiKind::AnthropicMessages
                                && matches!(
                                    thinking.replay,
                                    None | Some(ReplayMetadata::AnthropicSignature(_))
                                );
                            if retain {
                                report.thinking_retained_count += 1;
                                filtered_blocks.push(block.clone());
                            } else {
                                report.thinking_stripped_count += 1;
                            }
                        }
                        AssistantContent::RedactedThinking(replay) => {
                            let retain = same
                                && target.model.api == ApiKind::AnthropicMessages
                                && matches!(replay, ReplayMetadata::AnthropicRedacted(_));
                            if retain {
                                report.thinking_retained_count += 1;
                                filtered_blocks.push(block.clone());
                            } else {
                                report.thinking_stripped_count += 1;
                            }
                        }
                        AssistantContent::ToolCall(call) => {
                            let mut remapped_call = call.clone();
                            remapped_call.id = step_id_map[&call.id].clone();
                            filtered_blocks.push(AssistantContent::ToolCall(remapped_call));
                        }
                        AssistantContent::Text(_) => {
                            filtered_blocks.push(block.clone());
                        }
                    }
                }

                if filtered_blocks.is_empty() {
                    report.dropped_empty_assistants += 1;
                } else {
                    let mut view = assistant.clone();
                    view.content = filtered_blocks;
                    output.push(Message::Assistant(view));
                }

                // Emit paired tool results in the exact order declared on the assistant message.
                for block in &assistant.content {
                    if let AssistantContent::ToolCall(call) = block {
                        let mut result = (*results
                            .get(&call.id)
                            .expect("validated step guarantees matching tool result"))
                        .clone();
                        result.tool_call_id = step_id_map[&call.id].clone();
                        output.push(Message::ToolResult(result));
                    }
                }
            }
        }
    }

    Ok(TransformedMessages {
        messages: output,
        report,
    })
}
