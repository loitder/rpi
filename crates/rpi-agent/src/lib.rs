//! A composable, in-memory agent core driven by the caller's future.
//!
//! [`Agent`] maintains history while [`agent_loop`] and [`agent_loop_continue`]
//! expose the same execution engine without a persistent agent. Hooks supply
//! application policy; core supplies scheduling, tool validation and events.
//! Cancel through [`CancellationToken`] and keep awaiting the run to settle tools.
mod agent;
mod error;
mod events;
mod hooks;
mod r#loop;
mod queue;
mod tool;
mod types;

pub use agent::{Agent, AgentState};
pub use error::{
    AgentError, AgentErrorKind, HookError, SubscriberError, ToolError, ToolRegistrationError,
};
pub use events::{AgentEvent, EventSink, MessageStart};
pub use futures::future::BoxFuture;
pub use hooks::{
    AgentHooks, AgentTurnContext, NextTurnUpdate, NoHooks, RequestContext, RequestUpdate,
    ToolCallContext, ToolCallDecision, TurnDecision,
};
pub use r#loop::{agent_loop, agent_loop_continue};
pub use queue::{AgentHandle, PendingMessages, QueueMode, QueueSource};
pub use rpi_ai::CancellationToken;
pub use tool::{AgentTool, AgentToolResult, ToolContext, ToolExecutionMode, ToolUpdateSink};
pub use types::{
    AgentContext, AgentLoopConfig, AgentMessage, LoopOutcome, LoopResult, TurnOutcome,
};
