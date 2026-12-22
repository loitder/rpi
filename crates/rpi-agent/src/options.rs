use crate::{AgentHooks, AgentMessage, NoHooks, RegisteredTool, ToolExecutionMode};
use rpi_ai::{CacheHints, Client, Model, RequestOptions, SystemBlock};
use std::sync::Arc;

/// Initial agent configuration, validated together by [`crate::Agent::new`].
#[derive(Debug, Clone)]
pub struct AgentOptions {
    /// Model client used for every run.
    pub client: Client,
    /// Initial model; explicit hook updates can replace it persistently.
    pub model: Model,
    /// Ordered static system instruction segments.
    pub system: Vec<SystemBlock>,
    /// Cross-protocol prompt-caching and server-side context-editing hints.
    pub cache: CacheHints,
    /// Existing working history, preceding new prompt inputs.
    pub messages: Vec<AgentMessage>,
    /// Executable tools, validated together when constructing the agent.
    pub tools: Vec<RegisteredTool>,
    /// Initial model generation parameters.
    pub request_options: RequestOptions,
    /// Batch scheduling policy, independent of individual tool preferences.
    pub tool_scheduling: ToolScheduling,
    /// Default policy, replaced by any request-specific hook.
    pub hooks: Arc<dyn AgentHooks>,
}

impl AgentOptions {
    /// Uses empty context, default model parameters, parallel tools and no hooks.
    pub fn new(client: Client, model: Model) -> Self {
        Self {
            client,
            model,
            system: Vec::new(),
            cache: CacheHints::default(),
            messages: Vec::new(),
            tools: Vec::new(),
            request_options: RequestOptions::default(),
            tool_scheduling: ToolScheduling::default(),
            hooks: Arc::new(NoHooks),
        }
    }
}

/// Determines whether a batch honors tool preferences or always runs serially.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolScheduling {
    /// Uses each tool's preference, falling back to this mode when unspecified.
    PerTool(ToolExecutionMode),
    /// Requires serial execution even for tools that request parallelism.
    Sequential,
}

impl Default for ToolScheduling {
    fn default() -> Self {
        Self::PerTool(ToolExecutionMode::Parallel)
    }
}
