use super::{ApiAdapter, ApiRequest, EventStream, Parser, drive, protocol};
use crate::{
    context::canonicalize_json_value,
    error::{DIAGNOSTIC_MAX_BYTES, GenerationError, bounded_diagnostic, classify_provider_error},
    message::*,
    model::ApiKind,
    provider::{
        Compatibility, MaxTokensField, OpenAiChatCompatibility, StreamUsageMode, SystemRole,
    },
    request::ToolChoice,
    stream::{AdapterEvent as E, BlockKind, ContentDelta},
    usage::Usage,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
pub(crate) struct OpenAiChat(pub reqwest::Client);
impl ApiAdapter for OpenAiChat {
    fn kind(&self) -> ApiKind {
        ApiKind::OpenAiChat
    }
    fn stream(&self, request: ApiRequest) -> EventStream {
        let payload = encode(&request);
        drive(
            crate::transport::post(&self.0, &request, "chat/completions", payload),
            ChatParser::default(),
        )
    }
}
fn encode(request: &ApiRequest) -> Value {
    let default = OpenAiChatCompatibility::default();
    let compat = match &request.model.compatibility {
        Compatibility::OpenAiChat(c) => c,
        _ => &default,
    };
    let mut messages = vec![];
    let system_text: String = request
        .context
        .system
        .iter()
        .filter(|b| !b.text.is_empty())
        .map(|b| b.text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    if !system_text.is_empty() {
        let role = match compat.system_role {
            SystemRole::System => "system",
            SystemRole::Developer => "developer",
        };
        messages.push(json!({"role": role, "content": system_text}));
    }
    for message in &request.context.messages {
        match message {
            Message::User(user) => {
                let content: Vec<_> = user.content.iter().map(|c| match c {
                    UserContent::Text(text) => json!({"type":"text", "text":text}),
                    UserContent::Image { mime_type, data } => json!({"type":"image_url", "image_url":{"url":format!("data:{mime_type};base64,{data}")}}),
                }).collect();
                messages.push(json!({"role":"user", "content":content}));
            }
            Message::Assistant(assistant) => {
                // OpenAI Chat / DeepSeek multi-turn requests omit prior reasoning_content;
                // `transform_messages` strips Thinking/RedactedThinking before encoding.
                let calls: Vec<_> = assistant.content.iter().filter_map(|c| match c { AssistantContent::ToolCall(call) => Some(json!({"id":call.id,"type":"function","function":{"name":call.name,"arguments":Value::Object(call.arguments.clone()).to_string()}})), _ => None }).collect();
                let text = assistant.text();
                let mut message = json!({"role":"assistant", "content": if text.is_empty() { Value::Null } else { json!(text) }});
                if !calls.is_empty() {
                    message["tool_calls"] = json!(calls);
                }
                messages.push(message);
            }
            Message::ToolResult(result) => messages.push(
                json!({"role":"tool","tool_call_id":result.tool_call_id,"content":result.content}),
            ),
        }
    }
    let mut body = json!({"model":request.model.key.id,"messages":messages,"stream":true});
    if compat.stream_usage == StreamUsageMode::Request {
        body["stream_options"] = json!({"include_usage":true});
    }
    if let Some(value) = request.options.temperature {
        body["temperature"] = json!(value);
    }
    if let Some(value) = request.options.max_tokens {
        body[match compat.max_tokens_field {
            MaxTokensField::MaxTokens => "max_tokens",
            MaxTokensField::MaxCompletionTokens => "max_completion_tokens",
        }] = json!(value);
    }
    if let Some(reasoning) = request.options.reasoning {
        body["reasoning_effort"] = json!(reasoning);
    }
    if !request.context.tools.is_empty() {
        body["tools"] = json!(
            request
                .context
                .tools
                .iter()
                .map(|t| json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": canonicalize_json_value(&t.parameters),
                    }
                }))
                .collect::<Vec<_>>()
        );
    }
    if let Some(key) = request
        .context
        .cache
        .prompt_cache_key
        .as_deref()
        .filter(|k| !k.is_empty())
    {
        body["prompt_cache_key"] = json!(key);
    }
    if let Some(choice) = &request.options.tool_choice {
        body["tool_choice"] = match choice {
            ToolChoice::Auto => json!("auto"),
            ToolChoice::None => json!("none"),
            ToolChoice::Required => json!("required"),
            ToolChoice::Named(name) => json!({"type":"function","function":{"name":name}}),
        };
    }
    body
}
#[derive(Default)]
struct ChatParser {
    count: usize,
    thinking: Option<usize>,
    text: Option<usize>,
    tools: HashMap<u64, usize>,
    tool_ids: HashMap<u64, String>,
    open: BTreeMap<usize, BlockKind>,
    reason: Option<StopReason>,
    usage: Usage,
}
impl ChatParser {
    fn start(&mut self, kind: BlockKind, events: &mut Vec<E>) -> usize {
        let index = self.count;
        self.count += 1;
        self.open.insert(index, kind);
        events.push(E::BlockStart { index, kind });
        index
    }
    fn close_thinking(&mut self, events: &mut Vec<E>) {
        if let Some(index) = self.thinking.take() {
            self.open.remove(&index);
            events.push(E::BlockEnd {
                index,
                replay: None,
            });
        }
    }
    fn close_text(&mut self, events: &mut Vec<E>) {
        if let Some(index) = self.text.take() {
            self.open.remove(&index);
            events.push(E::BlockEnd {
                index,
                replay: None,
            });
        }
    }
}
impl Parser for ChatParser {
    fn event(&mut self, event: crate::transport::SseEvent) -> Result<Vec<E>, GenerationError> {
        let mut events = vec![];
        if event.data == "[DONE]" {
            let reason = self.reason.take().ok_or_else(protocol)?;
            if !self.open.is_empty() {
                return Err(protocol());
            }
            events.push(E::Done { reason });
            return Ok(events);
        }
        let value = super::json(&event.data)?;
        if value.get("error").is_some() {
            let mut err = GenerationError::new(classify_provider_error(None, &event.data));
            err.diagnostic = Some(bounded_diagnostic(&event.data, DIAGNOSTIC_MAX_BYTES));
            return Err(err);
        }
        if let Some(usage) = value.get("usage").filter(|v| !v.is_null()) {
            let count = |value: &Value, known: &mut Option<u64>| -> Result<(), GenerationError> {
                if !value.is_null() {
                    *known = Some(value.as_u64().ok_or_else(protocol)?);
                }
                Ok(())
            };
            count(&usage["prompt_tokens"], &mut self.usage.input_tokens)?;
            count(&usage["completion_tokens"], &mut self.usage.output_tokens)?;
            count(
                &usage["prompt_tokens_details"]["cached_tokens"],
                &mut self.usage.cache_read_tokens,
            )?;
            count(
                &usage["completion_tokens_details"]["reasoning_tokens"],
                &mut self.usage.reasoning_tokens,
            )?;
            events.push(E::Usage(self.usage.clone()));
        }
        let choices = value["choices"].as_array().ok_or_else(protocol)?;
        if choices.is_empty() {
            return Ok(events);
        }
        if choices.len() != 1 || choices[0]["index"].as_u64() != Some(0) || self.reason.is_some() {
            return Err(protocol());
        }
        let choice = &choices[0];
        let delta = &choice["delta"];
        if !delta.is_object() {
            return Err(protocol());
        }
        let reasoning_content = delta
            .get("reasoning_content")
            .filter(|v| !v.is_null())
            .map(|v| v.as_str().ok_or_else(protocol))
            .transpose()?;
        let reasoning = delta
            .get("reasoning")
            .filter(|v| !v.is_null())
            .map(|v| v.as_str().ok_or_else(protocol))
            .transpose()?;
        // Prefer `reasoning_content` over `reasoning` when a gateway mirrors both in one chunk.
        if let Some(thinking) = reasoning_content
            .filter(|s| !s.is_empty())
            .or_else(|| reasoning.filter(|s| !s.is_empty()))
        {
            self.close_text(&mut events);
            let index = match self.thinking {
                Some(index) => index,
                None => {
                    let index = self.start(BlockKind::Thinking, &mut events);
                    self.thinking = Some(index);
                    index
                }
            };
            events.push(E::BlockDelta {
                index,
                delta: ContentDelta::Thinking(thinking.into()),
            });
        }
        if let Some(text) = delta.get("content").filter(|v| !v.is_null()) {
            let text = text.as_str().ok_or_else(protocol)?;
            // Ignore empty placeholder strings so an active thinking block stays open
            // and thinking-only / tool-only turns do not emit spurious empty text blocks.
            if !text.is_empty() {
                self.close_thinking(&mut events);
                let index = match self.text {
                    Some(index) => index,
                    None => {
                        let index = self.start(BlockKind::Text, &mut events);
                        self.text = Some(index);
                        index
                    }
                };
                events.push(E::BlockDelta {
                    index,
                    delta: ContentDelta::Text(text.into()),
                });
            }
        }
        if let Some(calls) = delta.get("tool_calls").filter(|v| !v.is_null()) {
            let calls = calls.as_array().ok_or_else(protocol)?;
            if !calls.is_empty() {
                self.close_thinking(&mut events);
                self.close_text(&mut events);
            }
            for call in calls {
                let vendor_index = call["index"].as_u64().ok_or_else(protocol)?;
                if call.get("type").is_some_and(|v| v != "function") {
                    return Err(protocol());
                }
                let index = match self.tools.get(&vendor_index) {
                    Some(&index) => index,
                    None => {
                        let index = self.start(BlockKind::ToolCall, &mut events);
                        self.tools.insert(vendor_index, index);
                        index
                    }
                };
                let string = |v: &Value| -> Result<String, GenerationError> {
                    if v.is_null() {
                        Ok(String::new())
                    } else {
                        v.as_str().map(str::to_owned).ok_or_else(protocol)
                    }
                };
                let mut id = string(&call["id"])?;
                if !id.is_empty() {
                    match self.tool_ids.get(&vendor_index) {
                        Some(previous) if previous == &id => id.clear(),
                        Some(_) => return Err(protocol()),
                        None => {
                            self.tool_ids.insert(vendor_index, id.clone());
                        }
                    }
                }
                events.push(E::BlockDelta {
                    index,
                    delta: ContentDelta::ToolCall {
                        id,
                        name: string(&call["function"]["name"])?,
                        arguments: string(&call["function"]["arguments"])?,
                    },
                });
            }
        }
        if let Some(reason) = choice.get("finish_reason").filter(|v| !v.is_null()) {
            let reason = reason.as_str().ok_or_else(protocol)?;
            if reason.is_empty() {
                return Err(protocol());
            }
            self.reason = Some(match reason {
                "stop" => StopReason::Stop,
                "length" => StopReason::Length,
                "tool_calls" => StopReason::ToolUse,
                "content_filter" => StopReason::ContentFilter,
                other => StopReason::Other(other.into()),
            });
            for index in std::mem::take(&mut self.open).into_keys() {
                events.push(E::BlockEnd {
                    index,
                    replay: None,
                });
            }
            self.thinking = None;
            self.text = None;
        }
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn real_sse_fixture_uses_the_same_parser_and_accumulator_without_network() {
        let request = super::super::test_request(ApiKind::OpenAiChat);
        let message = super::super::parse_fixture(
            ChatParser::default(),
            &request,
            include_str!("../../tests/fixtures/openai.sse"),
        )
        .await
        .unwrap();
        assert_eq!(message.text(), "你好between");
        assert_eq!(message.content.len(), 4);
        assert_eq!(message.usage.total_tokens(), Some(15));
        assert_eq!(message.stop_reason, StopReason::ToolUse);
        let AssistantContent::ToolCall(t) = &message.content[1] else {
            panic!()
        };
        assert_eq!(t.id, "call_b");
        assert_eq!(t.arguments["b"], 2);
        let AssistantContent::ToolCall(t) = &message.content[2] else {
            panic!()
        };
        assert_eq!(t.id, "call_a");
        assert_eq!(t.arguments["a"], 1);
    }
    #[tokio::test]
    async fn finish_reason_is_insufficient_without_done_and_done_needs_a_reason() {
        let request = super::super::test_request(ApiKind::OpenAiChat);
        let fixture = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"partial\"},\"finish_reason\":\"stop\"}]}\n\n";
        assert_eq!(
            super::super::parse_fixture(ChatParser::default(), &request, fixture)
                .await
                .unwrap_err()
                .kind(),
            crate::error::StreamErrorKind::Truncated
        );
        assert_eq!(
            super::super::parse_fixture(ChatParser::default(), &request, "data: [DONE]\n\n")
                .await
                .unwrap_err()
                .kind(),
            crate::error::StreamErrorKind::Protocol
        );
    }
    #[tokio::test]
    async fn invalid_vendor_events_do_not_turn_into_successes() {
        let request = super::super::test_request(ApiKind::OpenAiChat);
        for data in [
            json!({"choices":[{"index":1,"delta":{},"finish_reason":"stop"}]}),
            json!({"choices":[{"index":0,"delta":{"content":4},"finish_reason":null}]}),
            json!({"choices":[{"index":0,"delta":{"reasoning_content":42},"finish_reason":null}]}),
            json!({"choices":[{"index":0,"delta":{"reasoning":{}},"finish_reason":null}]}),
            json!({"error":{"message":"failure"}}),
        ] {
            assert!(
                super::super::parse_fixture(
                    ChatParser::default(),
                    &request,
                    &format!("data: {data}\n\ndata: [DONE]\n\n")
                )
                .await
                .is_err()
            );
        }
    }
    #[tokio::test]
    async fn usage_chunks_preserve_known_subtotals_and_reject_invalid_counts() {
        let request = super::super::test_request(ApiKind::OpenAiChat);
        let body = "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"prompt_tokens_details\":{\"cached_tokens\":2}}}\n\ndata: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: {\"choices\":[],\"usage\":{\"completion_tokens\":4}}\n\ndata: [DONE]\n\n";
        let message = super::super::parse_fixture(ChatParser::default(), &request, body)
            .await
            .unwrap();
        assert_eq!(message.usage.total_tokens(), Some(14));
        assert_eq!(message.usage.cache_read_tokens, Some(2));
        let body = body.replace("10", "-1");
        assert!(
            super::super::parse_fixture(ChatParser::default(), &request, &body)
                .await
                .is_err()
        );
    }
    #[test]
    fn encode_typed_compatibility_images_tools_system_blocks_and_prompt_cache_key() {
        let mut request = super::super::test_request(ApiKind::OpenAiChat);
        request.context.system = vec![
            crate::SystemBlock::new("base instruction"),
            crate::SystemBlock::new(""),
            crate::SystemBlock::new("project guide").with_cache_breakpoint(true),
        ];
        request.context.cache.prompt_cache_key = Some("rpi:ses_01".into());
        request.context.messages.push(Message::User(UserMessage {
            content: vec![UserContent::Image {
                mime_type: "image/png".into(),
                data: "YQ==".into(),
            }],
        }));
        request.context.tools.push(crate::Tool {
            name: "echo".into(),
            description: "echo input".into(),
            parameters: serde_json::from_str(
                r#"{"required":["text"],"properties":{"text":{"type":"string"}},"type":"object"}"#,
            )
            .unwrap(),
        });
        request.options = crate::RequestOptions {
            temperature: Some(0.7),
            max_tokens: Some(32),
            tool_choice: Some(ToolChoice::Named("echo".into())),
            reasoning: Some(crate::ReasoningLevel::Low),
        };
        request.model.compatibility = Compatibility::OpenAiChat(OpenAiChatCompatibility {
            max_tokens_field: MaxTokensField::MaxCompletionTokens,
            stream_usage: StreamUsageMode::Omit,
            system_role: SystemRole::Developer,
        });
        let body = encode(&request);
        assert_eq!(body["messages"][0]["role"], "developer");
        assert_eq!(
            body["messages"][0]["content"],
            "base instruction\n\nproject guide"
        );
        assert_eq!(body["prompt_cache_key"], "rpi:ses_01");
        assert_eq!(body["max_completion_tokens"], 32);
        assert!(body.get("stream_options").is_none());
        assert!(body.get("max_tokens").is_none());
        assert_eq!(body["reasoning_effort"], "low");
        assert_eq!(body["tools"][0]["function"]["name"], "echo");
        let param_keys: Vec<&str> = body["tools"][0]["function"]["parameters"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(param_keys, vec!["properties", "required", "type"]);
        assert_eq!(body["tool_choice"]["function"]["name"], "echo");
        assert_eq!(
            body["messages"][1]["content"][0]["image_url"]["url"],
            "data:image/png;base64,YQ=="
        );

        // Blank prompt_cache_key is omitted
        request.context.cache.prompt_cache_key = Some(String::new());
        assert!(encode(&request).get("prompt_cache_key").is_none());
    }
    #[tokio::test]
    async fn reasoning_content_and_reasoning_produce_thinking_blocks_before_text_or_tools() {
        let request = super::super::test_request(ApiKind::OpenAiChat);
        let fixture = concat!(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\",\"reasoning_content\":\"step 1 \"},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning\":\"step 2\"},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"\",\"content\":\"answer\"},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":8,\"completion_tokens_details\":{\"reasoning_tokens\":5}}}\n\n",
            "data: [DONE]\n\n",
        );
        let message = super::super::parse_fixture(ChatParser::default(), &request, fixture)
            .await
            .unwrap();
        assert_eq!(message.content.len(), 2);
        assert_eq!(
            message.content[0],
            AssistantContent::Thinking(ThinkingContent {
                text: "step 1 step 2".into(),
                replay: None,
            })
        );
        assert_eq!(message.content[1], AssistantContent::Text("answer".into()));
        assert_eq!(message.usage.reasoning_tokens, Some(5));
        assert_eq!(message.usage.total_tokens(), Some(18));

        let tool_fixture = concat!(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"plan\"},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"echo\",\"arguments\":\"{}\"}}]},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n",
        );
        let tool_message =
            super::super::parse_fixture(ChatParser::default(), &request, tool_fixture)
                .await
                .unwrap();
        assert_eq!(tool_message.content.len(), 2);
        assert!(matches!(
            &tool_message.content[0],
            AssistantContent::Thinking(t) if t.text == "plan" && t.replay.is_none()
        ));
        assert!(matches!(
            &tool_message.content[1],
            AssistantContent::ToolCall(call) if call.id == "call_1" && call.name == "echo"
        ));
    }
}
