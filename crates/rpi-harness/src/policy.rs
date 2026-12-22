//! Slim hook orchestration connecting `rpi-agent` steps and tool batches to four-layer context
//! governance, extension hooks, and `SessionOwner` authorization barriers.

use crate::{
    SessionError, WorkspaceOptions,
    context::govern::execute_compaction_plan,
    execution::{OverflowAction, PrepareStepOutcome, RunPort},
    run_policy::RunPolicy,
};
use rpi_agent::{
    AgentHooks, AgentMessage, AgentToolResult, BoxFuture, CancellationToken, HookError,
    ModelRetryContext, ModelRetryDecision, NextStepUpdate, RequestContext, RequestUpdate,
    StepContext, StepDecision, ToolBatchContext, ToolCallContext, ToolCallDecision,
};
use rpi_ai::{Message, StreamErrorKind};
use std::sync::Arc;

#[derive(Debug)]
pub(crate) struct SessionPolicy {
    run: Arc<RunPolicy>,
    extensions: Arc<dyn AgentHooks>,
    port: RunPort,
}

impl SessionPolicy {
    pub fn new(port: RunPort, settings: &WorkspaceOptions, run: Arc<RunPolicy>) -> Self {
        Self {
            run,
            extensions: crate::extensions::hooks(settings),
            port,
        }
    }

    async fn gate(&self) -> Result<(), HookError> {
        self.port.check().await.map_err(hook_err)
    }
}

fn hook_err(error: SessionError) -> HookError {
    HookError::new(error.to_string()).with_source(error)
}

impl AgentHooks for SessionPolicy {
    fn retry_model(
        &self,
        context: ModelRetryContext,
        cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<ModelRetryDecision, HookError>> {
        Box::pin(async move {
            self.gate().await?;

            // Layer 4: ContextOverflow bounded 2-level in-step recovery & hard circuit breaker.
            if context.error.kind() == StreamErrorKind::ContextOverflow {
                let action = self
                    .port
                    .begin_overflow_recovery()
                    .await
                    .map_err(hook_err)?;
                let decision = match action {
                    OverflowAction::RetryAfterLevel1Prune => ModelRetryDecision::Retry,
                    OverflowAction::RunLevel2Compact {
                        plan,
                        client,
                        model,
                        tokens_before,
                        usable_input,
                    } => {
                        let summary_res =
                            execute_compaction_plan(&client, &model, &plan, cancellation.clone())
                                .await
                                .map_err(|e| e.to_string());
                        self.port
                            .finish_overflow_level2(*plan, summary_res, tokens_before, usable_input)
                            .await
                            .map_err(hook_err)?
                    }
                };
                self.gate().await?;
                return Ok(decision);
            }

            // Standard transient network/HTTP retry (independent of overflow recovery count).
            let overflow_retries = self.port.step_overflow_retries().await.map_err(hook_err)?;
            let transient_retries = context.retries.saturating_sub(overflow_retries);
            let base = self
                .run
                .retry_transient_model(&context, transient_retries, cancellation.clone())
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
        _initial: RequestContext,
        cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<RequestUpdate, HookError>> {
        Box::pin(async move {
            self.gate().await?;

            // Run Layer 2 Prune + Layer 3 Auto-Compact + 4-block context assembly and freeze
            // `(head_before, step_summary)` on `ActiveRun` prior to inference.
            let authoritative = loop {
                match self.port.prepare_step().await.map_err(hook_err)? {
                    PrepareStepOutcome::Ready(request_ctx) => break request_ctx,
                    PrepareStepOutcome::NeedCompaction {
                        plan,
                        client,
                        model,
                        compact_at_tokens,
                    } => {
                        let summary =
                            execute_compaction_plan(&client, &model, &plan, cancellation.clone())
                                .await
                                .map_err(hook_err)?;
                        self.port
                            .commit_compaction(*plan, summary, Some(compact_at_tokens))
                            .await
                            .map_err(hook_err)?;
                    }
                }
            };

            let ext_update = self
                .extensions
                .prepare_request(authoritative.clone(), cancellation)
                .await?;
            self.gate().await?;

            let has_ext_changes = ext_update.context.is_some()
                || ext_update.model.is_some()
                || ext_update.options.is_some();
            let effective_update = if has_ext_changes {
                self.port
                    .persist_hook_update(authoritative.clone(), ext_update, true)
                    .await
                    .map_err(hook_err)?
            } else {
                ext_update
            };

            Ok(RequestUpdate {
                context: Some(effective_update.context.unwrap_or(authoritative.context)),
                model: effective_update.model,
                options: effective_update.options,
            })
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
                .before_tool_call(context.clone(), cancellation)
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
                .map_err(hook_err)
        })
    }

    fn after_tool_call(
        &self,
        context: ToolCallContext,
        result: AgentToolResult,
        cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<AgentToolResult, HookError>> {
        Box::pin(async move {
            let call = context.call.clone();
            let updated = self
                .extensions
                .after_tool_call(context, result, cancellation)
                .await?;
            self.port
                .stage_a_recheck(call, updated)
                .await
                .map_err(hook_err)
        })
    }

    fn after_tool_batch(
        &self,
        context: ToolBatchContext,
        results: Vec<AgentToolResult>,
        cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<AgentToolResult>, HookError>> {
        Box::pin(async move {
            let calls = context.calls.clone();
            let updated = self
                .extensions
                .after_tool_batch(context, results, cancellation)
                .await?;
            self.port
                .stage_b_fold(calls, updated)
                .await
                .map_err(hook_err)
        })
    }

    fn transform_context(
        &self,
        messages: Vec<AgentMessage>,
        cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<AgentMessage>, HookError>> {
        self.extensions.transform_context(messages, cancellation)
    }

    fn convert_to_llm(
        &self,
        messages: Vec<AgentMessage>,
        cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<Message>, HookError>> {
        self.extensions.convert_to_llm(messages, cancellation)
    }

    fn finish_step(
        &self,
        context: StepContext,
        cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<StepDecision, HookError>> {
        self.extensions.finish_step(context, cancellation)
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
            let base = self
                .port
                .snapshot_request_context()
                .await
                .map_err(hook_err)?;
            let mut update = self
                .extensions
                .prepare_next_step(context, cancellation)
                .await?;
            self.gate().await?;

            let synthetic_users = update
                .messages
                .iter()
                .filter(|m| matches!(m, AgentMessage::Model(Message::User(_))))
                .count();
            if synthetic_users > 0 {
                self.port
                    .record_synthetic_users(synthetic_users)
                    .await
                    .map_err(hook_err)?;
            }

            let has_req_changes = update.request.context.is_some()
                || update.request.model.is_some()
                || update.request.options.is_some();
            if has_req_changes {
                update.request = self
                    .port
                    .persist_hook_update(base, update.request, false)
                    .await
                    .map_err(hook_err)?;
            }
            Ok(update)
        })
    }
}
