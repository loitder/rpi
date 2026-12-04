use super::{AdapterEvent, BlockKind, ContentDelta, StreamEvent};
use crate::{
    error::{GenerationError, StreamErrorKind as K},
    message::*,
    request::ResourceLimits,
    usage::Usage,
};
#[derive(Debug)]
pub(super) struct Accumulator {
    pub partial: PartialAssistantMessage,
    started: bool,
    limits: ResourceLimits,
    bytes: usize,
}
impl Accumulator {
    pub fn new(origin: MessageOrigin, limits: ResourceLimits) -> Self {
        Self {
            partial: PartialAssistantMessage {
                origin,
                blocks: vec![],
                usage: Usage::default(),
            },
            started: false,
            limits,
            bytes: 0,
        }
    }
    fn fail() -> GenerationError {
        GenerationError::new(K::Protocol)
    }
    fn reserve(&mut self, size: usize) -> Result<(), GenerationError> {
        self.bytes = self
            .bytes
            .checked_add(size)
            .filter(|n| *n <= self.limits.max_response_bytes)
            .ok_or_else(|| GenerationError::new(K::ResourceLimit))?;
        Ok(())
    }
    pub fn accept(&mut self, event: AdapterEvent) -> Result<StreamEvent, GenerationError> {
        if let AdapterEvent::Start { origin } = event {
            if self.started || origin != self.partial.origin {
                return Err(Self::fail());
            }
            self.started = true;
            return Ok(StreamEvent::Start { origin });
        }
        if !self.started {
            return Err(Self::fail());
        }
        match event {
            AdapterEvent::Start { .. } => Err(Self::fail()),
            AdapterEvent::BlockStart { index, kind } => {
                if index != self.partial.blocks.len() {
                    return Err(Self::fail());
                }
                if index >= self.limits.max_blocks {
                    return Err(GenerationError::new(K::ResourceLimit));
                }
                let content = match kind {
                    BlockKind::Text => DraftContent::Text {
                        text: String::new(),
                    },
                    BlockKind::Thinking => DraftContent::Thinking {
                        text: String::new(),
                    },
                    BlockKind::RedactedThinking => DraftContent::RedactedThinking,
                    BlockKind::ToolCall => DraftContent::ToolCall {
                        id: String::new(),
                        name: String::new(),
                        arguments: String::new(),
                    },
                };
                self.partial.blocks.push(PartialBlock {
                    index,
                    content: PartialBlockContent::Open(content),
                });
                Ok(StreamEvent::BlockStart { index, kind })
            }
            AdapterEvent::BlockDelta { index, delta } => {
                let size = match &delta {
                    ContentDelta::Text(s) | ContentDelta::Thinking(s) => s.len(),
                    ContentDelta::ToolCall {
                        id,
                        name,
                        arguments,
                    } => id
                        .len()
                        .saturating_add(name.len())
                        .saturating_add(arguments.len()),
                };
                self.reserve(size)?;
                let Some(PartialBlock {
                    content: PartialBlockContent::Open(content),
                    ..
                }) = self.partial.blocks.get_mut(index)
                else {
                    return Err(Self::fail());
                };
                match (content, &delta) {
                    (DraftContent::Text { text }, ContentDelta::Text(s))
                    | (DraftContent::Thinking { text }, ContentDelta::Thinking(s)) => {
                        text.push_str(s)
                    }
                    (
                        DraftContent::ToolCall {
                            id,
                            name,
                            arguments,
                        },
                        ContentDelta::ToolCall {
                            id: i,
                            name: n,
                            arguments: a,
                        },
                    ) => {
                        if arguments.len().saturating_add(a.len())
                            > self.limits.max_tool_arguments_bytes
                        {
                            return Err(GenerationError::new(K::ResourceLimit));
                        }
                        id.push_str(i);
                        name.push_str(n);
                        arguments.push_str(a);
                    }
                    _ => return Err(Self::fail()),
                }
                Ok(StreamEvent::BlockDelta { index, delta })
            }
            AdapterEvent::BlockEnd { index, replay } => {
                if let Some(replay) = &replay {
                    let size = match replay {
                        ReplayMetadata::AnthropicSignature(s)
                        | ReplayMetadata::AnthropicRedacted(s) => s.len(),
                    };
                    self.reserve(size)?;
                }
                let Some(PartialBlock {
                    content: PartialBlockContent::Open(draft),
                    ..
                }) = self.partial.blocks.get(index)
                else {
                    return Err(Self::fail());
                };
                let block = match (draft, replay) {
                    (DraftContent::Text { text }, None) => AssistantContent::Text(text.clone()),
                    (
                        DraftContent::Thinking { text },
                        replay @ (None | Some(ReplayMetadata::AnthropicSignature(_))),
                    ) => AssistantContent::Thinking(ThinkingContent {
                        text: text.clone(),
                        replay,
                    }),
                    (
                        DraftContent::RedactedThinking,
                        Some(data @ ReplayMetadata::AnthropicRedacted(_)),
                    ) => AssistantContent::RedactedThinking(data),
                    (
                        DraftContent::ToolCall {
                            id,
                            name,
                            arguments,
                        },
                        None,
                    ) => {
                        if id.is_empty() || name.is_empty() {
                            return Err(Self::fail());
                        }
                        let value: serde_json::Value = serde_json::from_str(arguments)
                            .map_err(|e| GenerationError::caused(K::InvalidJson, e))?;
                        let serde_json::Value::Object(arguments) = value else {
                            return Err(GenerationError::new(K::InvalidJson));
                        };
                        if self.partial.blocks.iter().any(|b| matches!(&b.content, PartialBlockContent::Closed(AssistantContent::ToolCall(t)) if t.id == *id)) { return Err(Self::fail()); }
                        AssistantContent::ToolCall(ToolCall {
                            id: id.clone(),
                            name: name.clone(),
                            arguments,
                        })
                    }
                    _ => return Err(Self::fail()),
                };
                self.partial.blocks[index].content = PartialBlockContent::Closed(block.clone());
                Ok(StreamEvent::BlockEnd { index, block })
            }
            AdapterEvent::Usage(usage) => {
                self.partial.usage = usage.clone();
                Ok(StreamEvent::Usage(usage))
            }
            AdapterEvent::Done { reason } => {
                if self
                    .partial
                    .blocks
                    .iter()
                    .any(|b| matches!(b.content, PartialBlockContent::Open(_)))
                {
                    return Err(Self::fail());
                }
                Ok(StreamEvent::Done { reason })
            }
        }
    }
    pub fn complete(&self, reason: StopReason) -> AssistantMessage {
        AssistantMessage {
            origin: self.partial.origin.clone(),
            usage: self.partial.usage.clone(),
            stop_reason: reason,
            content: self
                .partial
                .blocks
                .iter()
                .filter_map(|b| match &b.content {
                    PartialBlockContent::Closed(content) => Some(content.clone()),
                    _ => None,
                })
                .collect(),
        }
    }
}
