use crate::{
    AgentContext, AgentError, AgentEvent, AgentHandle, AgentLoopConfig, AgentMessage, AgentTool,
    BoxFuture, CancellationToken, EventSink, LoopResult, SubscriberError, ToolRegistrationError,
};
use rpi_ai::{Model, RequestOptions};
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
    pub(crate) fn new(context: AgentContext, config: &AgentLoopConfig) -> Self {
        Self {
            context,
            model: config.model.clone(),
            options: config.options.clone(),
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
pub struct Agent {
    state: AgentState,
    config: AgentLoopConfig,
    handle: AgentHandle,
    subscribers: Vec<Arc<dyn EventSink>>,
}
impl std::fmt::Debug for Agent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Agent")
            .field("state", &self.state)
            .field("config", &self.config)
            .field("handle", &self.handle)
            .field("subscribers", &self.subscribers.len())
            .finish()
    }
}
struct Subscribers<'a>(&'a [Arc<dyn EventSink>]);
impl EventSink for Subscribers<'_> {
    fn on_event<'a>(
        &'a self,
        event: &'a AgentEvent,
        state: &'a AgentState,
    ) -> BoxFuture<'a, Result<(), SubscriberError>> {
        Box::pin(async move {
            for subscriber in self.0 {
                subscriber.on_event(event, state).await?;
            }
            Ok(())
        })
    }
}
impl Agent {
    /// Creates an agent with empty application history and default queue modes.
    pub fn new(config: AgentLoopConfig) -> Self {
        Self {
            state: AgentState::new(AgentContext::default(), &config),
            config,
            handle: AgentHandle::default(),
            subscribers: Vec::new(),
        }
    }
    /// Replaces the initial context, validating executable tool registrations.
    ///
    /// # Errors
    /// Returns invalid tool names or schemas.
    pub fn with_context(mut self, context: AgentContext) -> Result<Self, ToolRegistrationError> {
        crate::tool::validate_tools(&context.tools)?;
        self.state.context = context;
        Ok(self)
    }
    /// Returns current read-only state while idle; subscribers see state during runs.
    pub fn state(&self) -> &AgentState {
        &self.state
    }
    /// Returns a cloneable handle for steering and follow-up delivery during runs.
    pub fn handle(&self) -> AgentHandle {
        self.handle.clone()
    }
    /// Adds an observer, invoked in subscription order and awaited before proceeding.
    pub fn subscribe(&mut self, subscriber: Arc<dyn EventSink>) {
        self.subscribers.push(subscriber);
    }
    /// Appends new inputs and drives model/tool turns to completion.
    ///
    /// # Errors
    /// Returns request, generation, hook or subscriber failures with committed history.
    /// Keep awaiting after cancelling so committed tool calls can be settled.
    pub async fn prompt(
        &mut self,
        messages: Vec<AgentMessage>,
        cancellation: CancellationToken,
    ) -> Result<LoopResult, AgentError> {
        self.run(Some(messages), cancellation).await
    }
    /// Continues existing history without re-emitting old message events.
    ///
    /// # Errors
    /// Rejects empty history or an assistant ending without queued input, and
    /// propagates run failures with committed history and optional SDK draft.
    pub async fn continue_run(
        &mut self,
        cancellation: CancellationToken,
    ) -> Result<LoopResult, AgentError> {
        self.run(None, cancellation).await
    }
    async fn run(
        &mut self,
        inputs: Option<Vec<AgentMessage>>,
        cancellation: CancellationToken,
    ) -> Result<LoopResult, AgentError> {
        let mut config = self.config.clone();
        config.model = self.state.model.clone();
        config.options = self.state.options.clone();
        crate::r#loop::run(
            &mut self.state,
            config,
            inputs,
            &self.handle,
            cancellation,
            &Subscribers(&self.subscribers),
        )
        .await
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
    /// Replaces the system instruction for the next run.
    pub fn set_system_prompt(&mut self, prompt: Option<String>) {
        self.state.context.system_prompt = prompt;
    }
    /// Replaces executable tools for the next run after registration validation.
    ///
    /// # Errors
    /// Returns invalid or duplicate names and invalid JSON schemas.
    pub fn set_tools(
        &mut self,
        tools: Vec<Arc<dyn AgentTool>>,
    ) -> Result<(), ToolRegistrationError> {
        crate::tool::validate_tools(&tools)?;
        self.state.context.tools = tools;
        Ok(())
    }
}
