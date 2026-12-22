use crate::{BoxFuture, CancellationToken, ToolError, ToolRegistrationError};
use rpi_ai::{Tool as ToolDeclaration, ToolCall};
use schemars::{JsonSchema, SchemaGenerator};
use serde::de::DeserializeOwned;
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
    /// Application-only structured data, retained in events and step outcomes.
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
/// A typed tool definition and implementation, independent of runtime dispatch.
///
/// Registration generates the parameter schema once and erases the argument type
/// internally. Tool authors never implement the runtime's object-safe interface.
/// Use [`DynamicTool`] when a schema or callback is discovered at runtime.
pub trait Tool: Send + Sync + std::fmt::Debug + Sized {
    /// Owned arguments; serde and schemars attributes define decoding and schema.
    type Params: DeserializeOwned + JsonSchema + Send;
    /// Stable protocol name, validated when registered with a context.
    fn name(&self) -> &str;
    /// Model-facing instructions describing behavior, limits and side effects.
    fn description(&self) -> &str;
    /// Optional scheduling preference; a host may enforce stricter ordering.
    fn execution_mode(&self) -> Option<ToolExecutionMode> {
        None
    }
    /// Executes decoded arguments, observing cancellation cooperatively.
    ///
    /// # Errors
    /// Returns a model-visible diagnostic with an optional underlying source.
    fn execute(
        &self,
        params: Self::Params,
        context: ToolContext,
    ) -> BoxFuture<'_, Result<AgentToolResult, ToolError>>;
}

// Keep the object-safe boundary private, as in Rig: typed tool authors retain
// concrete arguments, while the loop can dispatch heterogeneous and MCP tools.
trait ErasedTool: Send + Sync + std::fmt::Debug {
    fn declaration(&self) -> &ToolDeclaration;
    fn execution_mode(&self) -> Option<ToolExecutionMode>;
    fn execute(
        &self,
        call: ToolCall,
        context: ToolContext,
    ) -> BoxFuture<'_, Result<AgentToolResult, ToolError>>;
}

#[derive(Debug)]
struct TypedRegistration<T> {
    tool: T,
    declaration: ToolDeclaration,
}
impl<T: Tool> ErasedTool for TypedRegistration<T> {
    fn declaration(&self) -> &ToolDeclaration {
        &self.declaration
    }
    fn execution_mode(&self) -> Option<ToolExecutionMode> {
        self.tool.execution_mode()
    }
    fn execute(
        &self,
        call: ToolCall,
        context: ToolContext,
    ) -> BoxFuture<'_, Result<AgentToolResult, ToolError>> {
        Box::pin(async move {
            let params = serde_json::from_value(serde_json::Value::Object(call.arguments))
                .map_err(|error| crate::error::tool_failure("invalid tool arguments", error))?;
            self.tool.execute(params, context).await
        })
    }
}

/// Cloneable registered tool; shared ownership and dispatch are implementation details.
///
/// Holds either a typed implementation or a dynamic JSON callback. Cloning shares
/// the same implementation and stable declaration, including stateful connections.
#[derive(Debug, Clone)]
pub struct RegisteredTool {
    inner: Arc<dyn ErasedTool>,
}
impl RegisteredTool {
    /// Whether both handles refer to the same registered implementation.
    pub fn same_registration(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// Generates and caches a typed tool's schema; context registration validates it.
    pub fn new<T: Tool + 'static>(tool: T) -> Self {
        let declaration = ToolDeclaration {
            name: tool.name().into(),
            description: tool.description().into(),
            parameters: SchemaGenerator::default()
                .into_root_schema_for::<T::Params>()
                .to_value(),
        };
        Self {
            inner: Arc::new(TypedRegistration { tool, declaration }),
        }
    }
    /// Stable model-facing declaration, available without exposing execution internals.
    pub fn declaration(&self) -> &ToolDeclaration {
        self.inner.declaration()
    }
    /// Tool's preferred scheduling, subject to stricter host policy.
    pub fn execution_mode(&self) -> Option<ToolExecutionMode> {
        self.inner.execution_mode()
    }
    /// Executes this registered tool with `call` and `context`, honoring pre-execution cancellation.
    ///
    /// # Errors
    /// Returns [`ToolError`] if cancelled before execution, if arguments fail decoding, or if the
    /// underlying tool implementation fails.
    pub fn execute(
        &self,
        call: ToolCall,
        context: ToolContext,
    ) -> BoxFuture<'_, Result<AgentToolResult, ToolError>> {
        Box::pin(async move {
            if context.cancellation.is_cancelled() {
                return Err(ToolError::new("tool cancelled before execution"));
            }
            self.inner.execute(call, context).await
        })
    }
}

type DynamicExecute = dyn Fn(ToolCall, ToolContext) -> BoxFuture<'static, Result<AgentToolResult, ToolError>>
    + Send
    + Sync;

