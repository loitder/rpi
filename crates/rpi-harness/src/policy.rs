//! Explicit ordering of built-in execution policy and application extensions.
use crate::{
    WorkspaceOptions,
    compaction::AutoCompact,
    run_policy::RunPolicy,
    session::{plain_message, plain_messages},
};
use rpi_agent::{
    AgentContext, AgentHooks, AgentMessage, AgentToolResult, BoxFuture, CancellationToken,
    HookError, ModelRetryContext, ModelRetryDecision, NextStepUpdate, RequestContext,
    RequestUpdate, StepContext, StepDecision, StepOutcome, ToolCallContext, ToolCallDecision,
};
use rpi_ai::{Client, Message};
use std::sync::Arc;

#[derive(Debug)]
pub(crate) struct SessionPolicy {
    run: Arc<RunPolicy>,
    extensions: Arc<dyn AgentHooks>,
    compaction: Option<AutoCompact>,
    port: crate::execution::RunPort,
    context_budget: Option<usize>,
}

impl SessionPolicy {
    pub fn new(
        client: Client,
        port: crate::execution::RunPort,
        settings: &WorkspaceOptions,
        run: Arc<RunPolicy>,
    ) -> Self {
        Self {
            run,
            extensions: crate::extensions::hooks(settings),
            compaction: settings.auto_compact.then(|| {
                AutoCompact::new(
                    client,
                    port.clone(),
                    settings
                        .context_budget
                        .expect("validated compaction budget"),
                )
            }),
            port,
            context_budget: settings.context_budget,
        }
    }

    async fn gate(&self) -> Result<(), HookError> {
        self.port
            .check()
            .await
            .map_err(|error| HookError::new(error.to_string()).with_source(error))
    }

    async fn guard_update(
        &self,
        update: RequestUpdate,
        base: RequestContext,
    ) -> Result<RequestUpdate, HookError> {
        let mut context = base;
        if let Some(value) = &update.context {
            context.context = value.clone();
        }
        if let Some(value) = &update.model {
            context.model = value.clone();
        }
        if let Some(value) = &update.options {
            context.options = value.clone();
        }
        self.port
            .configure(context)
            .await
            .map_err(|error| HookError::new(error.to_string()).with_source(error))?;
        Ok(update)
    }
}

fn plain_context(context: AgentContext) -> AgentContext {
    let messages = plain_messages(context.messages().to_vec());
    context.with_messages(messages)
}

fn plain_step(mut context: StepContext) -> StepContext {
    context.context = plain_context(context.context);
    context.new_messages = plain_messages(context.new_messages);
    if let StepOutcome::Failed(error) = context.outcome {
        context.outcome = StepOutcome::Failed(error.map_messages(plain_message));
    }
    context
}

fn plain_tool(mut context: ToolCallContext) -> ToolCallContext {
    context.context = plain_context(context.context);
    context
}

