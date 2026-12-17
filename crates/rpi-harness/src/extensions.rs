use crate::{WorkspaceOptions, tools};
use rpi_agent::{
    AgentHooks, AgentMessage, AgentToolResult, BoxFuture, CancellationToken, HookError,
    ModelRetryContext, ModelRetryDecision, NextStepUpdate, NoHooks, RegisteredTool, RequestContext,
    RequestUpdate, StepContext, StepDecision, ToolCallContext, ToolCallDecision,
};
use rpi_ai::Message;
use std::sync::Arc;

/// A compiled extension contributing tools and ordered policy hooks.
///
/// Extensions execute with the same permissions as the host. Tool names must be
/// unique across builtins, MCP tools and extensions; session creation validates them.
#[derive(Debug, Clone)]
pub struct Extension {
    pub(crate) origins: Vec<(RegisteredTool, rpi_protocol::ToolOrigin)>,
    /// Advisory MCP annotations parsed from `tools/list` for registered MCP tools.
    pub mcp_annotations: Vec<(RegisteredTool, rpi_policy::McpAnnotations)>,
    /// Human-readable source name used by applications to identify this extension.
    pub name: String,
    /// Additional tools registered when the session opens.
    pub tools: Vec<RegisteredTool>,
    /// Policy applied after the harness execution limits and earlier extensions.
    pub hooks: Option<Arc<dyn AgentHooks>>,
}

impl Extension {
    /// Creates an empty extension with a source name.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            origins: Vec::new(),
            mcp_annotations: Vec::new(),
            name: name.into(),
            tools: Vec::new(),
            hooks: None,
        }
    }

    /// Registers a typed tool; schema generation and type erasure are automatic.
    /// Session creation validates the combined builtin, extension and MCP names.
    pub fn add_tool<T: rpi_agent::Tool + 'static>(&mut self, tool: T) -> &mut Self {
        self.tools.push(RegisteredTool::new(tool));
        self
    }

    /// Registers a runtime schema and callback, such as an MCP tool.
    pub fn add_dynamic_tool(&mut self, tool: rpi_agent::DynamicTool) -> &mut Self {
        self.tools.push(tool.into());
        self
    }
}

pub(crate) fn tools(
    settings: &WorkspaceOptions,
    sandbox_mode: &rpi_policy::SandboxMode,
) -> Vec<RegisteredTool> {
    let mut result = tools::builtins(settings, sandbox_mode);
    result.extend(
        settings
            .extensions
            .iter()
            .flat_map(|extension| extension.tools.iter().cloned()),
    );
    result
}

pub(crate) fn hooks(settings: &WorkspaceOptions) -> Arc<dyn AgentHooks> {
    Arc::new(HookChain {
        hooks: settings
            .extensions
            .iter()
            .filter_map(|extension| extension.hooks.clone())
            .collect(),
    })
}
#[derive(Debug)]
struct HookChain {
    hooks: Vec<Arc<dyn AgentHooks>>,
}

fn merge(target: &mut RequestUpdate, update: RequestUpdate) {
    if update.context.is_some() {
        target.context = update.context;
    }
    if update.model.is_some() {
        target.model = update.model;
    }
    if update.options.is_some() {
        target.options = update.options;
    }
}

impl AgentHooks for HookChain {
    fn retry_model(
        &self,
        context: ModelRetryContext,
        cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<ModelRetryDecision, HookError>> {
        Box::pin(async move {
            let mut decision = ModelRetryDecision::Default;
            for hook in &self.hooks {
                match hook
                    .retry_model(context.clone(), cancellation.clone())
                    .await?
                {
                    ModelRetryDecision::Stop => return Ok(ModelRetryDecision::Stop),
                    ModelRetryDecision::Retry => decision = ModelRetryDecision::Retry,
                    _ => {}
                }
            }
            Ok(decision)
        })
    }

    fn transform_context(
        &self,
        mut messages: Vec<AgentMessage>,
        cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<AgentMessage>, HookError>> {
        Box::pin(async move {
            for hook in &self.hooks {
                messages = hook
                    .transform_context(messages, cancellation.clone())
                    .await?;
            }
            Ok(messages)
        })
    }

    fn convert_to_llm(
        &self,
        messages: Vec<AgentMessage>,
        cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<Message>, HookError>> {
        Box::pin(async move {
            // Each converter receives the model messages emitted by its predecessor.
            // Custom application entries are available to the first converter.
            let mut current = messages;
            let mut converted = Vec::new();
            if self.hooks.is_empty() {
                return NoHooks.convert_to_llm(current, cancellation).await;
            }
            for hook in &self.hooks {
                converted = hook.convert_to_llm(current, cancellation.clone()).await?;
                current = converted.iter().cloned().map(AgentMessage::from).collect();
            }
            Ok(converted)
        })
    }

    fn prepare_request(
        &self,
        mut context: RequestContext,
        cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<RequestUpdate, HookError>> {
        Box::pin(async move {
            let mut result = RequestUpdate::default();
            for hook in &self.hooks {
                let update = hook
                    .prepare_request(context.clone(), cancellation.clone())
                    .await?;
                if let Some(value) = &update.context {
                    context.context = value.clone();
                }
                if let Some(value) = &update.model {
                    context.model = value.clone();
                }
                if let Some(value) = &update.options {
                    context.options = value.clone();
                }
                merge(&mut result, update);
            }
            Ok(result)
        })
    }

    fn before_tool_call(
        &self,
        context: ToolCallContext,
        cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<ToolCallDecision, HookError>> {
        Box::pin(async move {
            for hook in &self.hooks {
                let decision = hook
                    .before_tool_call(context.clone(), cancellation.clone())
                    .await?;
                if !matches!(decision, ToolCallDecision::Allow) {
                    return Ok(decision);
                }
            }
            Ok(ToolCallDecision::Allow)
        })
    }

    fn after_tool_call(
        &self,
        context: ToolCallContext,
        mut result: AgentToolResult,
        cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<AgentToolResult, HookError>> {
        Box::pin(async move {
            for hook in &self.hooks {
                result = hook
                    .after_tool_call(context.clone(), result, cancellation.clone())
                    .await?;
            }
            Ok(result)
        })
    }

    fn finish_step(
        &self,
        context: StepContext,
        cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<StepDecision, HookError>> {
        Box::pin(async move {
            let mut decision = StepDecision::Default;
            for hook in &self.hooks {
                match hook
                    .finish_step(context.clone(), cancellation.clone())
                    .await?
                {
                    StepDecision::End => return Ok(StepDecision::End),
                    StepDecision::Continue => decision = StepDecision::Continue,
                    _ => {}
                }
            }
            Ok(decision)
        })
    }

    fn prepare_next_step(
        &self,
        mut context: StepContext,
        cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<NextStepUpdate, HookError>> {
        Box::pin(async move {
            let mut result = NextStepUpdate::default();
            for hook in &self.hooks {
                let update = hook
                    .prepare_next_step(context.clone(), cancellation.clone())
                    .await?;
                if let Some(value) = &update.request.context {
                    context.context = value.clone();
                }
                merge(&mut result.request, update.request);
                result.messages.extend(update.messages);
            }
            Ok(result)
        })
    }
}
