use crate::{BoxFuture, CancellationToken, ToolError, ToolRegistrationError};
use rpi_ai::{Tool, ToolCall};
use std::{
    collections::HashSet,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::{mpsc, oneshot};

/// Whether a batch runs tools concurrently or one after another.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ToolExecutionMode {
    /// Await every invocation before beginning the next.
    Sequential,
    /// Poll all prepared invocations concurrently on the caller's task.
    #[default]
    Parallel,
}
/// Tool output for the model and the application.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AgentToolResult {
    /// Model-visible text.
    pub content: String,
    /// Application-only structured data, retained in events and turn outcomes.
    pub details: Option<serde_json::Value>,
    /// Whether execution or application policy failed.
    pub is_error: bool,
    /// Opts out of automatic continuation only if every result in the batch agrees.
    pub terminate: bool,
}
impl AgentToolResult {
    /// Creates a successful text result with automatic continuation enabled.
    pub fn text(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            ..Self::default()
        }
    }
    /// Creates a model-visible error result.
    pub fn error(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: true,
            ..Self::default()
        }
    }
}
pub(crate) struct ToolUpdate {
    pub call: ToolCall,
    pub value: serde_json::Value,
    pub active: Arc<AtomicBool>,
    pub ack: oneshot::Sender<Result<(), ToolError>>,
}
/// Cloneable progress outlet, invalidated as soon as execution completes.
#[derive(Debug, Clone)]
pub struct ToolUpdateSink {
    sender: mpsc::UnboundedSender<ToolUpdate>,
    call: ToolCall,
    active: Arc<AtomicBool>,
}
impl ToolUpdateSink {
    pub(crate) fn new(sender: mpsc::UnboundedSender<ToolUpdate>, call: ToolCall) -> Self {
        Self {
            sender,
            call,
            active: Arc::new(AtomicBool::new(true)),
        }
    }
    /// Delivers progress and awaits its event subscribers before returning.
    ///
    /// # Errors
    /// Fails after execution ends or an event subscriber fails.
    pub async fn send(&self, value: serde_json::Value) -> Result<(), ToolError> {
        if !self.active.load(Ordering::Acquire) {
            return Err(ToolError::new("tool progress outlet is closed"));
        }
        let (ack, received) = oneshot::channel();
        self.sender
            .send(ToolUpdate {
                call: self.call.clone(),
                value,
                active: self.active.clone(),
                ack,
            })
            .map_err(|_| ToolError::new("tool progress outlet is closed"))?;
        received
            .await
            .map_err(|_| ToolError::new("tool progress outlet is closed"))?
    }
    pub(crate) fn close(&self) {
        self.active.store(false, Ordering::Release);
    }
}
/// Per-invocation controls, with cancellation independent of interactive input.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ToolContext {
    /// Cooperative run cancellation, shared with hooks and model requests.
    pub cancellation: CancellationToken,
    /// Progress outlet valid only during execute.
    pub on_update: ToolUpdateSink,
}
/// A model-visible declaration bound to an application execution implementation.
pub trait AgentTool: Send + Sync + std::fmt::Debug {
    /// Returns a stable declaration; schemas and names are validated at registration.
    fn declaration(&self) -> &Tool;
    /// Overrides batch scheduling; any Sequential override serializes the whole batch.
    fn execution_mode(&self) -> Option<ToolExecutionMode> {
        None
    }
    /// Executes a complete, schema-validated call, observing cancellation cooperatively.
    fn execute(
        &self,
        call: ToolCall,
        context: ToolContext,
    ) -> BoxFuture<'_, Result<AgentToolResult, ToolError>>;
}
pub(crate) fn validate_tools(tools: &[Arc<dyn AgentTool>]) -> Result<(), ToolRegistrationError> {
    let mut names = HashSet::new();
    for tool in tools {
        let declaration = tool.declaration();
        let name = &declaration.name;
        if name.is_empty()
            || name.len() > 64
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
            || !names.insert(name)
        {
            return Err(ToolRegistrationError::Name(name.clone()));
        }
        compile_schema(declaration)?;
    }
    Ok(())
}
pub(crate) fn compile_schema(
    declaration: &Tool,
) -> Result<jsonschema::Validator, ToolRegistrationError> {
    if !declaration.parameters.is_object() {
        return Err(ToolRegistrationError::Schema {
            name: declaration.name.clone(),
            reason: "parameters must be a JSON Schema object".into(),
        });
    }
    jsonschema::validator_for(&declaration.parameters).map_err(|e| ToolRegistrationError::Schema {
        name: declaration.name.clone(),
        reason: e.to_string(),
    })
}
