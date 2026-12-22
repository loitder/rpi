//! Four-block deterministic context assembly, tool schema canonicalization, post-compaction
//! four-block rehydration, reversible prune placeholder projection, and `SessionContextView`
//! co-derivation.

use super::{
    BuildEnvironment, SessionContext,
    budget::{
        IMAGE_TOKEN_BUCKET, MESSAGE_ENVELOPE_TOKENS, WindowBudget, estimate_text_tokens,
        resolve_input_tokens,
    },
    canonical_model_id,
};
use crate::{SessionError, session::input::stored_parts_to_user_content};
use rpi_ai::{
    AnthropicContextEditing, ApiKind, AssistantContent, AssistantMessage, CacheHints,
    Context as AiContext, Message, RequestError, ResolvedModel, StopReason, SystemBlock,
    Tool as AiTool, ToolCall as AiToolCall, ToolResultMessage, TransformedMessages,
    Usage as AiUsage, UserContent, UserMessage, canonicalize_json_value,
    message::{MessageOrigin, ReplayMetadata, ThinkingContent},
    transform_messages,
};
use rpi_protocol::{
    ArtifactId, ContextBreakdownView, ContextBudgetView, ContextNodeStatus, ContextNodeView,
    ContextToolGroupView, ContextToolsView, ItemId, PruneReason, RuntimeBlockKind,
    RuntimeBlockView, SessionContextView, StepCacheStatsView, SystemBlockKind, SystemBlockView,
    ThinkingStatus, ToolDeclaration, ToolOrigin, ToolOriginKind, TreeNodeKind,
};
use rpi_session::{
    ArtifactStore, AssistantBlock, CompactionNode, DiscoveredInstruction, EnvDelta,
    EnvironmentSnapshot, FrozenEnvironment, HistoryNode, NodeKind, PruneTarget, SessionState,
    StepContextSummary, StoredPart, ToolResultNode,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// Static behavioral base prompt (zero dynamic `cwd` or environment interpolation).
pub(crate) const BASE_SYSTEM_PROMPT: &str = "You are rpi, a coding assistant. Inspect relevant files, make focused changes, verify your work when appropriate, and give concise factual answers. Refer to `<environment_context>` (and any subsequent `<environment_delta>` updates) for the active working directory, OS, shell, permission mode, sandbox boundary, and Git branch.";

/// Maximum total token budget spent rehydrating nested subdirectory `AGENTS.md` files after compaction.
const REHYDRATION_NESTED_BUDGET_TOKENS: u64 = 4_096;

#[derive(Debug, Clone)]
struct RunningEnv {
    permission_mode: Option<String>,
    sandbox: Option<String>,
    git_branch: Option<String>,
}

impl RunningEnv {
    fn from_snapshot(snap: Option<&EnvironmentSnapshot>) -> Self {
        match snap {
            Some(s) => Self {
                permission_mode: Some(s.runtime.permission_mode.clone()),
                sandbox: Some(s.runtime.sandbox.clone()),
                git_branch: s.runtime.git_branch.clone(),
            },
            None => Self {
                permission_mode: None,
                sandbox: None,
                git_branch: None,
            },
        }
    }

    fn apply_and_format_delta(&mut self, delta: &EnvDelta) -> Option<String> {
        let mut lines = Vec::new();
        if let Some(next_mode) = &delta.permission_mode {
            match &self.permission_mode {
                Some(prev) if prev != next_mode => {
                    lines.push(format!("permission_mode: {prev} -> {next_mode}"));
                }
                None => {
                    lines.push(format!("permission_mode: {next_mode}"));
                }
                _ => {}
            }
            self.permission_mode = Some(next_mode.clone());
        }
        if let Some(next_sandbox) = &delta.sandbox {
            match &self.sandbox {
                Some(prev) if prev != next_sandbox => {
                    lines.push(format!("sandbox: {prev} -> {next_sandbox}"));
                }
                None => {
                    lines.push(format!("sandbox: {next_sandbox}"));
                }
                _ => {}
            }
            self.sandbox = Some(next_sandbox.clone());
        }
        if let Some(next_branch) = &delta.git_branch {
            match &self.git_branch {
                Some(prev) if prev != next_branch => {
                    lines.push(format!("git_branch: {prev} -> {next_branch}"));
                }
                None => {
                    lines.push(format!("git_branch: (none) -> {next_branch}"));
                }
                _ => {}
            }
            self.git_branch = Some(next_branch.clone());
        }
        if lines.is_empty() {
            None
        } else {
            Some(format!(
                "<environment_delta>\n{}\n</environment_delta>",
                lines.join("\n")
            ))
        }
    }
}

pub(crate) fn build_session_context_impl(
    state: &SessionState,
    artifacts: &ArtifactStore,
    env: &BuildEnvironment<'_>,
) -> Result<SessionContext, SessionError> {
    let mut breakdown = ContextBreakdownView::default();

    // -------------------------------------------------------------------------
    // Block 1: Segmented static SystemBlocks
    // -------------------------------------------------------------------------
    let (system_blocks, system_views) = build_system_blocks(env, &mut breakdown);

    // -------------------------------------------------------------------------
    // Block 2: Deterministically sorted Tools + canonical JSON Schemas + prefix_hash
    // -------------------------------------------------------------------------
    let (ai_tools, tools_view) = build_tools(env, &mut breakdown);
    let prefix_hash = compute_prefix_hash(&system_blocks, &ai_tools);

    // -------------------------------------------------------------------------
    // Block 3 & 4: Active branch projection + 4-block post-compaction rehydration
    // -------------------------------------------------------------------------
    let all_active = state.active_nodes();
    let effective = state.effective_active_nodes();
    let effective_ids: BTreeSet<ItemId> = effective.iter().map(|n| n.id.clone()).collect();
    let effective_prunes = state.effective_prunes();
    let baseline_env = state.window_baseline_env();

    // Index all frozen DiscoveredInstruction entries along the active ancestor chain.
    let mut discovered_by_path: BTreeMap<String, &DiscoveredInstruction> = BTreeMap::new();
    for node in &all_active {
        if let NodeKind::ToolResult(tr) = &node.kind {
            for disc in &tr.discovered_instructions {
                discovered_by_path.insert(disc.path.clone(), disc);
            }
        }
    }

    // Pre-compute running environment state prior to each effective UserNode so `<environment_delta>`
    // transitions are accurate both before and after compaction checkpoints.
    let active_compaction_id: Option<&ItemId> = effective
        .first()
        .and_then(|first| matches!(first.kind, NodeKind::Compaction(_)).then_some(&first.id));
    let mut env_deltas_by_node: BTreeMap<ItemId, String> = BTreeMap::new();
    {
        let initial_snap = state
            .window_baseline_env_at(all_active.first().map(|n| &n.id))
            .or(baseline_env);
        let mut running = RunningEnv::from_snapshot(initial_snap);
        for node in &all_active {
            if Some(&node.id) == active_compaction_id {
                running = RunningEnv::from_snapshot(baseline_env);
            }
            if let NodeKind::User(user) = &node.kind
                && let Some(delta) = &user.env_delta
                && let Some(rendered) = running.apply_and_format_delta(delta)
            {
                env_deltas_by_node.insert(node.id.clone(), rendered);
            }
        }
    }

    // Build superseding verb map (`edit` / `write` / `read`) for clearer `[pruned: superseded ...]` notices.
    let superseding_verbs = compute_superseding_verbs(&effective);

    let mut raw_messages: Vec<Message> = Vec::with_capacity(effective.len() + 2);
    let mut injected_nested_paths: BTreeSet<String> = BTreeSet::new();
    let mut node_metrics: BTreeMap<ItemId, ProjectedNodeMetrics> = BTreeMap::new();
    let mut runtime_views: Vec<RuntimeBlockView> = Vec::new();
    let mut pruned_count: usize = 0;

    let mut effective_iter = effective.iter().copied().peekable();
    let mut prepended_initial_env = false;

    // Post-compaction 4-block rehydration when `effective[0]` is a `CompactionNode`.
    if let Some(first_node) = effective_iter.peek().copied()
        && let NodeKind::Compaction(compaction) = &first_node.kind
    {
        effective_iter.next();
        let mut rehydration_parts: Vec<UserContent> = Vec::new();

        // Rehydration Block 1: <compaction_checkpoint>
        let checkpoint_xml =
            format_compaction_checkpoint(compaction, env.frozen, &discovered_by_path);
        let checkpoint_tokens =
            estimate_text_tokens(&checkpoint_xml).saturating_add(MESSAGE_ENVELOPE_TOKENS);
        breakdown.compaction_summary = breakdown
            .compaction_summary
            .saturating_add(checkpoint_tokens);
        rehydration_parts.push(UserContent::Text(checkpoint_xml));

        // Rehydration Block 2: Frozen <environment_context> at compaction baseline
        if let Some(env_xml) = format_environment_context(state.cwd(), baseline_env) {
            let env_tok = estimate_text_tokens(&env_xml);
            breakdown.runtime_context = breakdown.runtime_context.saturating_add(env_tok);
            runtime_views.push(RuntimeBlockView {
                kind: RuntimeBlockKind::EnvironmentBaseline,
                item_id: Some(first_node.id.clone()),
                path: None,
                tokens: env_tok,
                bytes: env_xml.len(),
                text: Some(env_xml.clone()),
            });
            rehydration_parts.push(UserContent::Text(env_xml));
        }
        prepended_initial_env = true;

        // Rehydration Block 3: Controlled <nested_instructions> from ArtifactStore (<= 4,096 tokens)
        let mut used_nested_budget: u64 = 0;
        for path in &compaction.working_set.nested_instructions {
            if !injected_nested_paths.insert(path.clone()) {
                continue;
            }
            let Some(disc) = discovered_by_path.get(path) else {
                continue;
            };
            let content = read_artifact_utf8(artifacts, &disc.artifact_id)?;
            let full_tag = format_nested_instruction_full(&disc.path, &disc.artifact_id, &content);
            let full_tok = estimate_text_tokens(&full_tag);
            if used_nested_budget.saturating_add(full_tok) <= REHYDRATION_NESTED_BUDGET_TOKENS {
                used_nested_budget = used_nested_budget.saturating_add(full_tok);
                breakdown.runtime_context = breakdown.runtime_context.saturating_add(full_tok);
                runtime_views.push(RuntimeBlockView {
                    kind: RuntimeBlockKind::NestedInstructions,
                    item_id: Some(first_node.id.clone()),
                    path: Some(disc.path.clone()),
                    tokens: full_tok,
                    bytes: full_tag.len(),
                    text: Some(full_tag.clone()),
                });
                rehydration_parts.push(UserContent::Text(full_tag));
            } else {
                let omitted_tag = format_nested_instruction_omitted(&disc.path, &disc.artifact_id);
                let omitted_tok = estimate_text_tokens(&omitted_tag);
                breakdown.runtime_context = breakdown.runtime_context.saturating_add(omitted_tok);
                runtime_views.push(RuntimeBlockView {
                    kind: RuntimeBlockKind::NestedInstructions,
                    item_id: Some(first_node.id.clone()),
                    path: Some(disc.path.clone()),
                    tokens: omitted_tok,
                    bytes: omitted_tag.len(),
                    text: Some(omitted_tag.clone()),
                });
                rehydration_parts.push(UserContent::Text(omitted_tag));
            }
        }

        raw_messages.push(Message::User(UserMessage {
            content: rehydration_parts,
        }));

        node_metrics.insert(
            first_node.id.clone(),
            ProjectedNodeMetrics {
                status: ContextNodeStatus::Full,
                tokens: checkpoint_tokens,
                thinking_status: None,
                prune_reason: None,
                original_tokens: None,
                artifact_id: None,
            },
        );
    }

    // Rehydration Block 4 (or normal non-compacted active nodes): project retained nodes in order.
    let mut pending_batch_nested_blocks: Vec<UserContent> = Vec::new();

    while let Some(node) = effective_iter.next() {
        match &node.kind {
            NodeKind::User(user) => {
                let mut content = Vec::new();
                let mut node_tokens = MESSAGE_ENVELOPE_TOKENS;

                if !prepended_initial_env {
                    prepended_initial_env = true;
                    if let Some(env_xml) = format_environment_context(state.cwd(), baseline_env) {
                        let env_tok = estimate_text_tokens(&env_xml);
                        breakdown.runtime_context =
                            breakdown.runtime_context.saturating_add(env_tok);
                        node_tokens = node_tokens.saturating_add(env_tok);
                        runtime_views.push(RuntimeBlockView {
                            kind: RuntimeBlockKind::EnvironmentBaseline,
                            item_id: Some(node.id.clone()),
                            path: None,
                            tokens: env_tok,
                            bytes: env_xml.len(),
                            text: Some(env_xml.clone()),
                        });
                        content.push(UserContent::Text(env_xml));
                    }
                }

                if let Some(delta_xml) = env_deltas_by_node.get(&node.id) {
                    let delta_tok = estimate_text_tokens(delta_xml);
                    breakdown.runtime_context = breakdown.runtime_context.saturating_add(delta_tok);
                    node_tokens = node_tokens.saturating_add(delta_tok);
                    runtime_views.push(RuntimeBlockView {
                        kind: RuntimeBlockKind::EnvironmentDelta,
                        item_id: Some(node.id.clone()),
                        path: None,
                        tokens: delta_tok,
                        bytes: delta_xml.len(),
                        text: Some(delta_xml.clone()),
                    });
                    content.push(UserContent::Text(delta_xml.clone()));
                }

                let user_parts = stored_parts_to_user_content(&user.parts, artifacts)?;
                let user_part_tokens = estimate_stored_parts_tokens(&user.parts);
                breakdown.user_messages = breakdown
                    .user_messages
                    .saturating_add(user_part_tokens.saturating_add(MESSAGE_ENVELOPE_TOKENS));
                node_tokens = node_tokens.saturating_add(user_part_tokens);
                content.extend(user_parts);

                raw_messages.push(Message::User(UserMessage { content }));
                node_metrics.insert(
                    node.id.clone(),
                    ProjectedNodeMetrics {
                        status: ContextNodeStatus::Full,
                        tokens: node_tokens,
                        thinking_status: None,
                        prune_reason: None,
                        original_tokens: None,
                        artifact_id: None,
                    },
                );
            }
            NodeKind::Assistant(assistant) => {
                let origin_api = str_to_api_kind(&assistant.origin.api);
                let msg_origin = MessageOrigin {
                    provider: assistant.origin.provider.clone(),
                    api: origin_api,
                    model: assistant.origin.model.clone(),
                    endpoint: assistant.origin.endpoint.clone().unwrap_or_default(),
                };
                let same_origin = msg_origin == env.target_model.origin;
                let mut ai_blocks = Vec::with_capacity(assistant.content.len());
                let mut visible_tokens: u64 = 0;
                let mut retained_thinking_tokens: u64 = 0;
                let mut had_thinking = false;
                let mut any_retained = false;
                let mut any_visible = false;

                for block in &assistant.content {
                    match block {
                        AssistantBlock::Text { text } => {
                            any_visible = true;
                            visible_tokens =
                                visible_tokens.saturating_add(estimate_text_tokens(text));
                            ai_blocks.push(AssistantContent::Text(text.clone()));
                        }
                        AssistantBlock::Thinking {
                            thinking,
                            signature,
                        } => {
                            had_thinking = true;
                            let replay = signature.clone().map(ReplayMetadata::AnthropicSignature);
                            let retain = same_origin
                                && env.target_model.model.api == ApiKind::AnthropicMessages
                                && matches!(
                                    replay,
                                    None | Some(ReplayMetadata::AnthropicSignature(_))
                                );
                            if retain {
                                any_retained = true;
                                retained_thinking_tokens = retained_thinking_tokens
                                    .saturating_add(estimate_text_tokens(thinking));
                            }
                            ai_blocks.push(AssistantContent::Thinking(ThinkingContent {
                                text: thinking.clone(),
                                replay,
                            }));
                        }
                        AssistantBlock::RedactedThinking { data } => {
                            had_thinking = true;
                            let retain = same_origin
                                && env.target_model.model.api == ApiKind::AnthropicMessages;
                            if retain {
                                any_retained = true;
                                retained_thinking_tokens = retained_thinking_tokens
                                    .saturating_add(estimate_text_tokens(data));
                            }
                            ai_blocks.push(AssistantContent::RedactedThinking(
                                ReplayMetadata::AnthropicRedacted(data.clone()),
                            ));
                        }
                        AssistantBlock::ToolCall {
                            id,
                            name,
                            arguments,
                        } => {
                            any_visible = true;
                            let args_map = match arguments {
                                Value::Object(map) => map.clone(),
                                _ => serde_json::Map::new(),
                            };
                            let call_json =
                                serde_json::to_string(&(name, arguments)).unwrap_or_default();
                            visible_tokens =
                                visible_tokens.saturating_add(estimate_text_tokens(&call_json));
                            ai_blocks.push(AssistantContent::ToolCall(AiToolCall {
                                id: id.clone(),
                                name: name.clone(),
                                arguments: args_map,
                            }));
                        }
                    }
                }

                let will_be_dropped = !any_visible && !any_retained;
                let envelope = if will_be_dropped {
                    0
                } else {
                    MESSAGE_ENVELOPE_TOKENS
                };
                let effective_visible = if will_be_dropped {
                    0
                } else {
                    visible_tokens.saturating_add(envelope)
                };

                breakdown.assistant_text =
                    breakdown.assistant_text.saturating_add(effective_visible);
                breakdown.assistant_thinking = breakdown
                    .assistant_thinking
                    .saturating_add(retained_thinking_tokens);

                let thinking_status = if !had_thinking {
                    ThinkingStatus::None
                } else if any_retained {
                    ThinkingStatus::Retained
                } else {
                    ThinkingStatus::Stripped
                };

                raw_messages.push(Message::Assistant(AssistantMessage {
                    content: ai_blocks,
                    origin: msg_origin,
                    stop_reason: StopReason::Stop,
                    usage: AiUsage::default(),
                }));

                node_metrics.insert(
                    node.id.clone(),
                    ProjectedNodeMetrics {
                        status: ContextNodeStatus::Full,
                        tokens: effective_visible.saturating_add(retained_thinking_tokens),
                        thinking_status: Some(thinking_status),
                        prune_reason: None,
                        original_tokens: None,
                        artifact_id: None,
                    },
                );
            }
            NodeKind::ToolResult(tr) => {
                let raw_result_tokens =
                    estimate_text_tokens(&tr.content).saturating_add(MESSAGE_ENVELOPE_TOKENS);

                let (emitted_content, status, result_tokens, prune_reason, orig_tokens, art_id) =
                    if let Some(prune_target) = effective_prunes.get(&node.id).copied() {
                        pruned_count += 1;
                        let verb = superseding_verbs.get(&node.id).copied().unwrap_or("update");
                        let placeholder = format_pruned_placeholder(tr, prune_target, verb);
                        let p_tok = estimate_text_tokens(&placeholder)
                            .saturating_add(MESSAGE_ENVELOPE_TOKENS);
                        let eff_art = prune_target
                            .artifact_id
                            .clone()
                            .or_else(|| tr.artifact_id.clone());
                        (
                            placeholder,
                            ContextNodeStatus::Pruned,
                            p_tok,
                            Some(prune_target.reason),
                            Some(raw_result_tokens),
                            eff_art,
                        )
                    } else {
                        let st = if tr.truncated {
                            ContextNodeStatus::Truncated
                        } else {
                            ContextNodeStatus::Full
                        };
                        (
                            tr.content.clone(),
                            st,
                            raw_result_tokens,
                            None,
                            None,
                            tr.artifact_id.clone(),
                        )
                    };

                breakdown.tool_results = breakdown.tool_results.saturating_add(result_tokens);

                raw_messages.push(Message::ToolResult(ToolResultMessage {
                    tool_call_id: tr.call_id.clone(),
                    content: emitted_content,
                    is_error: tr.is_error,
                }));

                let mut extra_nested_tokens: u64 = 0;
                for disc in &tr.discovered_instructions {
                    if injected_nested_paths.insert(disc.path.clone()) {
                        let content = read_artifact_utf8(artifacts, &disc.artifact_id)?;
                        let tag =
                            format_nested_instruction_full(&disc.path, &disc.artifact_id, &content);
                        let tok = estimate_text_tokens(&tag);
                        breakdown.runtime_context = breakdown.runtime_context.saturating_add(tok);
                        extra_nested_tokens = extra_nested_tokens.saturating_add(tok);
                        runtime_views.push(RuntimeBlockView {
                            kind: RuntimeBlockKind::NestedInstructions,
                            item_id: Some(node.id.clone()),
                            path: Some(disc.path.clone()),
                            tokens: tok,
                            bytes: tag.len(),
                            text: Some(tag.clone()),
                        });
                        pending_batch_nested_blocks.push(UserContent::Text(tag));
                    }
                }

                // Flush discovered `<nested_instructions>` only after the last ToolResult of this
                // step batch so multi-tool steps never interleave a User message mid-batch.
                let next_is_tool_result = effective_iter
                    .peek()
                    .is_some_and(|next| matches!(next.kind, NodeKind::ToolResult(_)));
                if !next_is_tool_result && !pending_batch_nested_blocks.is_empty() {
                    let blocks = std::mem::take(&mut pending_batch_nested_blocks);
                    breakdown.runtime_context = breakdown
                        .runtime_context
                        .saturating_add(MESSAGE_ENVELOPE_TOKENS);
                    extra_nested_tokens =
                        extra_nested_tokens.saturating_add(MESSAGE_ENVELOPE_TOKENS);
                    raw_messages.push(Message::User(UserMessage { content: blocks }));
                }

                node_metrics.insert(
                    node.id.clone(),
                    ProjectedNodeMetrics {
                        status,
                        tokens: result_tokens.saturating_add(extra_nested_tokens),
                        thinking_status: None,
                        prune_reason,
                        original_tokens: orig_tokens,
                        artifact_id: art_id,
                    },
                );
            }
            NodeKind::Compaction(_) => {}
        }
    }

    // -------------------------------------------------------------------------
    // Step 4: Target-protocol message transformation & exact accounting
    // -------------------------------------------------------------------------
    let transformed = transform_messages_allowing_open_tail(&raw_messages, env.target_model)
        .map_err(|err| SessionError::Invalid(format!("context message transform failed: {err}")))?;

    // Build `SessionContextView.nodes` and `per_node_estimated_tokens` along `all_active`.
    let mut node_views: Vec<ContextNodeView> = Vec::with_capacity(all_active.len());
    let mut per_node_estimated_tokens: Vec<(ItemId, u64)> = Vec::with_capacity(all_active.len());

    for node in &all_active {
        let is_effective = effective_ids.contains(&node.id);
        let metrics = if is_effective {
            node_metrics
                .remove(&node.id)
                .unwrap_or(ProjectedNodeMetrics {
                    status: ContextNodeStatus::Full,
                    tokens: 0,
                    thinking_status: None,
                    prune_reason: None,
                    original_tokens: None,
                    artifact_id: None,
                })
        } else {
            ProjectedNodeMetrics {
                status: ContextNodeStatus::Compacted,
                tokens: 0,
                thinking_status: None,
                prune_reason: None,
                original_tokens: None,
                artifact_id: None,
            }
        };

        per_node_estimated_tokens.push((node.id.clone(), metrics.tokens));
        node_views.push(build_node_view(node, metrics));
    }

    let model_id = canonical_model_id(&env.target_model.model);
    let (current_input_tokens, source) = resolve_input_tokens(
        state,
        &model_id,
        &prefix_hash,
        &breakdown,
        &per_node_estimated_tokens,
    );

    let window_budget = WindowBudget::compute(
        env.target_model.model.context_window,
        env.target_model.model.max_output_tokens,
        env.options,
    );

    let cache_hints = build_cache_hints(state, env, window_budget);
    let budget_view = build_budget_view(state, env, window_budget, current_input_tokens, source);

    let step_summary = StepContextSummary {
        prefix_hash: prefix_hash.clone(),
        budget_source: source,
        input_tokens: current_input_tokens,
        breakdown: rpi_session::ContextTokenBreakdown {
            system: breakdown.system_total(),
            tools: breakdown.tools_total(),
            history: breakdown.history_total(),
        },
        pruned_count,
        thinking_stripped_count: transformed.report.thinking_stripped_count,
    };

    let model_context = AiContext {
        system: system_blocks,
        messages: transformed.messages,
        tools: ai_tools,
        cache: cache_hints,
    };

    let view = SessionContextView {
        session_id: state.session_id().clone(),
        loaded: env.loaded,
        environment_source: env.environment_source,
        model_id,
        head_item_id: state.tree().head().cloned(),
        record_seq: state.record_seq(),
        prefix_hash,
        budget: budget_view,
        breakdown,
        system: system_views,
        tools: tools_view,
        runtime: runtime_views,
        nodes: node_views,
    };

    Ok(SessionContext {
        model_context,
        step_summary,
        view,
    })
}

#[derive(Debug, Clone)]
struct ProjectedNodeMetrics {
    status: ContextNodeStatus,
    tokens: u64,
    thinking_status: Option<ThinkingStatus>,
    prune_reason: Option<PruneReason>,
    original_tokens: Option<u64>,
    artifact_id: Option<ArtifactId>,
}

fn build_system_blocks(
    env: &BuildEnvironment<'_>,
    breakdown: &mut ContextBreakdownView,
) -> (Vec<SystemBlock>, Vec<SystemBlockView>) {
    if let Some(override_blocks) = env.system_override {
        let mut blocks: Vec<SystemBlock> = override_blocks
            .iter()
            .filter(|b| !b.text.is_empty())
            .cloned()
            .collect();
        if env.options.prompt_caching
            && !blocks.iter().any(|b| b.cache_breakpoint)
            && let Some(last) = blocks.last_mut()
        {
            last.cache_breakpoint = true;
        }
        let views = blocks
            .iter()
            .map(|b| {
                let tok = estimate_text_tokens(&b.text);
                breakdown.system_base = breakdown.system_base.saturating_add(tok);
                SystemBlockView {
                    kind: SystemBlockKind::Base,
                    path: None,
                    count: None,
                    tokens: tok,
                    bytes: b.text.len(),
                    text: Some(b.text.clone()),
                    cache_breakpoint: b.cache_breakpoint,
                }
            })
            .collect();
        return (blocks, views);
    }

    let mut blocks = Vec::new();
    let mut views = Vec::new();

    if !env.frozen.base_system_prompt.trim().is_empty() {
        let text = env.frozen.base_system_prompt.clone();
        let tok = estimate_text_tokens(&text);
        let bytes = text.len();
        breakdown.system_base = breakdown.system_base.saturating_add(tok);
        blocks.push(SystemBlock::new(text.clone()));
        views.push(SystemBlockView {
            kind: SystemBlockKind::Base,
            path: None,
            count: None,
            tokens: tok,
            bytes,
            text: Some(text),
            cache_breakpoint: false,
        });
    }

    for entry in &env.frozen.instructions {
        if entry.content.trim().is_empty() {
            continue;
        }
        let formatted = format!(
            "# Project Instructions\n\n## Source: {}\n{}",
            entry.path,
            entry.content.trim_end()
        );
        let tok = estimate_text_tokens(&formatted);
        let bytes = formatted.len();
        breakdown.instructions = breakdown.instructions.saturating_add(tok);
        blocks.push(SystemBlock::new(formatted.clone()));
        views.push(SystemBlockView {
            kind: SystemBlockKind::AgentsMd,
            path: Some(entry.path.clone()),
            count: None,
            tokens: tok,
            bytes,
            text: Some(formatted),
            cache_breakpoint: false,
        });
    }

    if !env.frozen.skills.is_empty() {
        let mut lines = Vec::with_capacity(env.frozen.skills.len() + 1);
        lines.push("# Available Skills".to_owned());
        for skill in &env.frozen.skills {
            match skill
                .description
                .as_deref()
                .filter(|d| !d.trim().is_empty())
            {
                Some(desc) => {
                    lines.push(format!("- {}: {} (path: {})", skill.name, desc, skill.path));
                }
                None => lines.push(format!("- {} (path: {})", skill.name, skill.path)),
            }
        }
        let catalog = lines.join("\n");
        let tok = estimate_text_tokens(&catalog);
        let bytes = catalog.len();
        breakdown.skills_catalog = breakdown.skills_catalog.saturating_add(tok);
        blocks.push(SystemBlock::new(catalog));
        views.push(SystemBlockView {
            kind: SystemBlockKind::SkillsCatalog,
            path: None,
            count: Some(env.frozen.skills.len()),
            tokens: tok,
            bytes,
            text: None,
            cache_breakpoint: false,
        });
    }

    if env.options.prompt_caching {
        if let Some(last) = blocks.last_mut() {
            last.cache_breakpoint = true;
        }
        if let Some(last_view) = views.last_mut() {
            last_view.cache_breakpoint = true;
        }
    }

    (blocks, views)
}

/// Returns the deterministic sorting tuple `(ToolOriginKind, group_name, tool_name)` for a tool.
#[must_use]
pub(crate) fn tool_declaration_sort_key(decl: &ToolDeclaration) -> (ToolOriginKind, &str, &str) {
    let group = match &decl.origin {
        ToolOrigin::Extension { name } => name.as_str(),
        ToolOrigin::Mcp { server, .. } => server.as_str(),
        _ => "",
    };
    (decl.origin.origin_kind(), group, decl.name.as_str())
}

fn build_tools(
    env: &BuildEnvironment<'_>,
    breakdown: &mut ContextBreakdownView,
) -> (Vec<AiTool>, ContextToolsView) {
    let mut sorted: Vec<&ToolDeclaration> = env.frozen.tools.iter().collect();
    sorted.sort_by(|a, b| tool_declaration_sort_key(a).cmp(&tool_declaration_sort_key(b)));

    let mut ai_tools = Vec::with_capacity(sorted.len());
    let mut groups: Vec<ContextToolGroupView> = Vec::new();
    let mut total_tokens: u64 = 0;

    for decl in sorted {
        let params = canonicalize_json_value(
            decl.parameters
                .as_ref()
                .unwrap_or(&json!({ "type": "object" })),
        );
        let ai_tool = AiTool {
            name: decl.name.clone(),
            description: decl.description.clone(),
            parameters: params,
        };
        let encoded = serde_json::to_string(&ai_tool).unwrap_or_default();
        let tok = estimate_text_tokens(&encoded);
        total_tokens = total_tokens.saturating_add(tok);

        let origin_kind = decl.origin.origin_kind();
        match origin_kind {
            ToolOriginKind::Builtin => {
                breakdown.tools_builtin = breakdown.tools_builtin.saturating_add(tok);
            }
            ToolOriginKind::Extension | ToolOriginKind::Dynamic => {
                breakdown.tools_extension = breakdown.tools_extension.saturating_add(tok);
            }
            ToolOriginKind::Mcp => {
                breakdown.tools_mcp = breakdown.tools_mcp.saturating_add(tok);
            }
        }

        let (server, extension) = match &decl.origin {
            ToolOrigin::Mcp { server, .. } => (Some(server.clone()), None),
            ToolOrigin::Extension { name } => (None, Some(name.clone())),
            _ => (None, None),
        };

        if let Some(last_group) = groups.last_mut()
            && last_group.origin == origin_kind
            && last_group.server == server
            && last_group.extension == extension
        {
            last_group.count += 1;
            last_group.tokens = last_group.tokens.saturating_add(tok);
            last_group.names.push(decl.name.clone());
        } else {
            groups.push(ContextToolGroupView {
                origin: origin_kind,
                server,
                extension,
                count: 1,
                tokens: tok,
                names: vec![decl.name.clone()],
            });
        }

        ai_tools.push(ai_tool);
    }

    let cache_breakpoint = env.options.prompt_caching && !ai_tools.is_empty();
    let tools_view = ContextToolsView {
        total_count: ai_tools.len(),
        total_tokens,
        cache_breakpoint,
        groups,
    };

    (ai_tools, tools_view)
}

fn compute_prefix_hash(system: &[SystemBlock], tools: &[AiTool]) -> String {
    let mut hasher = Sha256::new();
    if let Ok(sys_bytes) = serde_json::to_vec(system) {
        hasher.update(&sys_bytes);
    }
    hasher.update(b"\x00");
    if let Ok(tool_bytes) = serde_json::to_vec(tools) {
        hasher.update(&tool_bytes);
    }
    let digest = hasher.finalize();
    let mut out = String::from("sha256:");
    for byte in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn build_cache_hints(
    state: &SessionState,
    env: &BuildEnvironment<'_>,
    window_budget: Option<WindowBudget>,
) -> CacheHints {
    let anthropic_context_editing = if env.options.provider_context_editing
        && env.target_model.model.api == ApiKind::AnthropicMessages
        && let Some(wb) = window_budget
    {
        Some(AnthropicContextEditing {
            trigger_input_tokens: wb.prune_at_tokens,
            keep_tool_uses: 6,
            clear_at_least_tokens: wb.prune_min_reclaim,
            keep_thinking_turns: 2,
        })
    } else {
        None
    };

    if env.options.prompt_caching {
        CacheHints {
            cache_breakpoints: true,
            prompt_cache_key: Some(format!("rpi:{}", state.session_id())),
            anthropic_context_editing,
        }
    } else {
        CacheHints {
            cache_breakpoints: false,
            prompt_cache_key: None,
            anthropic_context_editing,
        }
    }
}

#[allow(clippy::cast_precision_loss)]
fn build_budget_view(
    state: &SessionState,
    env: &BuildEnvironment<'_>,
    window_budget: Option<WindowBudget>,
    current_input_tokens: u64,
    source: rpi_protocol::BudgetSource,
) -> ContextBudgetView {
    let last_step_cache = state.last_step_telemetry().and_then(|tel| {
        if tel.usage.cache_read_tokens.is_none() && tel.usage.cache_write_tokens.is_none() {
            return None;
        }
        let read = tel.usage.cache_read_tokens.unwrap_or(0);
        let write = tel.usage.cache_write_tokens.unwrap_or(0);
        let denom = tel.usage.input_tokens.unwrap_or(0);
        let hit_rate = if denom > 0 {
            let raw = (read as f64 / denom as f64).clamp(0.0, 1.0);
            (raw * 100.0).round() / 100.0
        } else {
            0.0
        };
        Some(StepCacheStatsView {
            cache_read_tokens: read,
            cache_write_tokens: write,
            hit_rate,
        })
    });

    match window_budget {
        Some(wb) => {
            let utilization = (wb.usable_input_tokens > 0).then(|| {
                let raw = current_input_tokens as f64 / wb.usable_input_tokens as f64;
                (raw * 1000.0).round() / 1000.0
            });
            ContextBudgetView {
                context_window: Some(wb.context_window),
                max_output_tokens: env.target_model.model.max_output_tokens,
                safety_reserve_tokens: Some(wb.safety_reserve_tokens),
                usable_input_tokens: Some(wb.usable_input_tokens),
                current_input_tokens,
                source,
                utilization,
                prune_at_tokens: Some(wb.prune_at_tokens),
                compact_at_tokens: Some(wb.compact_at_tokens),
                last_step_cache,
            }
        }
        None => ContextBudgetView {
            context_window: None,
            max_output_tokens: env.target_model.model.max_output_tokens,
            safety_reserve_tokens: None,
            usable_input_tokens: None,
            current_input_tokens,
            source,
            utilization: None,
            prune_at_tokens: None,
            compact_at_tokens: None,
            last_step_cache,
        },
    }
}

fn build_node_view(node: &HistoryNode, metrics: ProjectedNodeMetrics) -> ContextNodeView {
    let preview = node.preview();
    match &node.kind {
        NodeKind::User(user) => ContextNodeView {
            item_id: node.id.clone(),
            node_kind: TreeNodeKind::User,
            status: metrics.status,
            tokens: metrics.tokens,
            delivery: Some(user.delivery),
            preview,
            thinking_status: None,
            tool_calls: Vec::new(),
            tool_name: None,
            origin: None,
            prune_reason: None,
            original_tokens: None,
            original_bytes: None,
            original_lines: None,
            artifact_id: None,
        },
        NodeKind::Assistant(assistant) => {
            let tool_calls = assistant
                .content
                .iter()
                .filter_map(|b| match b {
                    AssistantBlock::ToolCall { name, .. } => Some(name.clone()),
                    _ => None,
                })
                .collect();
            ContextNodeView {
                item_id: node.id.clone(),
                node_kind: TreeNodeKind::Assistant,
                status: metrics.status,
                tokens: metrics.tokens,
                delivery: None,
                preview,
                thinking_status: metrics.thinking_status,
                tool_calls,
                tool_name: None,
                origin: None,
                prune_reason: None,
                original_tokens: None,
                original_bytes: None,
                original_lines: None,
                artifact_id: None,
            }
        }
        NodeKind::ToolResult(tr) => ContextNodeView {
            item_id: node.id.clone(),
            node_kind: TreeNodeKind::ToolResult,
            status: metrics.status,
            tokens: metrics.tokens,
            delivery: None,
            preview,
            thinking_status: None,
            tool_calls: Vec::new(),
            tool_name: Some(tr.tool_name.clone()),
            origin: Some(tr.origin.origin_kind()),
            prune_reason: metrics.prune_reason,
            original_tokens: metrics.original_tokens,
            original_bytes: (metrics.status == ContextNodeStatus::Truncated)
                .then_some(tr.original_bytes)
                .flatten(),
            original_lines: (metrics.status == ContextNodeStatus::Truncated)
                .then_some(tr.original_lines)
                .flatten(),
            artifact_id: metrics.artifact_id,
        },
        NodeKind::Compaction(_) => ContextNodeView {
            item_id: node.id.clone(),
            node_kind: TreeNodeKind::Compaction,
            status: metrics.status,
            tokens: metrics.tokens,
            delivery: None,
            preview,
            thinking_status: None,
            tool_calls: Vec::new(),
            tool_name: None,
            origin: None,
            prune_reason: None,
            original_tokens: None,
            original_bytes: None,
            original_lines: None,
            artifact_id: None,
        },
    }
}

fn estimate_stored_parts_tokens(parts: &[StoredPart]) -> u64 {
    let mut total: u64 = 0;
    for part in parts {
        match part {
            StoredPart::Text { text } => {
                total = total.saturating_add(estimate_text_tokens(text));
            }
            StoredPart::Image { .. } => {
                total = total.saturating_add(IMAGE_TOKEN_BUCKET);
            }
            StoredPart::File { path, .. } => {
                total = total.saturating_add(estimate_text_tokens(path).saturating_add(3));
            }
        }
    }
    total
}

fn format_environment_context(cwd: &str, baseline: Option<&EnvironmentSnapshot>) -> Option<String> {
    let snap = baseline?;
    let mut lines = vec![
        "<environment_context>".to_owned(),
        format!("cwd: {cwd}"),
        format!("os: {}", snap.runtime.os),
        format!("shell: {}", snap.runtime.shell),
        format!("permission_mode: {}", snap.runtime.permission_mode),
        format!("sandbox: {}", snap.runtime.sandbox),
    ];
    if let Some(branch) = &snap.runtime.git_branch {
        lines.push(format!("git_branch: {branch}"));
    }
    lines.push("</environment_context>".to_owned());
    Some(lines.join("\n"))
}

fn format_compaction_checkpoint(
    compaction: &CompactionNode,
    frozen: &FrozenEnvironment,
    discovered_by_path: &BTreeMap<String, &DiscoveredInstruction>,
) -> String {
    let trimmed_summary = compaction.summary.trim();
    let body = if trimmed_summary.starts_with("## Continuation Summary") {
        trimmed_summary.to_owned()
    } else {
        format!("## Continuation Summary\n{trimmed_summary}")
    };

    let modified = if compaction.working_set.modified_files.is_empty() {
        "(none)".to_owned()
    } else {
        compaction.working_set.modified_files.join(", ")
    };
    let read_files = if compaction.working_set.read_files.is_empty() {
        "(none)".to_owned()
    } else {
        compaction.working_set.read_files.join(", ")
    };
    let skills = if compaction.working_set.active_skills.is_empty() {
        "(none)".to_owned()
    } else {
        compaction
            .working_set
            .active_skills
            .iter()
            .map(|name| {
                if let Some(entry) = frozen.skills.iter().find(|s| &s.name == name) {
                    format!("{name} ({})", entry.path)
                } else {
                    name.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let nested = if compaction.working_set.nested_instructions.is_empty() {
        "(none)".to_owned()
    } else {
        compaction
            .working_set
            .nested_instructions
            .iter()
            .map(|path| {
                if let Some(disc) = discovered_by_path.get(path) {
                    format!("{path} (artifact://{})", disc.artifact_id)
                } else {
                    path.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };

    format!(
        "<compaction_checkpoint summarized_through=\"{}\" retained_from=\"{}\" split_run=\"{}\">\n{body}\n\n## Working State (Auto-Tracked)\n- Modified files: {modified}\n- Read files: {read_files}\n- Active skills: {skills}\n- Nested instructions: {nested}\n</compaction_checkpoint>",
        compaction.summarized_through, compaction.retained_from, compaction.is_split_run
    )
}

fn format_nested_instruction_full(path: &str, artifact_id: &ArtifactId, content: &str) -> String {
    format!(
        "<nested_instructions path=\"{path}\" artifact=\"artifact://{artifact_id}\">\n{}\n</nested_instructions>",
        content.trim_end()
    )
}

fn format_nested_instruction_omitted(path: &str, artifact_id: &ArtifactId) -> String {
    format!(
        "<nested_instructions path=\"{path}\" artifact=\"artifact://{artifact_id}\" omitted=\"budget_exceeded\" />"
    )
}

fn read_artifact_utf8(
    artifacts: &ArtifactStore,
    artifact_id: &ArtifactId,
) -> Result<String, SessionError> {
    let blob = artifacts.read_bytes(artifact_id)?;
    String::from_utf8(blob.bytes).map_err(|_| {
        SessionError::Store(rpi_session::StoreError::NonTextArtifact(
            artifact_id.clone(),
        ))
    })
}

fn compute_superseding_verbs(effective: &[&HistoryNode]) -> BTreeMap<ItemId, &'static str> {
    let mut verbs = BTreeMap::new();
    for (idx, node) in effective.iter().enumerate() {
        let NodeKind::ToolResult(tr) = &node.kind else {
            continue;
        };
        let Some(target_path) = tr.target_path.as_deref() else {
            continue;
        };
        for newer in &effective[idx + 1..] {
            let NodeKind::ToolResult(newer_tr) = &newer.kind else {
                continue;
            };
            if newer_tr.is_error || newer_tr.target_path.as_deref() != Some(target_path) {
                continue;
            }
            let verb = match newer_tr.tool_name.as_str() {
                "edit" => Some("edit"),
                "write" => Some("write"),
                "read" => Some("read"),
                _ => None,
            };
            if let Some(v) = verb {
                verbs.insert(node.id.clone(), v);
                if v == "edit" || v == "write" {
                    break;
                }
            }
        }
    }
    verbs
}

fn format_pruned_placeholder(
    tr: &ToolResultNode,
    prune_target: &PruneTarget,
    superseding_verb: &str,
) -> String {
    let orig_bytes = tr.original_bytes.unwrap_or(tr.content.len() as u64);
    let orig_lines = tr
        .original_lines
        .unwrap_or_else(|| count_lines(&tr.content));
    let size = format_human_bytes(orig_bytes);
    let art = prune_target
        .artifact_id
        .as_ref()
        .or(tr.artifact_id.as_ref());

    match prune_target.reason {
        PruneReason::Superseded => {
            if let Some(path) = &tr.target_path
                && tr.tool_name == "read"
            {
                format!(
                    "[pruned: superseded by newer {superseding_verb} of {path}; original {orig_lines} lines ({size}); use read(path=\"{path}\") for latest content]"
                )
            } else if let Some(art_id) = art {
                format!(
                    "[pruned: superseded {} output; original {orig_lines} lines ({size}); inspect via read(path=\"artifact://{art_id}\", offset=1, limit=200)]",
                    tr.tool_name
                )
            } else {
                format!(
                    "[pruned: superseded {} output; original {orig_lines} lines ({size}); re-run {} for latest results]",
                    tr.tool_name, tr.tool_name
                )
            }
        }
        PruneReason::Aged | PruneReason::Manual => {
            let label = if prune_target.reason == PruneReason::Manual {
                "manually pruned"
            } else {
                "old"
            };
            let hint = if let Some(art_id) = art {
                format!("inspect via read(path=\"artifact://{art_id}\", offset=1, limit=200)")
            } else if let Some(path) = &tr.target_path {
                format!("use read(path=\"{path}\", offset=1, limit=200)")
            } else {
                format!("re-run {} if needed", tr.tool_name)
            };
            format!(
                "[pruned: {label} {} output cleared to save context; original {orig_lines} lines ({size}); {hint}]",
                tr.tool_name
            )
        }
    }
}

#[allow(clippy::cast_precision_loss)]
pub(crate) fn format_human_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

pub(crate) fn count_lines(text: &str) -> usize {
    if text.is_empty() {
        0
    } else {
        text.lines().count()
    }
}

#[must_use]
pub(crate) const fn api_kind_to_str(api: ApiKind) -> &'static str {
    match api {
        ApiKind::AnthropicMessages => "anthropic-messages",
        ApiKind::OpenAiChat => "openai-chat",
    }
}

#[must_use]
pub(crate) fn str_to_api_kind(s: &str) -> ApiKind {
    match s {
        "anthropic-messages" | "anthropic_messages" => ApiKind::AnthropicMessages,
        _ => ApiKind::OpenAiChat,
    }
}

/// Runs [`rpi_ai::transform_messages`], gracefully handling an in-flight trailing step whose
/// `AssistantMessage` has declared `ToolCall`s that are still awaiting execution or approval
/// (`context_view()` during `RequiresAction`/`Busy` or `inspect_offline()` on an interrupted log).
///
/// Any structural corruption in completed steps still fails strictly, and [`rpi_ai::Client::stream`]
/// independently re-validates full tool-result pairing before sending wire requests.
fn transform_messages_allowing_open_tail(
    raw_messages: &[Message],
    target: &ResolvedModel,
) -> Result<TransformedMessages, RequestError> {
    match transform_messages(raw_messages, target) {
        Ok(transformed) => Ok(transformed),
        Err(err) => {
            let Some((assistant_idx, assistant)) =
                raw_messages
                    .iter()
                    .enumerate()
                    .rev()
                    .find_map(|(idx, msg)| match msg {
                        Message::Assistant(assistant) => Some((idx, assistant)),
                        _ => None,
                    })
            else {
                return Err(err);
            };
            let tail = &raw_messages[assistant_idx + 1..];
            if !tail.iter().all(|m| matches!(m, Message::ToolResult(_))) {
                return Err(err);
            }
            let mut declared_calls = BTreeSet::new();
            for block in &assistant.content {
                if let AssistantContent::ToolCall(call) = block
                    && (call.id.is_empty()
                        || call.name.is_empty()
                        || !declared_calls.insert(call.id.as_str()))
                {
                    return Err(err);
                }
            }
            if declared_calls.is_empty() || tail.len() >= declared_calls.len() {
                return Err(err);
            }
            let mut seen_results = BTreeSet::new();
            for msg in tail {
                if let Message::ToolResult(res) = msg
                    && (!declared_calls.contains(res.tool_call_id.as_str())
                        || !seen_results.insert(res.tool_call_id.as_str()))
                {
                    return Err(err);
                }
            }
            if !target.model.capabilities.tool_calling {
                return Err(err);
            }

            let mut transformed = transform_messages(&raw_messages[..assistant_idx], target)?;
            let same = assistant.origin == target.origin;
            let mut filtered_blocks = Vec::with_capacity(assistant.content.len());
            for block in &assistant.content {
                match block {
                    AssistantContent::Thinking(thinking) => {
                        let retain = same
                            && target.model.api == ApiKind::AnthropicMessages
                            && matches!(
                                thinking.replay,
                                None | Some(ReplayMetadata::AnthropicSignature(_))
                            );
                        if retain {
                            transformed.report.thinking_retained_count += 1;
                            filtered_blocks.push(block.clone());
                        } else {
                            transformed.report.thinking_stripped_count += 1;
                        }
                    }
                    AssistantContent::RedactedThinking(replay) => {
                        let retain = same
                            && target.model.api == ApiKind::AnthropicMessages
                            && matches!(replay, ReplayMetadata::AnthropicRedacted(_));
                        if retain {
                            transformed.report.thinking_retained_count += 1;
                            filtered_blocks.push(block.clone());
                        } else {
                            transformed.report.thinking_stripped_count += 1;
                        }
                    }
                    AssistantContent::ToolCall(_) | AssistantContent::Text(_) => {
                        filtered_blocks.push(block.clone());
                    }
                }
            }
            if filtered_blocks.is_empty() {
                transformed.report.dropped_empty_assistants += 1;
            } else {
                let mut view = assistant.clone();
                view.content = filtered_blocks;
                transformed.messages.push(Message::Assistant(view));
            }
            transformed.messages.extend(tail.iter().cloned());
            Ok(transformed)
        }
    }
}