/// A runtime-discovered schema and JSON callback, such as an MCP tool.
///
/// The callback owns its invocation state. Clone captured clients inside the
/// callback before creating the future; execution then remains safely awaitable.
#[derive(Clone)]
pub struct DynamicTool {
    declaration: ToolDeclaration,
    mode: Option<ToolExecutionMode>,
    execute: Arc<DynamicExecute>,
}
impl std::fmt::Debug for DynamicTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DynamicTool")
            .field("declaration", &self.declaration)
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}
impl DynamicTool {
    /// Binds a runtime schema to an owned asynchronous callback.
    /// Names and schemas are validated when added to an agent context.
    pub fn new(
        declaration: ToolDeclaration,
        execute: impl Fn(
            ToolCall,
            ToolContext,
        ) -> BoxFuture<'static, Result<AgentToolResult, ToolError>>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self {
            declaration,
            mode: None,
            execute: Arc::new(execute),
        }
    }
    /// Overrides default scheduling; the host may still require serial execution.
    pub fn with_execution_mode(mut self, mode: ToolExecutionMode) -> Self {
        self.mode = Some(mode);
        self
    }
}
impl ErasedTool for DynamicTool {
    fn declaration(&self) -> &ToolDeclaration {
        &self.declaration
    }
    fn execution_mode(&self) -> Option<ToolExecutionMode> {
        self.mode
    }
    fn execute(
        &self,
        call: ToolCall,
        context: ToolContext,
    ) -> BoxFuture<'_, Result<AgentToolResult, ToolError>> {
        (self.execute)(call, context)
    }
}
impl From<DynamicTool> for RegisteredTool {
    fn from(tool: DynamicTool) -> Self {
        Self {
            inner: Arc::new(tool),
        }
    }
}
pub(crate) fn validate_tools(tools: &[RegisteredTool]) -> Result<(), ToolRegistrationError> {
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
    declaration: &ToolDeclaration,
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde::{Deserialize, Deserializer};
    use serde_json::json;
    use std::{error::Error, sync::atomic::AtomicUsize};

    #[derive(Debug, Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct Params {
        #[serde(deserialize_with = "decode_message")]
        text: String,
    }
    fn decode_message<'de, D: Deserializer<'de>>(input: D) -> Result<String, D::Error> {
        let text = String::deserialize(input)?;
        if text == "reserved" {
            Err(serde::de::Error::custom("reserved message"))
        } else {
            Ok(text)
        }
    }
    #[derive(Debug)]
    struct Echo(Arc<AtomicUsize>);
    impl Tool for Echo {
        type Params = Params;
        fn name(&self) -> &str {
            "echo"
        }
        fn description(&self) -> &str {
            "Echo text"
        }
        fn execute(
            &self,
            params: Params,
            _: ToolContext,
        ) -> BoxFuture<'_, Result<AgentToolResult, ToolError>> {
            Box::pin(async move {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(AgentToolResult::text(params.text))
            })
        }
    }
    fn invocation(text: &str, token: CancellationToken) -> (ToolCall, ToolContext) {
        let call = ToolCall {
            id: "test".into(),
            name: "echo".into(),
            arguments: json!({"text":text}).as_object().unwrap().clone(),
        };
        let (sender, _) = mpsc::unbounded_channel();
        let cx = ToolContext {
            cancellation: token,
            on_update: ToolUpdateSink::new(sender, call.clone()),
        };
        (call, cx)
    }

    #[tokio::test]
    async fn erased_decode_preserves_source_without_entering_typed_execution() {
        let executed = Arc::new(AtomicUsize::new(0));
        let tool = RegisteredTool::new(Echo(executed.clone()));
        let (call, cx) = invocation("reserved", CancellationToken::new());
        let error = tool.execute(call, cx).await.unwrap_err();
        assert!(error.to_string().contains("reserved message"));
        assert!(error.source().unwrap().is::<serde_json::Error>());
        assert_eq!(executed.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn cloned_registrations_share_state_and_pre_cancelled_calls_never_execute() {
        let executed = Arc::new(AtomicUsize::new(0));
        let typed = RegisteredTool::new(Echo(executed.clone()));
        let dynamic: RegisteredTool = DynamicTool::new(typed.declaration().clone(), {
            let executed = executed.clone();
            move |call, _| {
                let executed = executed.clone();
                Box::pin(async move {
                    executed.fetch_add(1, Ordering::SeqCst);
                    Ok(AgentToolResult::text(
                        call.arguments["text"].as_str().unwrap(),
                    ))
                })
            }
        })
        .into();
        for tool in [typed.clone(), typed, dynamic.clone(), dynamic] {
            let clone = tool.clone();
            assert!(
                std::ptr::eq(tool.declaration(), clone.declaration()),
                "clones reuse the cached declaration"
            );
            let token = CancellationToken::new();
            token.cancel();
            let (call, cx) = invocation("cancelled", token);
            assert!(clone.execute(call, cx).await.is_err());
            let (call, cx) = invocation("hello", CancellationToken::new());
            assert_eq!(tool.execute(call, cx).await.unwrap().content, "hello");
        }
        assert_eq!(executed.load(Ordering::SeqCst), 4);
    }
}