impl AgentHooks for SessionPolicy {
    fn retry_model(
        &self,
        context: ModelRetryContext,
        cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<ModelRetryDecision, HookError>> {
        Box::pin(async move {
            self.gate().await?;
            let base = self
                .run
                .retry_model(context.clone(), cancellation.clone())
                .await;
            let decision = if base == ModelRetryDecision::Stop {
                base
            } else {
                match self.extensions.retry_model(context, cancellation).await? {
                    ModelRetryDecision::Default => base,
                    decision => decision,
                }
            };
            self.gate().await?;
            Ok(decision)
        })
    }

    fn prepare_request(
        &self,
        mut context: RequestContext,
        cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<RequestUpdate, HookError>> {
        Box::pin(async move {
            self.gate().await?;
            let normalized = plain_context(context.context.clone());
            let changed = normalized.messages() != context.context.messages();
            context.context = normalized.clone();
            let effective_before = context.context.clone();
            let base = context.clone();
            let mut update = self
                .extensions
                .prepare_request(context, cancellation.clone())
                .await?;
            self.gate().await?;
            if changed && update.context.is_none() {
                update.context = Some(normalized);
            }
            update = self.guard_update(update, base.clone()).await?;
            if let Some(compaction) = &self.compaction {
                let effective = update.context.as_ref().unwrap_or(&effective_before);
                if let Some(compacted) = compaction
                    .prepare(
                        effective,
                        update.model.as_ref().unwrap_or(&base.model),
                        cancellation,
                    )
                    .await?
                {
                    update.context = Some(compacted);
                }
            }
            self.gate().await?;
            Ok(update)
        })
    }

    fn before_tool_call(
        &self,
        context: ToolCallContext,
        cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<ToolCallDecision, HookError>> {
        Box::pin(async move {
            self.gate().await?;
            let decision = self
                .extensions
                .before_tool_call(plain_tool(context.clone()), cancellation)
                .await?;
            self.gate().await?;
            if !matches!(decision, ToolCallDecision::Allow) {
                return Ok(decision);
            }
            let registration = context
                .context
                .tools()
                .iter()
                .find(|tool| tool.declaration().name == context.call.name)
                .ok_or_else(|| HookError::new("missing tool registration"))?
                .clone();
            self.port
                .authorize(context.call, registration)
                .await
                .map_err(|error| HookError::new(error.to_string()).with_source(error))
        })
    }

    fn after_tool_call(
        &self,
        context: ToolCallContext,
        result: AgentToolResult,
        cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<AgentToolResult, HookError>> {
        self.extensions
            .after_tool_call(plain_tool(context), result, cancellation)
    }

    fn transform_context(
        &self,
        messages: Vec<AgentMessage>,
        cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<AgentMessage>, HookError>> {
        Box::pin(async move {
            self.extensions
                .transform_context(plain_messages(messages), cancellation)
                .await
                .map(plain_messages)
        })
    }

    fn convert_to_llm(
        &self,
        messages: Vec<AgentMessage>,
        cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<Message>, HookError>> {
        Box::pin(async move {
            let mut converted = self
                .extensions
                .convert_to_llm(plain_messages(messages), cancellation)
                .await?;
            unique_history_ids(&mut converted)?;
            if let Some(limit) = self.context_budget {
                let bytes = serde_json::to_vec(&converted)
                    .map_err(|source| {
                        HookError::new("cannot measure model context").with_source(source)
                    })?
                    .len();
                if bytes > limit {
                    return Err(HookError::new(format!(
                        "model message context exceeds byte budget ({bytes} > {limit}); compact history before continuing"
                    )));
                }
            }
            Ok(converted)
        })
    }

    fn finish_step(
        &self,
        context: StepContext,
        cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<StepDecision, HookError>> {
        self.extensions
            .finish_step(plain_step(context), cancellation)
    }

    fn prepare_next_step(
        &self,
        context: StepContext,
        cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<NextStepUpdate, HookError>> {
        Box::pin(async move {
            self.gate().await?;
            // Enforce max_steps strictly by 1-based step index; in-step retries never reach here.
            self.run.check_next_step(context.step_index)?;
            let context = plain_step(context);
            let snapshot = self
                .port
                .context()
                .await
                .map_err(|error| HookError::new(error.to_string()).with_source(error))?;
            let base = snapshot.request;
            let mut update = self
                .extensions
                .prepare_next_step(context, cancellation)
                .await?;
            self.gate().await?;
            update.request = self.guard_update(update.request, base).await?;
            Ok(update)
        })
    }
}

// Model-provided IDs are scoped to an assistant entry in the journal. Providers
// require globally unique history IDs, so rename collisions only in the view.
fn unique_history_ids(messages: &mut [Message]) -> Result<(), HookError> {
    use std::collections::{BTreeMap, BTreeSet};
    let mut reserved: BTreeSet<String> = messages
        .iter()
        .filter_map(|message| match message {
            Message::Assistant(assistant) => Some(assistant),
            _ => None,
        })
        .flat_map(|assistant| {
            assistant
                .content
                .iter()
                .filter_map(|content| match content {
                    rpi_ai::AssistantContent::ToolCall(call) => Some(call.id.clone()),
                    _ => None,
                })
        })
        .collect();
    let mut seen = BTreeSet::new();
    let mut batch = BTreeMap::new();
    for (index, message) in messages.iter_mut().enumerate() {
        match message {
            Message::Assistant(assistant) => {
                batch.clear();
                for (block, content) in assistant.content.iter_mut().enumerate() {
                    if let rpi_ai::AssistantContent::ToolCall(call) = content {
                        let original = call.id.clone();
                        if original.is_empty() || batch.contains_key(&original) {
                            return Err(HookError::new(
                                "empty or duplicate tool identity within assistant entry",
                            ));
                        }
                        if !seen.insert(original.clone()) {
                            let base = format!("rpi_{index}_{block}");
                            let mut replacement = base.clone();
                            let mut suffix = 0u64;
                            while !reserved.insert(replacement.clone()) {
                                suffix += 1;
                                replacement = format!("{base}_{suffix}");
                            }
                            call.id = replacement;
                        }
                        batch.insert(original, call.id.clone());
                    }
                }
            }
            Message::ToolResult(result) => {
                if let Some(replacement) = batch.get(&result.tool_call_id) {
                    result.tool_call_id.clone_from(replacement);
                }
            }
            _ => {}
        }
    }
    Ok(())
}
