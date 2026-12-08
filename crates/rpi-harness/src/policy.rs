//! Explicit ordering of built-in execution policy and application extensions.
use crate::{
    WorkspaceOptions,
    compaction::AutoCompact,
    run_policy::RunPolicy,
    session::{plain_message, plain_messages},
};
use rpi_agent::{
    AgentContext, AgentHooks, AgentMessage, AgentToolResult, AgentTurnContext, BoxFuture,
    CancellationToken, HookError, ModelRetryContext, ModelRetryDecision, NextTurnUpdate,
    RequestContext, RequestUpdate, ToolCallContext, ToolCallDecision, TurnDecision, TurnOutcome,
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
            run: run.clone(),
            extensions: crate::extensions::hooks(settings),
            compaction: settings.auto_compact.then(|| {
                AutoCompact::new(
                    client,
                    port.clone(),
                    settings
                        .context_budget
                        .expect("validated compaction budget"),
                    run,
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

fn plain_turn(mut context: AgentTurnContext) -> AgentTurnContext {
    context.context = plain_context(context.context);
    context.new_messages = plain_messages(context.new_messages);
    if let TurnOutcome::Failed(error) = context.outcome {
        context.outcome = TurnOutcome::Failed(error.map_messages(plain_message));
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
            self.run.reserve_request()?;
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
                .before_tool_call(plain_tool(context), cancellation)
                .await?;
            self.gate().await?;
            Ok(decision)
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
            let converted = self
                .extensions
                .convert_to_llm(plain_messages(messages), cancellation)
                .await?;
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
    fn finish_turn(
        &self,
        context: AgentTurnContext,
        cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<TurnDecision, HookError>> {
        self.extensions
            .finish_turn(plain_turn(context), cancellation)
    }
    fn prepare_next_turn(
        &self,
        context: AgentTurnContext,
        cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<NextTurnUpdate, HookError>> {
        Box::pin(async move {
            self.gate().await?;
            let context = plain_turn(context);
            let snapshot = self
                .port
                .context()
                .await
                .map_err(|error| HookError::new(error.to_string()).with_source(error))?;
            let base = snapshot.request;
            let mut update = self
                .extensions
                .prepare_next_turn(context, cancellation)
                .await?;
            self.gate().await?;
            update.request = self.guard_update(update.request, base).await?;
            Ok(update)
        })
    }
}
