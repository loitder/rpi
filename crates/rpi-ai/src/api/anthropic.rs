use super::{ApiAdapter, ApiRequest, EventStream, Parser, drive, protocol};
use crate::{
    context::canonicalize_json_value,
    error::{
        DIAGNOSTIC_MAX_BYTES, GenerationError, RequestError, bounded_diagnostic,
        classify_provider_error,
    },
    message::*,
    model::ApiKind,
    request::{ReasoningLevel, RequestOptions, ToolChoice},
    stream::{AdapterEvent as E, BlockKind, ContentDelta},
    usage::Usage,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Anthropic extended thinking budget for [`ReasoningLevel::Low`] (Anthropic API minimum).
const THINKING_BUDGET_LOW: u64 = 1_024;
/// Anthropic extended thinking budget for [`ReasoningLevel::Medium`].
const THINKING_BUDGET_MEDIUM: u64 = 4_096;
/// Anthropic extended thinking budget for [`ReasoningLevel::High`].
const THINKING_BUDGET_HIGH: u64 = 16_384;

pub(crate) fn thinking_budget_tokens(level: ReasoningLevel) -> u64 {
    match level {
        ReasoningLevel::Low => THINKING_BUDGET_LOW,
        ReasoningLevel::Medium => THINKING_BUDGET_MEDIUM,
        ReasoningLevel::High => THINKING_BUDGET_HIGH,
    }
}

pub(crate) fn validate_reasoning(
    max_tokens: u64,
    options: &RequestOptions,
) -> Result<(), RequestError> {
    let Some(level) = options.reasoning else {
        return Ok(());
    };
    let budget = thinking_budget_tokens(level);
    if max_tokens <= budget {
        return Err(RequestError::Invalid(format!(
            "Anthropic thinking requires max_tokens ({max_tokens}) > budget_tokens ({budget})"
        )));
    }
    if options
        .temperature
        .is_some_and(|temperature| (temperature - 1.0).abs() > f32::EPSILON)
    {
        return Err(RequestError::Invalid(
            "Anthropic thinking requires temperature to be omitted or 1.0".into(),
        ));
    }
    Ok(())
}
pub(crate) struct Anthropic(pub reqwest::Client);
impl ApiAdapter for Anthropic {
    fn kind(&self) -> ApiKind {
        ApiKind::AnthropicMessages
    }
    fn stream(&self, request: ApiRequest) -> EventStream {
        drive(
            crate::transport::post(&self.0, &request, "messages", encode(&request)),
            MessagesParser::default(),
        )
    }
}
fn encode(request: &ApiRequest) -> Value {
    let mut messages: Vec<Value> = vec![];
    for message in &request.context.messages {
        let (role, blocks) = match message {
            Message::User(user) => (
                "user",
                user.content
                    .iter()
                    .map(|b| match b {
                        UserContent::Text(text) => json!({"type":"text","text":text}),
                        UserContent::Image { mime_type, data } => json!({
                            "type":"image",
                            "source":{"type":"base64","media_type":mime_type,"data":data}
                        }),
                    })
                    .collect::<Vec<_>>(),
            ),
            Message::Assistant(assistant) => (
                "assistant",
                assistant
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        AssistantContent::Text(text) => Some(json!({"type":"text","text":text})),
                        AssistantContent::Thinking(thinking) => {
                            let mut b = json!({"type":"thinking","thinking":thinking.text});
                            if let Some(ReplayMetadata::AnthropicSignature(s)) = &thinking.replay {
                                b["signature"] = json!(s);
                            }
                            Some(b)
                        }
                        AssistantContent::RedactedThinking(ReplayMetadata::AnthropicRedacted(
                            data,
                        )) => Some(json!({"type":"redacted_thinking","data":data})),
                        AssistantContent::RedactedThinking(_) => None,
                        AssistantContent::ToolCall(call) => Some(json!({
                            "type":"tool_use",
                            "id":call.id,
                            "name":call.name,
                            "input":call.arguments
                        })),
                    })
                    .collect(),
            ),
            Message::ToolResult(result) => (
                "user",
                vec![json!({
                    "type":"tool_result",
                    "tool_use_id":result.tool_call_id,
                    "content":result.content,
                    "is_error":result.is_error
                })],
            ),
        };
        // Consecutive tool results and user text share an Anthropic user turn.
        if let Some(last) = messages.last_mut().filter(|m| m["role"] == role) {
            last["content"]
                .as_array_mut()
                .expect("encoded content is always an array")
                .extend(blocks);
        } else {
            messages.push(json!({"role":role,"content":blocks}));
        }
    }

    if request.context.cache.cache_breakpoints {
        'outer: for msg in messages.iter_mut().rev() {
            if let Some(blocks) = msg.get_mut("content").and_then(Value::as_array_mut) {
                for block in blocks.iter_mut().rev() {
                    let block_type = block.get("type").and_then(Value::as_str);
                    if !matches!(block_type, Some("thinking" | "redacted_thinking") | None) {
                        block["cache_control"] = json!({"type": "ephemeral"});
                        break 'outer;
                    }
                }
            }
        }
    }

    let mut body = json!({
        "model": request.model.key.id,
        "messages": messages,
        "stream": true,
        "max_tokens": request.options.max_tokens.or(request.model.max_output_tokens),
    });

    let system_blocks: Vec<Value> = request
        .context
        .system
        .iter()
        .filter(|b| !b.text.is_empty())
        .map(|block| {
            let mut obj = json!({
                "type": "text",
                "text": block.text,
            });
            if block.cache_breakpoint {
                obj["cache_control"] = json!({"type": "ephemeral"});
            }
            obj
        })
        .collect();
    if !system_blocks.is_empty() {
        body["system"] = Value::Array(system_blocks);
    }

    if let Some(temperature) = request.options.temperature {
        body["temperature"] = json!(temperature);
    }
    if let Some(reasoning) = request.options.reasoning {
        body["thinking"] = json!({
            "type": "enabled",
            "budget_tokens": thinking_budget_tokens(reasoning),
        });
    }
    if !request.context.tools.is_empty() {
        let mut tools: Vec<Value> = request
            .context
            .tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": canonicalize_json_value(&t.parameters),
                })
            })
            .collect();
        if request.context.cache.cache_breakpoints
            && let Some(last_tool) = tools.last_mut()
        {
            last_tool["cache_control"] = json!({"type": "ephemeral"});
        }
        body["tools"] = Value::Array(tools);
    }
    if let Some(choice) = &request.options.tool_choice {
        body["tool_choice"] = match choice {
            ToolChoice::Auto => json!({"type":"auto"}),
            ToolChoice::None => json!({"type":"none"}),
            ToolChoice::Required => json!({"type":"any"}),
            ToolChoice::Named(name) => json!({"type":"tool","name":name}),
        };
    }
    if let Some(cfg) = request.context.cache.anthropic_context_editing {
        body["context_management"] = json!({
            "edits": [
                {
                    "type": "clear_tool_uses_20250919",
                    "trigger": { "type": "input_tokens", "value": cfg.trigger_input_tokens },
                    "keep": { "type": "tool_uses", "value": cfg.keep_tool_uses },
                    "clear_at_least": { "type": "input_tokens", "value": cfg.clear_at_least_tokens }
                },
                {
                    "type": "clear_thinking_20251015",
                    "keep": { "type": "thinking_turns", "value": cfg.keep_thinking_turns }
                }
            ]
        });
    }
    body
}
struct Block {
    kind: BlockKind,
    replay: Option<ReplayMetadata>,
    initial_input: bool,
    arguments_received: bool,
}
#[derive(Default)]
struct MessagesParser {
    started: bool,
    count: usize,
    open: BTreeMap<usize, Block>,
    reason: Option<StopReason>,
    usage: Usage,
    ordinary_input: Option<u64>,
}
impl MessagesParser {
    fn usage(&mut self, value: &Value) -> Result<(), GenerationError> {
        let count = |value: &Value, known: &mut Option<u64>| -> Result<(), GenerationError> {
            if !value.is_null() {
                *known = Some(value.as_u64().ok_or_else(protocol)?);
            }
            Ok(())
        };
        count(&value["input_tokens"], &mut self.ordinary_input)?;
        count(
            &value["cache_read_input_tokens"],
            &mut self.usage.cache_read_tokens,
        )?;
        count(
            &value["cache_creation_input_tokens"],
            &mut self.usage.cache_write_tokens,
        )?;
        count(&value["output_tokens"], &mut self.usage.output_tokens)?;
        // Sum known cache read/write components whenever base input_tokens is present so omitted
        // cache fields on uncached requests or compatible gateways never degrade input_tokens to None.
        self.usage.input_tokens = match self.ordinary_input {
            Some(input) => Some(
                input
                    .checked_add(self.usage.cache_read_tokens.unwrap_or(0))
                    .and_then(|n| n.checked_add(self.usage.cache_write_tokens.unwrap_or(0)))
                    .ok_or_else(protocol)?,
            ),
            None => None,
        };
        Ok(())
    }
}
impl Parser for MessagesParser {
    fn event(&mut self, event: crate::transport::SseEvent) -> Result<Vec<E>, GenerationError> {
        let value = super::json(&event.data)?;
        let kind = value["type"].as_str().ok_or_else(protocol)?;
        if !event.event.is_empty() && event.event != kind {
            return Err(protocol());
        }
        if kind == "error" {
            let mut err = GenerationError::new(classify_provider_error(None, &event.data));
            err.diagnostic = Some(bounded_diagnostic(&event.data, DIAGNOSTIC_MAX_BYTES));
            return Err(err);
        }
        if kind == "ping" {
            return Ok(vec![]);
        }
        let mut events = vec![];
        if kind == "message_start" {
            if self.started {
                return Err(protocol());
            }
            self.started = true;
            if value["message"]["role"] != "assistant"
                || !value["message"]["content"]
                    .as_array()
                    .is_some_and(Vec::is_empty)
            {
                return Err(protocol());
            }
            self.usage(&value["message"]["usage"])?;
            events.push(E::Usage(self.usage.clone()));
            return Ok(events);
        }
        if !self.started {
            return Err(protocol());
        }
        match kind {
            "content_block_start" => {
                if self.reason.is_some() {
                    return Err(protocol());
                }
                let index = value["index"]
                    .as_u64()
                    .and_then(|i| usize::try_from(i).ok())
                    .ok_or_else(protocol)?;
                if index != self.count {
                    return Err(protocol());
                }
                self.count += 1;
                let content = &value["content_block"];
                let string = |key: &str| {
                    content[key]
                        .as_str()
                        .map(str::to_owned)
                        .ok_or_else(protocol)
                };
                let mut block = Block {
                    kind: BlockKind::Text,
                    replay: None,
                    initial_input: false,
                    arguments_received: false,
                };
                let delta = match content["type"].as_str() {
                    Some("text") => {
                        block.kind = BlockKind::Text;
                        Some(ContentDelta::Text(string("text")?))
                    }
                    Some("thinking") => {
                        block.kind = BlockKind::Thinking;
                        if let Some(s) = content["signature"].as_str() {
                            block.replay = Some(ReplayMetadata::AnthropicSignature(s.into()));
                        }
                        Some(ContentDelta::Thinking(string("thinking")?))
                    }
                    Some("redacted_thinking") => {
                        block.kind = BlockKind::RedactedThinking;
                        block.replay = Some(ReplayMetadata::AnthropicRedacted(string("data")?));
                        None
                    }
                    Some("tool_use") => {
                        block.kind = BlockKind::ToolCall;
                        let input = content["input"].as_object().ok_or_else(protocol)?;
                        block.initial_input = !input.is_empty();
                        Some(ContentDelta::ToolCall {
                            id: string("id")?,
                            name: string("name")?,
                            arguments: if block.initial_input {
                                content["input"].to_string()
                            } else {
                                String::new()
                            },
                        })
                    }
                    _ => return Err(protocol()),
                };
                events.push(E::BlockStart {
                    index,
                    kind: block.kind,
                });
                if let Some(delta) = delta {
                    events.push(E::BlockDelta { index, delta });
                }
                self.open.insert(index, block);
            }
            "content_block_delta" => {
                if self.reason.is_some() {
                    return Err(protocol());
                }
                let index = value["index"]
                    .as_u64()
                    .and_then(|i| usize::try_from(i).ok())
                    .ok_or_else(protocol)?;
                let block = self.open.get_mut(&index).ok_or_else(protocol)?;
                let delta = &value["delta"];
                let string =
                    |key: &str| delta[key].as_str().map(str::to_owned).ok_or_else(protocol);
                let delta = match (block.kind, delta["type"].as_str()) {
                    (BlockKind::Text, Some("text_delta")) => {
                        Some(ContentDelta::Text(string("text")?))
                    }
                    (BlockKind::Thinking, Some("thinking_delta")) => {
                        Some(ContentDelta::Thinking(string("thinking")?))
                    }
                    (BlockKind::Thinking, Some("signature_delta")) => {
                        let signature = string("signature")?;
                        match &mut block.replay {
                            Some(ReplayMetadata::AnthropicSignature(s)) => s.push_str(&signature),
                            None => {
                                block.replay = Some(ReplayMetadata::AnthropicSignature(signature))
                            }
                            _ => return Err(protocol()),
                        }
                        None
                    }
                    (BlockKind::ToolCall, Some("input_json_delta")) if !block.initial_input => {
                        let arguments = string("partial_json")?;
                        block.arguments_received |= !arguments.is_empty();
                        Some(ContentDelta::ToolCall {
                            id: String::new(),
                            name: String::new(),
                            arguments,
                        })
                    }
                    _ => return Err(protocol()),
                };
                if let Some(delta) = delta {
                    events.push(E::BlockDelta { index, delta });
                }
            }
            "content_block_stop" => {
                let index = value["index"]
                    .as_u64()
                    .and_then(|i| usize::try_from(i).ok())
                    .ok_or_else(protocol)?;
                let block = self.open.remove(&index).ok_or_else(protocol)?;
                if block.kind == BlockKind::ToolCall
                    && !block.initial_input
                    && !block.arguments_received
                {
                    events.push(E::BlockDelta {
                        index,
                        delta: ContentDelta::ToolCall {
                            id: String::new(),
                            name: String::new(),
                            arguments: "{}".into(),
                        },
                    });
                }
                events.push(E::BlockEnd {
                    index,
                    replay: block.replay,
                });
            }
            "message_delta" => {
                if self.reason.is_some() || !self.open.is_empty() {
                    return Err(protocol());
                }
                let reason = value["delta"]["stop_reason"]
                    .as_str()
                    .ok_or_else(protocol)?;
                self.reason = Some(match reason {
                    "end_turn" | "stop_sequence" => StopReason::Stop,
                    "max_tokens" => StopReason::Length,
                    "tool_use" => StopReason::ToolUse,
                    "refusal" => StopReason::ContentFilter,
                    other => StopReason::Other(other.into()),
                });
                self.usage(&value["usage"])?;
                events.push(E::Usage(self.usage.clone()));
            }
            "message_stop" => {
                if !self.open.is_empty() {
                    return Err(protocol());
                }
                events.push(E::Done {
                    reason: self.reason.take().ok_or_else(protocol)?,
                });
            }
            _ => return Err(protocol()),
        }
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> Vec<Value> {
        vec![
            json!({"type":"message_start","message":{"role":"assistant","content":[],"usage":{"input_tokens":3,"cache_read_input_tokens":2,"cache_creation_input_tokens":1,"output_tokens":0}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"thought"}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"signed"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"content_block_start","index":1,"content_block":{"type":"redacted_thinking","data":"opaque"}}),
            json!({"type":"content_block_stop","index":1}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":4}}),
            json!({"type":"message_stop"}),
        ]
    }
    fn sse(events: &[Value]) -> String {
        events
            .iter()
            .map(|v| format!("event: {}\ndata: {v}\n\n", v["type"].as_str().unwrap()))
            .collect()
    }
    #[tokio::test]
    async fn signatures_redacted_data_and_usage_survive_the_full_stream_path() {
        let request = super::super::test_request(ApiKind::AnthropicMessages);
        let message =
            super::super::parse_fixture(MessagesParser::default(), &request, &sse(&fixture()))
                .await
                .unwrap();
        assert_eq!(message.content.len(), 2);
        assert_eq!(message.usage.total_tokens(), Some(10));
        assert_eq!(message.usage.cache_read_tokens, Some(2));
        assert!(
            matches!(&message.content[0], AssistantContent::Thinking(t) if t.text == "thought" && t.replay == Some(ReplayMetadata::AnthropicSignature("signed".into())))
        );
        assert_eq!(
            message.content[1],
            AssistantContent::RedactedThinking(ReplayMetadata::AnthropicRedacted("opaque".into()))
        );
    }
    #[tokio::test]
    async fn rejects_incomplete_and_out_of_order_vendor_events() {
        let request = super::super::test_request(ApiKind::AnthropicMessages);
        let events = fixture();
        for case in [
            vec![events[0].clone(), events[1].clone(), events[7].clone()],
            vec![events[0].clone(), events[7].clone()],
            vec![events[0].clone(), events[0].clone()],
            vec![events[0].clone(), events[2].clone()],
            events[..events.len() - 1].to_vec(),
        ] {
            assert!(
                super::super::parse_fixture(MessagesParser::default(), &request, &sse(&case))
                    .await
                    .is_err()
            );
        }
    }
    #[tokio::test]
    async fn tool_input_handles_empty_objects_and_fragmented_json_but_rejects_arrays() {
        for arguments in [None, Some("{\"value\":1}"), Some("[]")] {
            let request = super::super::test_request(ApiKind::AnthropicMessages);
            let mut events = vec![
                fixture()[0].clone(),
                json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"call_1","name":"echo","input":{}}}),
            ];
            if let Some(arguments) = arguments {
                for c in arguments.chars() {
                    events.push(json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":c.to_string()}}));
                }
            }
            events.extend([json!({"type":"content_block_stop","index":0}), json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":3}}), json!({"type":"message_stop"})]);
            let result =
                super::super::parse_fixture(MessagesParser::default(), &request, &sse(&events))
                    .await;
            if arguments == Some("[]") {
                assert_eq!(
                    result.unwrap_err().kind(),
                    crate::error::StreamErrorKind::InvalidJson
                );
            } else {
                let message = result.unwrap();
                let AssistantContent::ToolCall(t) = &message.content[0] else {
                    panic!()
                };
                assert_eq!(t.arguments.len(), usize::from(arguments.is_some()));
            }
        }
    }
    #[test]
    fn input_tokens_computes_when_cache_fields_are_omitted_and_accumulates_subtotals() {
        let mut parser = MessagesParser::default();
        // Output-only snapshot before message_start keeps input_tokens as None.
        parser.usage(&json!({"output_tokens": 2})).unwrap();
        assert_eq!(parser.usage.input_tokens, None);

        // Omitted cache_read / cache_creation fields still produce exact input_tokens.
        parser
            .usage(&json!({"input_tokens": 3, "output_tokens": 0}))
            .unwrap();
        assert_eq!(parser.usage.input_tokens, Some(3));
        assert_eq!(parser.usage.cache_read_tokens, None);
        assert_eq!(parser.usage.cache_write_tokens, None);

        // Subsequent cache subtotals add cleanly onto ordinary_input.
        parser
            .usage(&json!({"cache_read_input_tokens": 2, "cache_creation_input_tokens": 1}))
            .unwrap();
        assert_eq!(parser.usage.input_tokens, Some(6));

        parser
            .usage(&json!({"input_tokens": 4, "output_tokens": 5}))
            .unwrap();
        assert_eq!(parser.usage.input_tokens, Some(7));
        assert_eq!(parser.usage.total_tokens(), Some(12));
        assert!(parser.usage(&json!({"input_tokens": -1})).is_err());
        assert!(
            parser
                .usage(&json!({"input_tokens": u64::MAX, "cache_read_input_tokens": 1}))
                .is_err()
        );
    }

    #[tokio::test]
    async fn anthropic_encoding_supports_three_cache_breakpoints_context_editing_and_sse_overflow()
    {
        let mut request = super::super::test_request(ApiKind::AnthropicMessages);
        request.context.system = vec![
            crate::SystemBlock::new("Base behavioral rules"),
            crate::SystemBlock::new(""),
            crate::SystemBlock::new("Skills catalog").with_cache_breakpoint(true),
        ];
        request.context.tools = vec![
            crate::Tool {
                name: "bash".into(),
                description: "Run command".into(),
                parameters: json!({"type": "object", "required": ["cmd"]}),
            },
            crate::Tool {
                name: "read".into(),
                description: "Read file".into(),
                parameters: serde_json::from_str(
                    r#"{"required":["path"],"properties":{"path":{"type":"string"}},"type":"object"}"#,
                )
                .unwrap(),
            },
        ];
        request.context.cache = crate::CacheHints {
            cache_breakpoints: true,
            prompt_cache_key: Some("ignored-by-anthropic".into()),
            anthropic_context_editing: Some(crate::AnthropicContextEditing {
                trigger_input_tokens: 111_675,
                keep_tool_uses: 6,
                clear_at_least_tokens: 20_000,
                keep_thinking_turns: 2,
            }),
        };
        // User message followed by an assistant message that has ONLY thinking blocks:
        // breakpoint 3 must walk back to the last non-thinking block (the user text block)!
        request.context.messages = vec![
            Message::User(UserMessage {
                content: vec![
                    UserContent::Text("env".into()),
                    UserContent::Text("question".into()),
                ],
            }),
            Message::Assistant(AssistantMessage {
                origin: request.origin.clone(),
                content: vec![AssistantContent::Thinking(ThinkingContent {
                    text: "pondering".into(),
                    replay: Some(ReplayMetadata::AnthropicSignature("sig".into())),
                })],
                usage: Usage::default(),
                stop_reason: StopReason::Stop,
            }),
        ];

        let body = encode(&request);
        // Breakpoint 1: system blocks (empty skipped, breakpoint on last non-empty block)
        let sys = body["system"].as_array().unwrap();
        assert_eq!(sys.len(), 2);
        assert!(sys[0].get("cache_control").is_none());
        assert_eq!(sys[1]["cache_control"], json!({"type": "ephemeral"}));

        // Breakpoint 2: last tool only + canonicalized input_schema keys
        let tools = body["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 2);
        assert!(tools[0].get("cache_control").is_none());
        assert_eq!(tools[1]["cache_control"], json!({"type": "ephemeral"}));
        let schema_keys: Vec<&str> = tools[1]["input_schema"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(schema_keys, vec!["properties", "required", "type"]);

        // Breakpoint 3: skipped thinking-only final message and attached to user's second text block
        assert!(
            body["messages"][1]["content"][0]
                .get("cache_control")
                .is_none()
        );
        assert!(
            body["messages"][0]["content"][0]
                .get("cache_control")
                .is_none()
        );
        assert_eq!(
            body["messages"][0]["content"][1]["cache_control"],
            json!({"type": "ephemeral"})
        );

        // Server-side context editing
        assert_eq!(
            body["context_management"],
            json!({
                "edits": [
                    {
                        "type": "clear_tool_uses_20250919",
                        "trigger": { "type": "input_tokens", "value": 111_675 },
                        "keep": { "type": "tool_uses", "value": 6 },
                        "clear_at_least": { "type": "input_tokens", "value": 20_000 }
                    },
                    {
                        "type": "clear_thinking_20251015",
                        "keep": { "type": "thinking_turns", "value": 2 }
                    }
                ]
            })
        );

        // Empty system omits "system" field completely
        let empty_sys_req = super::super::test_request(ApiKind::AnthropicMessages);
        assert!(encode(&empty_sys_req).get("system").is_none());

        // SSE error event classifies prompt-too-long as ContextOverflow
        let overflow_sse = "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"invalid_request_error\",\"message\":\"prompt is too long: 210000 tokens > 200000 maximum\"}}\n\n";
        let err = super::super::parse_fixture(MessagesParser::default(), &request, overflow_sse)
            .await
            .unwrap_err();
        assert_eq!(err.kind(), crate::error::StreamErrorKind::ContextOverflow);
    }
    #[test]
    fn encoding_retains_replay_data_merges_tool_results_and_uses_declared_output_limit() {
        let mut request = super::super::test_request(ApiKind::AnthropicMessages);
        request
            .context
            .messages
            .push(Message::Assistant(AssistantMessage {
                origin: request.origin.clone(),
                content: vec![
                    AssistantContent::Thinking(ThinkingContent {
                        text: String::new(),
                        replay: Some(ReplayMetadata::AnthropicSignature("signed".into())),
                    }),
                    AssistantContent::RedactedThinking(ReplayMetadata::AnthropicRedacted(
                        "opaque".into(),
                    )),
                ],
                usage: Usage::default(),
                stop_reason: StopReason::ToolUse,
            }));
        for id in ["a", "b"] {
            request
                .context
                .messages
                .push(Message::ToolResult(ToolResultMessage {
                    tool_call_id: id.into(),
                    content: "result".into(),
                    is_error: true,
                }));
        }
        let body = encode(&request);
        assert_eq!(body["max_tokens"], 128);
        assert_eq!(body["messages"][0]["content"][0]["signature"], "signed");
        assert_eq!(body["messages"][0]["content"][1]["data"], "opaque");
        assert_eq!(body["messages"][1]["content"].as_array().unwrap().len(), 2);
        assert_eq!(body["messages"][1]["content"][0]["is_error"], true);
    }
    #[test]
    fn reasoning_maps_to_thinking_budget_and_validates_anthropic_constraints() {
        for (level, budget) in [
            (ReasoningLevel::Low, THINKING_BUDGET_LOW),
            (ReasoningLevel::Medium, THINKING_BUDGET_MEDIUM),
            (ReasoningLevel::High, THINKING_BUDGET_HIGH),
        ] {
            let mut request = super::super::test_request(ApiKind::AnthropicMessages);
            request.model.capabilities.reasoning = true;
            request.model.max_output_tokens = Some(budget + 1024);
            request.options.reasoning = Some(level);
            let body = encode(&request);
            assert_eq!(
                body["thinking"],
                json!({"type": "enabled", "budget_tokens": budget})
            );
            assert!(validate_reasoning(budget + 1, &request.options).is_ok());
            assert!(matches!(
                validate_reasoning(budget, &request.options),
                Err(RequestError::Invalid(_))
            ));
        }

        let valid_temp = RequestOptions {
            reasoning: Some(ReasoningLevel::Low),
            temperature: Some(1.0),
            ..Default::default()
        };
        assert!(validate_reasoning(2_048, &valid_temp).is_ok());

        let invalid_temp = RequestOptions {
            reasoning: Some(ReasoningLevel::Low),
            temperature: Some(0.7),
            ..Default::default()
        };
        assert!(matches!(
            validate_reasoning(2_048, &invalid_temp),
            Err(RequestError::Invalid(_))
        ));
    }
}
