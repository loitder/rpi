use crate::{AgentError, AgentHooks, AgentTool, NoHooks, ToolExecutionMode, ToolRegistrationError};
use rpi_ai::message::PartialAssistantMessage;
use rpi_ai::{AssistantMessage, Client, Message, Model, RequestOptions};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// An application history entry, independently convertible to model input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum AgentMessage {
    /// A complete SDK message.
    Model(Message),
    /// Application-owned data, omitted from model input by the default converter.
    Custom {
        /// Application-defined entry type.
        kind: String,
        /// Application-defined payload.
        data: serde_json::Value,
    },
}
impl From<Message> for AgentMessage {
    fn from(value: Message) -> Self {
        Self::Model(value)
    }
}

/// History, system instructions and executable tools used by the loop.
#[derive(Debug, Clone, Default)]
pub struct AgentContext {
    pub(crate) system_prompt: Option<String>,
    pub(crate) messages: Vec<AgentMessage>,
    pub(crate) tools: Vec<Arc<dyn AgentTool>>,
}
impl AgentContext {
    /// Creates an empty context.
    pub fn new() -> Self {
        Self::default()
    }
    /// Replaces the system instruction.
    pub fn with_system_prompt(mut self, prompt: impl Into<String>) -> Self {
        self.system_prompt = Some(prompt.into());
        self
    }
    /// Replaces the history.
    pub fn with_messages(mut self, messages: Vec<AgentMessage>) -> Self {
        self.messages = messages;
        self
    }
    /// Replaces executable tools after validating names and schemas.
    ///
    /// # Errors
    /// Rejects duplicate or invalid names and invalid JSON schemas.
    pub fn with_tools(
        mut self,
        tools: Vec<Arc<dyn AgentTool>>,
    ) -> Result<Self, ToolRegistrationError> {
        crate::tool::validate_tools(&tools)?;
        self.tools = tools;
        Ok(self)
    }
    /// Current system instruction.
    pub fn system_prompt(&self) -> Option<&str> {
        self.system_prompt.as_deref()
    }
    /// Complete application history.
    pub fn messages(&self) -> &[AgentMessage] {
        &self.messages
    }
    /// Executable tools, in registration order.
    pub fn tools(&self) -> &[Arc<dyn AgentTool>] {
        &self.tools
    }
}

/// Immutable per-run configuration; hooks can explicitly replace request settings.
#[derive(Debug, Clone)]
pub struct AgentLoopConfig {
    pub(crate) client: Client,
    pub(crate) model: Model,
    pub(crate) options: RequestOptions,
    pub(crate) tool_execution: ToolExecutionMode,
    pub(crate) hooks: Arc<dyn AgentHooks>,
}
impl AgentLoopConfig {
    /// Uses default request options, parallel tools and no policy hooks.
    pub fn new(client: Client, model: Model) -> Self {
        Self {
            client,
            model,
            options: RequestOptions::default(),
            tool_execution: ToolExecutionMode::Parallel,
            hooks: Arc::new(NoHooks),
        }
    }
    /// Sets model request options.
    pub fn with_options(mut self, options: RequestOptions) -> Self {
        self.options = options;
        self
    }
    /// Sets the batch execution default.
    pub fn with_tool_execution(mut self, mode: ToolExecutionMode) -> Self {
        self.tool_execution = mode;
        self
    }
    /// Installs asynchronous application policy.
    pub fn with_hooks(mut self, hooks: Arc<dyn AgentHooks>) -> Self {
        self.hooks = hooks;
        self
    }
    /// Model used at the start of this run.
    pub fn model(&self) -> &Model {
        &self.model
    }
    /// Initial generation options.
    pub fn options(&self) -> &RequestOptions {
        &self.options
    }
}

/// Why a successfully settled run stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum LoopOutcome {
    /// No further model work or queued input remained.
    Completed,
    /// Cancellation was observed and committed tool calls were settled.
    Cancelled,
    /// The finish-turn hook explicitly ended execution.
    EndedByHook,
}
/// Messages committed during one run and its final scheduling outcome.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct LoopResult {
    /// Entries committed during this run, excluding existing history.
    pub new_messages: Vec<AgentMessage>,
    /// Final scheduling outcome.
    pub outcome: LoopOutcome,
}
/// A settled model turn or a failure before its assistant could be committed.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum TurnOutcome {
    /// A complete assistant and ordered application tool results.
    Completed {
        /// Committed model response.
        assistant: AssistantMessage,
        /// Results in assistant call order, including synthetic errors.
        tool_results: Vec<crate::AgentToolResult>,
    },
    /// A request, stream, hook or subscriber failed.
    Failed(AgentError),
    /// Cancellation before a complete assistant was available.
    Cancelled {
        /// SDK draft, if generation had started.
        partial: Option<PartialAssistantMessage>,
    },
}
