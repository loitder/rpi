use crate::{AgentError, RegisteredTool, ToolRegistrationError};
use rpi_ai::message::PartialAssistantMessage;
use rpi_ai::{AssistantMessage, CacheHints, Message, SystemBlock, Usage};
use serde::{Deserialize, Serialize};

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

/// History, segmented system instructions, cache hints, and executable tools used by the loop.
#[derive(Debug, Clone, Default)]
pub struct AgentContext {
    pub(crate) system: Vec<SystemBlock>,
    pub(crate) cache: CacheHints,
    pub(crate) messages: Vec<AgentMessage>,
    pub(crate) tools: Vec<RegisteredTool>,
}
impl AgentContext {
    /// Creates an empty context.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
    /// Replaces the ordered static system instruction segments.
    #[must_use]
    pub fn with_system(mut self, system: Vec<SystemBlock>) -> Self {
        self.system = system;
        self
    }
    /// Replaces the prompt-caching and server-side context-editing hints.
    #[must_use]
    pub fn with_cache_hints(mut self, cache: CacheHints) -> Self {
        self.cache = cache;
        self
    }
    /// Replaces the history.
    #[must_use]
    pub fn with_messages(mut self, messages: Vec<AgentMessage>) -> Self {
        self.messages = messages;
        self
    }
    /// Replaces executable tools after validating names and schemas.
    ///
    /// # Errors
    /// Rejects duplicate or invalid names and invalid JSON schemas.
    pub fn with_tools(mut self, tools: Vec<RegisteredTool>) -> Result<Self, ToolRegistrationError> {
        crate::tool::validate_tools(&tools)?;
        self.tools = tools;
        Ok(self)
    }
    /// Appends a typed tool, generating its schema and validating the full set.
    ///
    /// # Errors
    /// Rejects invalid schemas or invalid/duplicate tool names.
    pub fn with_tool<T: crate::Tool + 'static>(
        mut self,
        tool: T,
    ) -> Result<Self, ToolRegistrationError> {
        self.tools.push(RegisteredTool::new(tool));
        crate::tool::validate_tools(&self.tools)?;
        Ok(self)
    }
    /// Appends a runtime-defined tool and validates the full set.
    ///
    /// # Errors
    /// Rejects invalid schemas or invalid/duplicate tool names.
    pub fn with_dynamic_tool(
        mut self,
        tool: crate::DynamicTool,
    ) -> Result<Self, ToolRegistrationError> {
        self.tools.push(tool.into());
        crate::tool::validate_tools(&self.tools)?;
        Ok(self)
    }
    /// Current static system instruction segments.
    #[must_use]
    pub fn system(&self) -> &[SystemBlock] {
        &self.system
    }
    /// Current prompt-caching and server-side context-editing hints.
    #[must_use]
    pub fn cache_hints(&self) -> &CacheHints {
        &self.cache
    }
    /// Complete application history.
    #[must_use]
    pub fn messages(&self) -> &[AgentMessage] {
        &self.messages
    }
    /// Executable tools, in registration order.
    #[must_use]
    pub fn tools(&self) -> &[RegisteredTool] {
        &self.tools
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
    /// The finish-step hook explicitly ended execution.
    EndedByHook,
}
/// Messages committed during one run, its scheduling outcome, step count and usage.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct RunResult {
    /// Entries committed during this run, excluding existing history.
    pub new_messages: Vec<AgentMessage>,
    /// Final scheduling outcome.
    pub outcome: LoopOutcome,
    /// Number of steps started during this run (in-step retries do not increment this).
    pub step_count: usize,
    /// Aggregated token usage across all completed steps in this run.
    pub usage: Usage,
}
/// A settled model step or a failure before its assistant could be committed.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum StepOutcome {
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
