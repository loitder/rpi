use crate::{
    WorkspaceOptions,
    context::{build::tool_declaration_sort_key, govern::wrap_tool_for_stage_a},
    permissions::Registry,
    tools,
};
use rpi_agent::{
    AgentHooks, AgentMessage, AgentToolResult, BoxFuture, CancellationToken, HookError,
    ModelRetryContext, ModelRetryDecision, NextStepUpdate, NoHooks, RegisteredTool, RequestContext,
    RequestUpdate, StepContext, StepDecision, ToolBatchContext, ToolCallContext, ToolCallDecision,
};
use rpi_ai::Message;
use rpi_policy::McpAnnotations;
use rpi_protocol::{ToolDeclaration, ToolOrigin};
use rpi_session::ArtifactStore;
use std::sync::Arc;

/// A compiled extension contributing tools and ordered policy hooks.
///
/// Extensions execute with the same permissions as the host. Tool names must be
/// unique across builtins, MCP tools and extensions; session creation validates them.
#[derive(Debug, Clone)]
pub struct Extension {
    pub(crate) origins: Vec<(RegisteredTool, ToolOrigin)>,
    /// Advisory MCP annotations parsed from `tools/list` for registered MCP tools.
    pub mcp_annotations: Vec<(RegisteredTool, McpAnnotations)>,
    /// Human-readable source name used by applications to identify this extension.
    pub name: String,
    /// Additional tools registered when the session opens.
    pub tools: Vec<RegisteredTool>,
    /// Policy applied after the harness execution limits and earlier extensions.
    pub hooks: Option<Arc<dyn AgentHooks>>,
}

impl Extension {
    /// Creates an empty extension with a source name.
    #[must_use]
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

/// Assembles, deterministically sorts, wraps with Stage A output offloading, and registers
/// provenance for all workspace tools (Builtin + Extension + MCP).
pub(crate) fn assemble_workspace_tools(
    settings: &WorkspaceOptions,
    sandbox_mode: &rpi_policy::SandboxMode,
    artifacts: &ArtifactStore,
) -> (Vec<RegisteredTool>, Vec<ToolDeclaration>, Registry) {
    struct RawEntry {
        raw: RegisteredTool,
        origin: ToolOrigin,
        annotations: Option<McpAnnotations>,
        decl: ToolDeclaration,
    }

    let mut entries: Vec<RawEntry> = Vec::new();
    for raw in tools::builtins(settings, sandbox_mode, artifacts) {
        let decl = ToolDeclaration {
            name: raw.declaration().name.clone(),
            origin: ToolOrigin::Builtin,
            description: raw.declaration().description.clone(),
            parameters: Some(raw.declaration().parameters.clone()),
        };
        entries.push(RawEntry {
            raw,
            origin: ToolOrigin::Builtin,
            annotations: None,
            decl,
        });
    }

    for extension in &settings.extensions {
        for raw in &extension.tools {
            let origin = extension
                .origins
                .iter()
                .find(|(handle, _)| handle.same_registration(raw))
                .map(|(_, origin)| origin.clone())
                .unwrap_or_else(|| ToolOrigin::Extension {
                    name: extension.name.clone(),
                });
            let annotations = extension
                .mcp_annotations
                .iter()
                .find(|(handle, _)| handle.same_registration(raw))
                .map(|(_, ann)| *ann);
            let decl = ToolDeclaration {
                name: raw.declaration().name.clone(),
                origin: origin.clone(),
                description: raw.declaration().description.clone(),
                parameters: Some(raw.declaration().parameters.clone()),
            };
            entries.push(RawEntry {
                raw: raw.clone(),
                origin,
                annotations,
                decl,
            });
        }
    }

    entries.sort_by(|a, b| {
        tool_declaration_sort_key(&a.decl).cmp(&tool_declaration_sort_key(&b.decl))
    });

    let mut registry = Registry::default();
    let mut wrapped_tools = Vec::with_capacity(entries.len());
    let mut declarations = Vec::with_capacity(entries.len());

    for entry in entries {
        let wrapped = wrap_tool_for_stage_a(
            entry.raw.clone(),
            entry.origin.clone(),
            artifacts.clone(),
            settings.context.clone(),
        );
        // Register BOTH the wrapped handle (stored in AgentContext.tools) and the raw handle
        // (stored in Extension.tools) so provenance and MCP annotations never degrade to Dynamic.
        registry.register(wrapped.clone(), entry.origin.clone(), entry.annotations);
        registry.register(entry.raw, entry.origin.clone(), entry.annotations);

        declarations.push(ToolDeclaration {
            name: wrapped.declaration().name.clone(),
            origin: entry.origin,
            description: wrapped.declaration().description.clone(),
            parameters: Some(wrapped.declaration().parameters.clone()),
        });
        wrapped_tools.push(wrapped);
    }

    (wrapped_tools, declarations, registry)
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

    fn after_tool_batch(
        &self,
        context: ToolBatchContext,
        mut results: Vec<AgentToolResult>,
        cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<AgentToolResult>, HookError>> {
        Box::pin(async move {
            for hook in &self.hooks {
                results = hook
                    .after_tool_batch(context.clone(), results, cancellation.clone())
                    .await?;
            }
            Ok(results)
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
