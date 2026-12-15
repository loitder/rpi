//! Deterministic request views; original histories remain unchanged.
use crate::{
    error::RequestError,
    message::*,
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
/// 校验对话历史，生成适配目标模型的副本。
///
/// 思考块回放规则：
/// - 仅当目标与原始消息完全同源（`provider`、`api`、`model`、`endpoint` 均一致）且目标协议为
///   [`ApiKind::AnthropicMessages`] 时，才保留兼容的 `Thinking`（含 `AnthropicSignature` 或无元数据）
///   与 `RedactedThinking`（`AnthropicRedacted`）块用于原样签名回放。
/// - 跨源切换以及所有 [`ApiKind::OpenAiChat`]（含 DeepSeek 等兼容端点）请求均会剥离历史思考块，
///   同时保持调用方原始历史不变；若剥离后某条助手消息无剩余可见内容或工具调用，则从请求视图中省略该条。
///
/// # Errors
/// 工具历史或图片数据不合法，或目标模型缺少所需能力时返回错误。
pub fn transform_messages(
    messages: &[Message],
    target: &ResolvedModel,
) -> Result<Vec<Message>, RequestError> {
    // 1. 校验调用与结果完整配对，以及目标模型的输入能力。
    let bad = |s: &str| RequestError::ToolHistory(s.into());
    let mut ids = HashSet::new(); // 全局调用 ID，用于去重。
    let mut results = HashMap::new(); // 原始调用 ID -> 工具结果。
    let mut pending: Vec<String> = vec![]; // 尚未收到结果的调用 ID。

    for message in messages {
        match message {
            Message::ToolResult(result) => {
                // 允许结果乱序返回，但不能孤立或重复。
                if !pending.contains(&result.tool_call_id) {
                    return Err(bad("orphan or duplicate tool result"));
                }
                pending.retain(|id| id != &result.tool_call_id);
                if results
                    .insert(result.tool_call_id.clone(), result.clone())
                    .is_some()
                {
                    return Err(bad("duplicate tool result"));
                }
            }
            Message::Assistant(assistant) => {
                // 工具结果必须收齐，才能继续助手或用户消息。
                if !pending.is_empty() {
                    return Err(bad("tool results must precede the next message"));
                }
                for block in &assistant.content {
                    if let AssistantContent::ToolCall(call) = block {
                        if call.id.is_empty()
                            || call.name.is_empty()
                            || !ids.insert(call.id.clone())
                        {
                            return Err(bad("empty or duplicate tool call identity"));
                        }
                        pending.push(call.id.clone());
                    }
                }
            }
            Message::User(user) => {
                if !pending.is_empty() {
                    return Err(bad("missing results before user message"));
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
            }
        }
    }
    if !pending.is_empty() {
        return Err(bad("missing tool results"));
    }
    if !ids.is_empty() && !target.model.capabilities.tool_calling {
        return Err(RequestError::Unsupported("tool history".into()));
    }
    // 2. 保留合法 ID，替换非法 ID；先预留合法 ID，避免生成时发生碰撞。
    let mut used: HashSet<String> = ids
        .iter()
        .filter(|id| valid_id(id, target.model.api))
        .cloned()
        .collect();
    let mut mapping = HashMap::new();
    for message in messages {
        if let Message::Assistant(assistant) = message {
            for block in &assistant.content {
                if let AssistantContent::ToolCall(call) = block {
                    let id = if valid_id(&call.id, target.model.api) {
                        call.id.clone()
                    } else {
                        target_id(&call.id, &mut used)
                    };
                    mapping.insert(call.id.clone(), id);
                }
            }
        }
    }
    // 3. 过滤不兼容内容、同步替换 ID，并按调用顺序输出结果。
    let mut output = vec![];
    for message in messages {
        match message {
            // 结果统一放到对应助手消息之后。
            Message::ToolResult(_) => {}
            Message::User(user) => output.push(Message::User(user.clone())),
            Message::Assistant(assistant) => {
                let same = assistant.origin == target.origin;
                let mut view = assistant.clone();
                // 仅同源 Anthropic 保留兼容的思考块；其他内容照常保留。
                view.content.retain(|block| match block {
                    AssistantContent::Thinking(thinking) => {
                        same && target.model.api == ApiKind::AnthropicMessages
                            && matches!(
                                thinking.replay,
                                None | Some(ReplayMetadata::AnthropicSignature(_))
                            )
                    }
                    AssistantContent::RedactedThinking(replay) => {
                        same && target.model.api == ApiKind::AnthropicMessages
                            && matches!(replay, ReplayMetadata::AnthropicRedacted(_))
                    }
                    _ => true,
                });
                for block in &mut view.content {
                    if let AssistantContent::ToolCall(call) = block {
                        call.id = mapping[&call.id].clone();
                    }
                }
                if !view.content.is_empty() {
                    output.push(Message::Assistant(view));
                }
                // 用原始 ID 取结果，再替换引用 ID；前面的校验保证结果存在。
                for block in &assistant.content {
                    if let AssistantContent::ToolCall(call) = block {
                        let mut result = results[&call.id].clone();
                        result.tool_call_id = mapping[&call.id].clone();
                        output.push(Message::ToolResult(result));
                    }
                }
            }
        }
    }
    Ok(output)
}
