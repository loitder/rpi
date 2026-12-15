//! 最终回答写入 stdout；可选的 event / hook 诊断写入 stderr。
use rpi_agent::{
    AgentEvent, AgentMessage, AgentState, BoxFuture, EventSink, LoopOutcome, MessageStart,
    RunResult, StepOutcome, SubscriberError,
};
use rpi_ai::{AssistantMessage, ContentDelta, Message, StopReason, StreamEvent};
use std::{
    fmt,
    io::{self, IsTerminal, Write},
};

// 只给 event / hook 标签着色；重定向日志或设置 NO_COLOR 时保留纯文本。
fn label(text: &str, color: u8) -> String {
    if io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none() {
        format!("\x1b[1;{color}m{text}\x1b[0m")
    } else {
        text.into()
    }
}

fn message_kind(message: &AgentMessage) -> &str {
    match message {
        AgentMessage::Model(Message::User(_)) => "user",
        AgentMessage::Model(Message::Assistant(_)) => "assistant",
        AgentMessage::Model(Message::ToolResult(_)) => "tool_result",
        AgentMessage::Custom { .. } => "custom",
        _ => "unknown",
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Console {
    verbose: bool,
}

impl Console {
    pub fn new(verbose: bool) -> Self {
        Self { verbose }
    }

    pub fn hook(&self, name: &str, message: fmt::Arguments<'_>) {
        if self.verbose {
            eprintln!("{} {message}", label(&format!("[hook:{name}]"), 35));
        }
    }

    pub fn result(&self, result: &RunResult) -> io::Result<()> {
        write_answer(&result.new_messages, &mut io::stdout().lock())?;
        let assistant = last_assistant(&result.new_messages)?;
        if assistant.stop_reason == StopReason::Length {
            eprintln!("回答达到输出上限，可能不完整；可调大 agent.local.json 中的 max_tokens。");
        }
        if result.outcome != LoopOutcome::Completed {
            eprintln!(
                "Agent 提前结束：{:?}，以上为最后一步返回的正文。",
                result.outcome
            );
        }
        if self.verbose {
            eprintln!("[result] outcome: {:?}", result.outcome);
        }
        Ok(())
    }
}

fn last_assistant(messages: &[AgentMessage]) -> io::Result<&AssistantMessage> {
    messages
        .iter()
        .rev()
        .find_map(|message| match message {
            AgentMessage::Model(Message::Assistant(assistant)) => Some(assistant),
            _ => None,
        })
        .ok_or_else(|| io::Error::other("Agent 没有返回回答"))
}

fn write_answer(messages: &[AgentMessage], output: &mut impl Write) -> io::Result<()> {
    let assistant = last_assistant(messages)?;
    let text = assistant.text();
    if text.trim().is_empty() {
        let hint = if assistant.stop_reason == StopReason::Length {
            "；请调大 agent.local.json 中的 max_tokens 后重试"
        } else {
            "；可添加 --verbose 查看执行过程"
        };
        return Err(io::Error::other(format!(
            "Agent 最后一轮未返回可见正文（stop_reason={:?}）{hint}",
            assistant.stop_reason
        )));
    }
    writeln!(output, "{text}")
}

impl EventSink for Console {
    // Core 更新状态后 await 订阅者，因此这里可直接读取对应的最新状态。
    fn on_event<'a>(
        &'a self,
        event: &'a AgentEvent,
        state: &'a AgentState,
    ) -> BoxFuture<'a, Result<(), SubscriberError>> {
        Box::pin(async move {
            if !self.verbose {
                return Ok(());
            }
            match event {
                AgentEvent::RunStart => eprintln!(
                    "{} model={}",
                    label("[event:run:start]", 35),
                    state.model().key.id
                ),
                AgentEvent::StepStart { step_index } => {
                    eprintln!("{} step={step_index}", label("[event:step:start]", 34))
                }
                AgentEvent::StepRetry {
                    step_index,
                    attempt,
                    error,
                } => eprintln!(
                    "{} step={step_index} attempt={attempt} error={error}",
                    label("[event:step:retry]", 33)
                ),
                AgentEvent::StepEnd {
                    step_index,
                    outcome,
                } => {
                    let summary = match outcome {
                        StepOutcome::Completed {
                            assistant,
                            tool_results,
                        } => format!(
                            "step={step_index} reason={:?} tools={}",
                            assistant.stop_reason,
                            tool_results.len()
                        ),
                        StepOutcome::Failed(error) => format!("step={step_index} failed: {error}"),
                        StepOutcome::Cancelled { partial } => {
                            format!("step={step_index} cancelled: draft={}", partial.is_some())
                        }
                        _ => format!("step={step_index} unknown"),
                    };
                    let color = if matches!(outcome, StepOutcome::Failed(_)) {
                        31
                    } else {
                        34
                    };
                    eprintln!("{} {summary}", label("[event:step:end]", color));
                }
                AgentEvent::MessageStart(start) => {
                    let kind = match start {
                        MessageStart::Assistant => "assistant",
                        MessageStart::Complete(message) => message_kind(message),
                        _ => "unknown",
                    };
                    eprintln!("{} {kind}", label("[event:message:start]", 36));
                }
                AgentEvent::MessageUpdate(update) => {
                    // 诊断仅记录元信息，正文统一由最终提交的消息输出。
                    let summary = match update {
                        StreamEvent::Start { origin } => format!("start model={}", origin.model),
                        StreamEvent::BlockStart { index, kind } => {
                            format!("block_start index={index} kind={kind:?}")
                        }
                        StreamEvent::BlockDelta { index, delta } => format!(
                            "block_delta index={index} kind={}",
                            match delta {
                                ContentDelta::Thinking(_) => "thinking",
                                ContentDelta::ToolCall { .. } => "tool_call",
                                ContentDelta::Text(_) => "text",
                            }
                        ),
                        StreamEvent::BlockEnd { index, .. } => {
                            format!("block_end index={index}")
                        }
                        StreamEvent::Usage(usage) => format!(
                            "usage input={:?} output={:?}",
                            usage.input_tokens, usage.output_tokens
                        ),
                        StreamEvent::Done { reason } => format!("done reason={reason:?}"),
                    };
                    eprintln!("{} {summary}", label("[event:message:update]", 90));
                }
                AgentEvent::MessageEnd(message) => {
                    eprintln!(
                        "{} {} history={}",
                        label("[event:message:end]", 36),
                        message_kind(message),
                        state.context().messages().len()
                    );
                }
                AgentEvent::MessageFailed(error) => {
                    eprintln!(
                        "{} {error} draft={}",
                        label("[event:message:failed]", 31),
                        error.partial().is_some()
                    );
                }
                AgentEvent::ToolExecutionStart(call) => eprintln!(
                    "{} {} {}",
                    label("[event:tool:start]", 34),
                    call.name,
                    serde_json::Value::Object(call.arguments.clone())
                ),
                AgentEvent::ToolExecutionUpdate { call, update } => {
                    eprintln!(
                        "{} {}: {update}",
                        label("[event:tool:progress]", 33),
                        call.name
                    )
                }
                AgentEvent::ToolExecutionEnd { call, result } => {
                    let label = if result.is_error {
                        label("[event:tool:error]", 31)
                    } else {
                        label("[event:tool:done]", 32)
                    };
                    eprintln!("{label} {}: details={:?}", call.name, result.details);
                }
                AgentEvent::RunEnd(result) => {
                    let summary = match result {
                        Ok(result) => format!(
                            "outcome={:?} steps={} new_messages={}",
                            result.outcome,
                            result.step_count,
                            result.new_messages.len()
                        ),
                        Err(error) => format!("failed: {error}"),
                    };
                    eprintln!(
                        "{} {summary} history={}",
                        label("[event:run:end]", if result.is_err() { 31 } else { 35 }),
                        state.context().messages().len()
                    );
                }
                _ => eprintln!("{}", label("[event:unknown]", 90)),
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rpi_ai::{AssistantContent, ToolResultMessage, message::ThinkingContent};

    fn assistant(content: Vec<AssistantContent>, reason: StopReason) -> AgentMessage {
        AgentMessage::Model(Message::Assistant(AssistantMessage {
            origin: rpi_ai::message::MessageOrigin {
                provider: "test".into(),
                api: rpi_ai::ApiKind::OpenAiChat,
                model: "test".into(),
                endpoint: "http://localhost/v1".into(),
            },
            content,
            usage: Default::default(),
            stop_reason: reason,
        }))
    }

    #[test]
    fn answer_uses_last_committed_assistant_and_only_visible_text() {
        let messages = vec![
            assistant(
                vec![AssistantContent::Text("我先查看文件".into())],
                StopReason::ToolUse,
            ),
            AgentMessage::Model(Message::ToolResult(ToolResultMessage {
                tool_call_id: "read".into(),
                content: "工具读取的原始内容".into(),
                is_error: false,
            })),
            assistant(
                vec![
                    AssistantContent::Thinking(ThinkingContent {
                        text: "内部思考".into(),
                        replay: None,
                    }),
                    AssistantContent::Text("项目".into()),
                    AssistantContent::Text("介绍".into()),
                ],
                StopReason::Stop,
            ),
            AgentMessage::Custom {
                kind: "metadata".into(),
                data: serde_json::json!({}),
            },
        ];
        let mut output = Vec::new();
        write_answer(&messages, &mut output).unwrap();
        assert_eq!(String::from_utf8(output).unwrap(), "项目介绍\n");
    }

    #[test]
    fn missing_final_text_is_reported_without_reusing_earlier_preamble() {
        let messages = vec![
            assistant(
                vec![AssistantContent::Text("先查一下".into())],
                StopReason::ToolUse,
            ),
            assistant(Vec::new(), StopReason::Length),
        ];
        let mut output = Vec::new();
        let error = write_answer(&messages, &mut output).unwrap_err();
        assert!(output.is_empty());
        assert!(error.to_string().contains("Length"));
        assert!(error.to_string().contains("max_tokens"));
    }

    #[test]
    fn absent_assistant_is_not_silently_treated_as_success() {
        let mut output = Vec::new();
        assert!(write_answer(&[], &mut output).is_err());
        assert!(output.is_empty());
    }
}
