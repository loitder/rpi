//! Streaming event adapter translating `rpi-agent` events into `rpi-protocol` `ServerEventPayload`s
//! and coordinating durable step boundaries with the session owner.
use crate::{
    context::{canonical_model_id, protocol_usage},
    error::sanitize_stream_error,
    execution::{RunPort, StepEndReport},
};
use rpi_agent::{AgentEvent, AgentState, BoxFuture, EventSink, StepOutcome, SubscriberError};
use rpi_ai::{AssistantContent, BlockKind, ContentDelta, StopReason, StreamEvent};
use rpi_protocol::{
    Item, ItemDelta, ItemId, ItemStatus, MessagePhase, RunId, ServerEventPayload, SessionId,
    StepFinishReason, StepStatus, Timestamp, ToolOrigin, Usage,
};
use rpi_session::item_id_for_number;
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};
use tokio::sync::broadcast;

#[derive(Debug, Clone)]
pub(crate) struct StreamingBlock {
    pub index: usize,
    pub item_id: ItemId,
    pub call_id: String,
    pub tool_name: String,
    pub started_emitted: bool,
}

#[derive(Debug, Default)]
pub(crate) struct StreamingState {
    pub current_step_index: usize,
    pub blocks: Vec<StreamingBlock>,
    pub call_item_ids: BTreeMap<String, ItemId>,
    pub started_tool_calls: BTreeMap<String, bool>,
    pub step_started_at: Option<Instant>,
    pub model_ended_at: Option<Instant>,
    pub tool_started_at: Option<Instant>,
    pub tool_ended_at: Option<Instant>,
}

impl StreamingState {
    pub fn reset_attempt(&mut self) {
        self.blocks.clear();
        self.step_started_at = Some(Instant::now());
        self.model_ended_at = None;
        self.tool_started_at = None;
        self.tool_ended_at = None;
    }

    pub fn take_step_durations(&mut self) -> (Option<u64>, Option<u64>) {
        let now = Instant::now();
        let model_ms = self.step_started_at.take().map(|start| {
            let end = self.model_ended_at.take().unwrap_or(now);
            u64::try_from(end.saturating_duration_since(start).as_millis()).unwrap_or(u64::MAX)
        });
        let tool_ms = self.tool_started_at.take().map(|start| {
            let end = self.tool_ended_at.take().unwrap_or(now);
            u64::try_from(end.saturating_duration_since(start).as_millis()).unwrap_or(u64::MAX)
        });
        (model_ms, tool_ms)
    }

    pub fn take_block_item_ids(&mut self) -> Vec<ItemId> {
        let mut blocks = std::mem::take(&mut self.blocks);
        blocks.sort_by_key(|b| b.index);
        for block in &blocks {
            if !block.call_id.is_empty() {
                self.call_item_ids
                    .insert(block.call_id.clone(), block.item_id.clone());
                if block.started_emitted {
                    self.started_tool_calls.insert(block.call_id.clone(), true);
                }
            }
        }
        blocks.into_iter().map(|b| b.item_id).collect()
    }

    pub fn take_tool_started(&mut self, call_id: &str) -> bool {
        self.started_tool_calls.remove(call_id).unwrap_or(false)
    }
}

#[derive(Debug)]
pub(crate) struct DisplayAdapter {
    pub events: broadcast::Sender<ServerEventPayload>,
    pub port: RunPort,
    pub session_id: SessionId,
    pub run_id: RunId,
    pub item_id_seq: Arc<AtomicU64>,
    pub streaming: Arc<Mutex<StreamingState>>,
    pub tool_origins: BTreeMap<String, ToolOrigin>,
}

impl DisplayAdapter {
    fn next_item_id(&self) -> ItemId {
        let n = self.item_id_seq.fetch_add(1, Ordering::SeqCst);
        item_id_for_number(n)
    }

    fn origin_for_tool(&self, name: &str) -> ToolOrigin {
        self.tool_origins
            .get(name)
            .cloned()
            .unwrap_or(ToolOrigin::Dynamic)
    }

