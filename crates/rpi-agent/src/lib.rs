//! A composable, in-memory agent core driven by the caller's future.
//!
//! [`Agent::new`] validates [`AgentOptions`]; [`Agent::prompt`] returns an
//! awaitable [`AgentLoopRequest`] with per-run dependencies. Hooks supply
//! application policy; core supplies scheduling, tool validation and events.
//! Cancel through [`CancellationToken`] and keep awaiting the run to settle tools.
//!
//! ```no_run
//! use rpi_agent::{Agent, AgentOptions, CancellationToken};
//! use rpi_ai::{Client, Model, SystemBlock};
//!
//! # async fn example(client: Client, model: Model) -> Result<(), Box<dyn std::error::Error>> {
//! let options = AgentOptions {
//!     system: vec![SystemBlock::new("You are a coding assistant")],
//!     ..AgentOptions::new(client, model)
//! };
//! let mut agent = Agent::new(options)?;
//! let first = agent.prompt("Explain this project").await?;
//! let second = agent.prompt("Focus on error handling")
//!     .cancellation(CancellationToken::new())
//!     .await?;
//! # Ok(())
//! # }
//! ```
mod agent;
mod error;
mod events;
mod execution;
mod hooks;
mod input;
mod r#loop;
mod options;
mod queue;
mod tool;
mod types;

pub use agent::{Agent, AgentState};
pub use error::{
    AgentError, AgentErrorKind, ExecutionCommitError, HookError, SubscriberError, ToolError,
    ToolRegistrationError,
};
pub use events::{AgentEvent, EventSink, MessageStart};
pub use execution::{ExecutionFact, ExecutionSink, ToolResultStage};
pub use futures::future::BoxFuture;
pub use hooks::{
    AgentHooks, ModelRetryContext, ModelRetryDecision, NextStepUpdate, NoHooks, RequestContext,
    RequestUpdate, StepContext, StepDecision, ToolBatchContext, ToolCallContext, ToolCallDecision,
};
pub use input::AgentInput;
pub use r#loop::AgentLoopRequest;
pub use options::{AgentOptions, ToolScheduling};
pub use queue::{AgentHandle, PendingMessages, QueueMode};
pub use rpi_ai::CancellationToken;
pub use tool::{
    AgentToolResult, DynamicTool, RegisteredTool, Tool, ToolContext, ToolExecutionMode,
    ToolUpdateSink,
};
pub use types::{AgentContext, AgentMessage, LoopOutcome, RunResult, StepOutcome};
