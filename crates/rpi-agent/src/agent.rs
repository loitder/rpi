use crate::{
    AgentContext, AgentError, AgentHandle, AgentHooks, AgentInput, AgentLoopRequest, AgentMessage,
    AgentOptions, RegisteredTool, ToolRegistrationError, ToolScheduling,
};
use rpi_ai::{CacheHints, Client, Model, RequestOptions, SystemBlock};
use std::{collections::BTreeSet, sync::Arc};

/// Read-only in-memory state, updated before every observable event.
#[derive(Debug, Clone)]
pub struct AgentState {
    pub(crate) context: AgentContext,
    pub(crate) model: Model,
    pub(crate) options: RequestOptions,
    pub(crate) is_running: bool,
    pub(crate) pending_tool_calls: BTreeSet<String>,
    pub(crate) error: Option<AgentError>,
}
impl AgentState {
    pub(crate) fn new(context: AgentContext, model: Model, options: RequestOptions) -> Self {
        Self {
            context,
            model,
            options,
            is_running: false,
            pending_tool_calls: BTreeSet::new(),
            error: None,
        }
    }
    /// Persistent application context.
    pub fn context(&self) -> &AgentContext {
        &self.context
    }
    /// Current model, including explicit hook updates.
    pub fn model(&self) -> &Model {
        &self.model
    }
    /// Current generation options, including explicit hook updates.
    pub fn options(&self) -> &RequestOptions {
        &self.options
    }
    /// Whether the caller is currently driving a run.
    pub fn is_running(&self) -> bool {
        self.is_running
    }
    /// Committed tool invocations whose final result has not yet been observed.
    pub fn pending_tool_calls(&self) -> &BTreeSet<String> {
        &self.pending_tool_calls
    }
    /// Most recent run failure, cleared when a new run starts.
    pub fn error(&self) -> Option<&AgentError> {
        self.error.as_ref()
    }
}
/// Single-owner stateful agent; no background tasks are started by core.
#[derive(Debug)]
pub struct Agent {
    pub(crate) state: AgentState,
    pub(crate) client: Client,
    pub(crate) tool_scheduling: ToolScheduling,
    pub(crate) hooks: Arc<dyn AgentHooks>,
    pub(crate) handle: AgentHandle,
}

impl Agent {
    /// Validates initial options and creates an idle agent without performing I/O.
    ///
    /// # Errors
    /// Rejects duplicate or invalid tool names and invalid schemas.
    pub fn new(options: AgentOptions) -> Result<Self, ToolRegistrationError> {
        crate::tool::validate_tools(&options.tools)?;
        Ok(Self {
            state: AgentState::new(
                AgentContext {
                    system: options.system,
                    cache: options.cache,
                    messages: options.messages,
                    tools: options.tools,
                },
                options.model,
                options.request_options,
            ),
            client: options.client,
            tool_scheduling: options.tool_scheduling,
            hooks: options.hooks,
            handle: AgentHandle::default(),
        })
    }

    /// Returns current state while idle; the run observer sees it during execution.
    pub fn state(&self) -> &AgentState {
        &self.state
    }

    /// Returns an input handle that remains usable while a request borrows the agent.
    pub fn handle(&self) -> AgentHandle {
        self.handle.clone()
    }

    /// Builds a request that appends input and drives model/tool steps when awaited.
    ///
    /// Strings become user messages. A message or message batch preserves its roles.
    /// Repeated calls share history while each awaited request starts a new run.
    ///
    /// # Errors
    /// Awaiting an empty input batch fails validation. Execution can fail with request,
    /// stream, hook, subscriber or commit errors, retaining already accepted messages.
    /// Recover history from its execution owner after a commit failure. After requesting
    /// cancellation, keep awaiting the run so started tools can settle.
    pub fn prompt(&mut self, input: impl Into<AgentInput>) -> AgentLoopRequest<'_> {
        AgentLoopRequest::new(self, input.into())
    }

    /// Atomically replaces the idle working context after validating its tools.
    ///
    /// # Errors
    /// Rejects invalid or duplicate tools without changing the current context.
    pub fn replace_context(&mut self, context: AgentContext) -> Result<(), ToolRegistrationError> {
        crate::tool::validate_tools(&context.tools)?;
        self.state.context = context;
        self.state.pending_tool_calls.clear();
        Ok(())
    }

    /// Clears history, run diagnostics and both queues, preserving settings and tools.
    pub fn reset(&mut self) {
        self.state.context.messages.clear();
        self.state.pending_tool_calls.clear();
        self.state.error = None;
        self.handle.clear();
    }
    /// Replaces idle application history without emitting run events.
    pub fn replace_messages(&mut self, messages: Vec<AgentMessage>) {
        self.state.context.messages = messages;
    }
    /// Replaces the model for the next run.
    pub fn set_model(&mut self, model: Model) {
        self.state.model = model;
    }
    /// Replaces generation options for the next run.
    pub fn set_options(&mut self, options: RequestOptions) {
        self.state.options = options;
    }
    /// Replaces static system instruction segments for the next run.
    pub fn set_system(&mut self, system: Vec<SystemBlock>) {
        self.state.context.system = system;
    }
    /// Replaces prompt-caching and server-side context-editing hints for the next run.
    pub fn set_cache_hints(&mut self, cache: CacheHints) {
        self.state.context.cache = cache;
    }
    /// Replaces executable tools for the next run after registration validation.
    ///
    /// # Errors
    /// Returns invalid or duplicate names and invalid JSON schemas.
    pub fn set_tools(&mut self, tools: Vec<RegisteredTool>) -> Result<(), ToolRegistrationError> {
        crate::tool::validate_tools(&tools)?;
        self.state.context.tools = tools;
        Ok(())
    }
}