    fn emit(&self, payload: ServerEventPayload) {
        let _ = self.events.send(payload);
    }
}

impl EventSink for DisplayAdapter {
    fn on_event<'a>(
        &'a self,
        event: &'a AgentEvent,
        state: &'a AgentState,
    ) -> BoxFuture<'a, Result<(), SubscriberError>> {
        Box::pin(async move {
            match event {
                AgentEvent::StepStart { step_index } => {
                    {
                        let mut guard = self.streaming.lock().expect("streaming lock poisoned");
                        guard.current_step_index = *step_index;
                        guard.reset_attempt();
                    }
                    self.port
                        .step_started(*step_index, canonical_model_id(state.model()))
                        .await
                        .map_err(|err| SubscriberError::new(err.to_string()).with_source(err))?;
                }
                AgentEvent::StepRetry {
                    step_index,
                    attempt,
                    error,
                } => {
                    {
                        let mut guard = self.streaming.lock().expect("streaming lock poisoned");
                        guard.reset_attempt();
                    }
                    self.port
                        .step_retrying(*step_index, *attempt, sanitize_stream_error(error))
                        .await
                        .map_err(|err| SubscriberError::new(err.to_string()).with_source(err))?;
                }
                AgentEvent::StepEnd {
                    step_index,
                    outcome,
                } => {
                    let (model_duration_ms, tool_duration_ms) = {
                        let mut guard = self.streaming.lock().expect("streaming lock poisoned");
                        guard.take_step_durations()
                    };
                    let report = match outcome {
                        StepOutcome::Completed {
                            assistant,
                            tool_results,
                        } => {
                            let finish_reason = if !tool_results.is_empty()
                                || assistant.stop_reason == StopReason::ToolUse
                            {
                                StepFinishReason::ToolCalls
                            } else if assistant.stop_reason == StopReason::Length {
                                StepFinishReason::MaxTokens
                            } else {
                                StepFinishReason::Stop
                            };
                            StepEndReport {
                                step_index: *step_index,
                                status: StepStatus::Completed,
                                finish_reason,
                                usage: protocol_usage(&assistant.usage),
                                may_retry: false,
                                model_duration_ms,
                                tool_duration_ms,
                            }
                        }
                        StepOutcome::Cancelled { .. } => StepEndReport {
                            step_index: *step_index,
                            status: StepStatus::Cancelled,
                            finish_reason: StepFinishReason::Cancelled,
                            usage: Usage::default(),
                            may_retry: false,
                            model_duration_ms,
                            tool_duration_ms,
                        },
                        StepOutcome::Failed(err) => {
                            let may_retry =
                                matches!(err.kind(), rpi_agent::AgentErrorKind::Stream(_));
                            StepEndReport {
                                step_index: *step_index,
                                status: StepStatus::Failed,
                                finish_reason: StepFinishReason::Error,
                                usage: Usage::default(),
                                may_retry,
                                model_duration_ms,
                                tool_duration_ms,
                            }
                        }
                        _ => StepEndReport {
                            step_index: *step_index,
                            status: StepStatus::Failed,
                            finish_reason: StepFinishReason::Error,
                            usage: Usage::default(),
                            may_retry: false,
                            model_duration_ms,
                            tool_duration_ms,
                        },
                    };
                    self.port
                        .step_ended(report)
                        .await
                        .map_err(|err| SubscriberError::new(err.to_string()).with_source(err))?;
                }
                AgentEvent::MessageUpdate(StreamEvent::BlockStart { index, kind }) => {
                    let item_id = self.next_item_id();
                    let created_at = Timestamp::now_utc();
                    let step_index = {
                        let mut guard = self.streaming.lock().expect("streaming lock poisoned");
                        let step = guard.current_step_index.max(1);
                        let started_emitted = !matches!(kind, BlockKind::ToolCall);
                        guard.blocks.push(StreamingBlock {
                            index: *index,
                            item_id: item_id.clone(),
                            call_id: String::new(),
                            tool_name: String::new(),
                            started_emitted,
                        });
                        step
                    };
                    match kind {
                        BlockKind::Text => {
                            self.emit(ServerEventPayload::ItemStarted {
                                run_id: self.run_id.clone(),
                                step_index,
                                item: Box::new(Item::AssistantMessage {
                                    id: item_id,
                                    session_id: self.session_id.clone(),
                                    run_id: Some(self.run_id.clone()),
                                    step_index: Some(step_index),
                                    status: ItemStatus::InProgress,
                                    phase: MessagePhase::Final,
                                    content: Vec::new(),
                                    created_at,
                                }),
                            });
                        }
                        BlockKind::Thinking => {
                            self.emit(ServerEventPayload::ItemStarted {
                                run_id: self.run_id.clone(),
                                step_index,
                                item: Box::new(Item::Reasoning {
                                    id: item_id,
                                    session_id: self.session_id.clone(),
                                    run_id: Some(self.run_id.clone()),
                                    step_index: Some(step_index),
                                    status: ItemStatus::InProgress,
                                    summary: None,
                                    text: Some(String::new()),
                                    redacted: Some(false),
                                    created_at,
                                }),
                            });
                        }
                        BlockKind::RedactedThinking => {
                            self.emit(ServerEventPayload::ItemStarted {
                                run_id: self.run_id.clone(),
                                step_index,
                                item: Box::new(Item::Reasoning {
                                    id: item_id,
                                    session_id: self.session_id.clone(),
                                    run_id: Some(self.run_id.clone()),
                                    step_index: Some(step_index),
                                    status: ItemStatus::InProgress,
                                    summary: None,
                                    text: None,
                                    redacted: Some(true),
                                    created_at,
                                }),
                            });
                        }
                        BlockKind::ToolCall => {
                            // Wait until call_id and tool_name arrive in BlockDelta or BlockEnd.
                        }
                    }
                }
                AgentEvent::MessageUpdate(StreamEvent::BlockDelta { index, delta }) => {
                    let mut to_emit: Vec<ServerEventPayload> = Vec::new();
                    {
                        let mut guard = self.streaming.lock().expect("streaming lock poisoned");
                        let step_index = guard.current_step_index.max(1);
                        if let Some(block) = guard.blocks.iter_mut().find(|b| b.index == *index) {
                            match delta {
                                ContentDelta::Text(text) => {
                                    if !text.is_empty() {
                                        to_emit.push(ServerEventPayload::ItemDelta {
                                            run_id: self.run_id.clone(),
                                            step_index,
                                            item_id: block.item_id.clone(),
                                            delta: ItemDelta::TextDelta { text: text.clone() },
                                        });
                                    }
                                }
                                ContentDelta::Thinking(text) => {
                                    if !text.is_empty() {
                                        to_emit.push(ServerEventPayload::ItemDelta {
                                            run_id: self.run_id.clone(),
                                            step_index,
                                            item_id: block.item_id.clone(),
                                            delta: ItemDelta::ReasoningDelta { text: text.clone() },
                                        });
                                    }
                                }
                                ContentDelta::ToolCall {
                                    id,
                                    name,
                                    arguments,
                                } => {
                                    block.call_id.push_str(id);
                                    block.tool_name.push_str(name);
                                    if !block.started_emitted
                                        && !block.call_id.is_empty()
                                        && !block.tool_name.is_empty()
                                    {
                                        block.started_emitted = true;
                                        let origin = self.origin_for_tool(&block.tool_name);
                                        to_emit.push(ServerEventPayload::ItemStarted {
                                            run_id: self.run_id.clone(),
                                            step_index,
                                            item: Box::new(Item::ToolCall {
                                                id: block.item_id.clone(),
                                                session_id: self.session_id.clone(),
                                                run_id: Some(self.run_id.clone()),
                                                step_index: Some(step_index),
                                                status: ItemStatus::InProgress,
                                                call_id: block.call_id.clone(),
                                                tool_name: block.tool_name.clone(),
                                                origin,
                                                arguments: serde_json::Map::new(),
                                                output: None,
                                                artifact_id: None,
                                                metadata: None,
                                                is_error: None,
                                                approval_id: None,
                                                approval_outcome: None,
                                                created_at: Timestamp::now_utc(),
                                            }),
                                        });
                                    }
                                    if !arguments.is_empty() {
                                        to_emit.push(ServerEventPayload::ItemDelta {
                                            run_id: self.run_id.clone(),
                                            step_index,
                                            item_id: block.item_id.clone(),
                                            delta: ItemDelta::ToolArgumentsDelta {
                                                text: arguments.clone(),
                                            },
                                        });
                                    }
                                }
                            }
                        }
                    }
                    for payload in to_emit {
                        self.emit(payload);
                    }
                }
                AgentEvent::MessageUpdate(StreamEvent::BlockEnd {
                    index,
                    block: AssistantContent::ToolCall(call),
                }) => {
                    let maybe_start = {
                        let mut guard = self.streaming.lock().expect("streaming lock poisoned");
                        let step_index = guard.current_step_index.max(1);
                        if let Some(sb) = guard.blocks.iter_mut().find(|b| b.index == *index) {
                            sb.call_id = call.id.clone();
                            sb.tool_name = call.name.clone();
                            if !sb.started_emitted {
                                sb.started_emitted = true;
                                let origin = self.origin_for_tool(&call.name);
                                Some(ServerEventPayload::ItemStarted {
                                    run_id: self.run_id.clone(),
                                    step_index,
                                    item: Box::new(Item::ToolCall {
                                        id: sb.item_id.clone(),
                                        session_id: self.session_id.clone(),
                                        run_id: Some(self.run_id.clone()),
                                        step_index: Some(step_index),
                                        status: ItemStatus::InProgress,
                                        call_id: call.id.clone(),
                                        tool_name: call.name.clone(),
                                        origin,
                                        arguments: call.arguments.clone(),
                                        output: None,
                                        artifact_id: None,
                                        metadata: None,
                                        is_error: None,
                                        approval_id: None,
                                        approval_outcome: None,
                                        created_at: Timestamp::now_utc(),
                                    }),
                                })
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    };
                    if let Some(payload) = maybe_start {
                        self.emit(payload);
                    }
                }
                AgentEvent::MessageEnd(rpi_agent::AgentMessage::Model(
                    rpi_ai::Message::Assistant(_),
                )) => {
                    let mut guard = self.streaming.lock().expect("streaming lock poisoned");
                    guard.model_ended_at = Some(Instant::now());
                }
                AgentEvent::ToolExecutionStart { .. } => {
                    let mut guard = self.streaming.lock().expect("streaming lock poisoned");
                    let now = Instant::now();
                    guard.model_ended_at.get_or_insert(now);
                    guard.tool_started_at.get_or_insert(now);
                }
                AgentEvent::ToolExecutionEnd { .. } => {
                    let mut guard = self.streaming.lock().expect("streaming lock poisoned");
                    guard.tool_ended_at = Some(Instant::now());
                }
                AgentEvent::ToolExecutionUpdate { call, update } => {
                    let (step_index, item_id) = {
                        let guard = self.streaming.lock().expect("streaming lock poisoned");
                        (
                            guard.current_step_index.max(1),
                            guard.call_item_ids.get(&call.id).cloned(),
                        )
                    };
                    if let Some(item_id) = item_id {
                        self.emit(ServerEventPayload::ItemDelta {
                            run_id: self.run_id.clone(),
                            step_index,
                            item_id,
                            delta: ItemDelta::ToolOutputDelta {
                                update: update.clone(),
                            },
                        });
                    }
                }
                _ => {}
            }
            Ok(())
        })
    }
}
