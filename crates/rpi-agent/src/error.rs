//! Agent, tool, hook and subscriber failures and their underlying causes.
use crate::AgentMessage;
use rpi_ai::message::PartialAssistantMessage;
use rpi_ai::{RequestError, StreamError};
use std::{error::Error, sync::Arc};

/// Invalid tool registration, before any tool can execute.
#[derive(Debug, Clone, thiserror::Error)]
#[non_exhaustive]
pub enum ToolRegistrationError {
    /// Names must be unique and protocol-valid.
    #[error("invalid or duplicate tool name: {0}")]
    Name(String),
    /// Tool parameters must be a valid JSON Schema object.
    #[error("invalid schema for tool {name}: {reason}")]
    Schema {
        /// Tool with the invalid schema.
        name: String,
        /// Schema compilation diagnostic.
        reason: String,
    },
}
/// The underlying cause of a failed run.
#[derive(Debug, Clone, thiserror::Error)]
#[non_exhaustive]
pub enum AgentErrorKind {
    /// Invalid entry point or runtime state.
    #[error("invalid agent operation: {0}")]
    Invalid(String),
    /// SDK validation rejected a request.
    #[error(transparent)]
    Request(#[from] RequestError),
    /// SDK generation failed; the draft remains available on AgentError.
    #[error(transparent)]
    Stream(#[from] StreamError),
    /// Tool configuration failed validation.
    #[error(transparent)]
    Tools(#[from] ToolRegistrationError),
    /// Application policy failed.
    #[error(transparent)]
    Hook(#[from] HookError),
    /// An event subscriber failed.
    #[error(transparent)]
    Subscriber(#[from] SubscriberError),
    /// The execution owner rejected a fact; continuing requires state recovery.
    #[error(transparent)]
    Commit(#[from] ExecutionCommitError),
}
/// Failed run retaining its original cause, committed messages and optional SDK draft.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{kind}")]
pub struct AgentError {
    #[source]
    pub(crate) kind: AgentErrorKind,
    pub(crate) new_messages: Vec<AgentMessage>,
    pub(crate) partial: Option<Box<PartialAssistantMessage>>,
}
impl AgentError {
    pub(crate) fn new(kind: impl Into<AgentErrorKind>) -> Self {
        let kind = kind.into();
        let partial = match &kind {
            AgentErrorKind::Stream(e) => Some(Box::new(e.partial().clone())),
            _ => None,
        };
        Self {
            kind,
            new_messages: Vec::new(),
            partial,
        }
    }
    /// Underlying classified failure, preserving SDK and callback causes.
    pub fn kind(&self) -> &AgentErrorKind {
        &self.kind
    }
    /// Entries already committed before failure.
    pub fn new_messages(&self) -> &[AgentMessage] {
        &self.new_messages
    }
    /// Transforms retained application messages while preserving the failure,
    /// source chain and model draft. Hosts can remove internal input envelopes
    /// before exposing an execution error to their callers.
    #[must_use]
    pub fn map_messages(mut self, transform: impl FnMut(AgentMessage) -> AgentMessage) -> Self {
        self.new_messages = self.new_messages.into_iter().map(transform).collect();
        self
    }
    /// Incomplete SDK response, never inserted into history or executed.
    pub fn partial(&self) -> Option<&PartialAssistantMessage> {
        self.partial.as_deref()
    }
}

pub(crate) fn invalid(message: &str) -> AgentError {
    AgentError::new(AgentErrorKind::Invalid(message.into()))
}

/// Execution failure, converted into a model-visible error result by the core.
#[derive(Debug, Clone)]
pub struct ToolError {
    message: String,
    source: Option<Arc<dyn Error + Send + Sync>>,
}
impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl Error for ToolError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        // Expose the concrete cause, not its shared-ownership wrapper, so typed
        // deserialization failures remain downcastable at the dispatch boundary.
        self.source.as_deref().map(|source| source as &dyn Error)
    }
}
impl ToolError {
    /// Creates a tool failure with model-visible diagnostic text.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            source: None,
        }
    }
    /// Attaches a concrete application error without changing model-visible text.
    pub fn with_source(mut self, source: impl Error + Send + Sync + 'static) -> Self {
        self.source = Some(Arc::new(source));
        self
    }
}

/// Application policy failure retaining an optional concrete source.
#[derive(Debug, Clone)]
pub struct HookError {
    message: String,
    source: Option<Arc<dyn Error + Send + Sync>>,
}
impl std::fmt::Display for HookError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "hook failed: {}", self.message)
    }
}
impl Error for HookError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.source.as_deref().map(|source| source as &dyn Error)
    }
}
impl HookError {
    /// Creates a policy failure with a diagnostic.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            source: None,
        }
    }
    /// Attaches the concrete application error.
    pub fn with_source(mut self, source: impl Error + Send + Sync + 'static) -> Self {
        self.source = Some(Arc::new(source));
        self
    }
}

/// Subscriber failure preserving its application-defined cause.
#[derive(Debug, Clone, thiserror::Error)]
#[error("event subscriber failed: {message}")]
pub struct SubscriberError {
    message: String,
    #[source]
    source: Option<Arc<dyn Error + Send + Sync>>,
}

/// Execution barrier failure preserving the owner's concrete cause.
#[derive(Debug, Clone, thiserror::Error)]
#[error("execution commit failed: {message}")]
pub struct ExecutionCommitError {
    message: String,
    #[source]
    source: Option<Arc<dyn Error + Send + Sync>>,
}

impl ExecutionCommitError {
    /// Creates an execution barrier failure with a diagnostic.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            source: None,
        }
    }

    /// Attaches the concrete execution owner's error.
    pub fn with_source(mut self, source: impl Error + Send + Sync + 'static) -> Self {
        self.source = Some(Arc::new(source));
        self
    }
}
impl SubscriberError {
    /// Creates a subscriber failure with a diagnostic.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            source: None,
        }
    }
    /// Attaches the concrete application error.
    pub fn with_source(mut self, source: impl Error + Send + Sync + 'static) -> Self {
        self.source = Some(Arc::new(source));
        self
    }
}

// Centralize construction so typed decoding keeps the concrete serde error source.
pub(crate) fn tool_failure(context: &str, error: impl Error + Send + Sync + 'static) -> ToolError {
    ToolError::new(format!("{context}: {error}")).with_source(error)
}
