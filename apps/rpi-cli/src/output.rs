//! Formatting helpers for `rpi run` event output and TUI command notices.

use crate::command::Outcome;
use rpi_protocol::{
    BudgetSource, ContentPart, ContextNodeStatus, Item, ItemDelta, Run, RunStatus, ServerEvent,
    ServerEventPayload, SessionContextView,
};
use std::{
    io::{self, Write},
    process::ExitCode,
};

/// Emits one raw [`ServerEvent`] JSON line to stdout (zero private wrapper fields).
pub(crate) fn emit_server_event(event: &ServerEvent) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string(event)?);
    Ok(())
}

/// Renders incremental progress for non-JSON `rpi run` on stderr.
pub(crate) fn render_run_event_stderr(event: &ServerEvent, verbose: bool) {
    match &event.payload {
        ServerEventPayload::StepRetrying { attempt, error, .. } => {
            eprintln!(
                "\nrpi: previous model draft discarded; retry {attempt}: {}",
                error.message
            );
        }
        ServerEventPayload::ItemDelta {
            delta: ItemDelta::ReasoningDelta { text },
            ..
        } if verbose => {
            eprint!("{text}");
            let _ = io::stderr().flush();
        }
        ServerEventPayload::ItemDelta {
            delta: ItemDelta::ToolOutputDelta { update },
            ..
        } if verbose => {
            if let Some(text) = update["text"].as_str() {
                eprint!("{text}");
                let _ = io::stderr().flush();
            }
        }
        ServerEventPayload::ItemStarted { item, .. } => {
            if let Item::ToolCall { tool_name, .. } = item.as_ref() {
                if verbose {
                    eprintln!("[{tool_name}] preparing");
                }
            } else if verbose && matches!(item.as_ref(), Item::Reasoning { .. }) {
                eprint!("[thinking] ");
                let _ = io::stderr().flush();
            }
        }
        ServerEventPayload::ItemCompleted { item, .. } => match item.as_ref() {
            Item::ToolCall {
                tool_name,
                output,
                is_error,
                ..
            } if verbose => {
                let status = if is_error.unwrap_or(false) {
                    "failed"
                } else {
                    "finished"
                };
                let content = output
                    .as_deref()
                    .unwrap_or(&[])
                    .iter()
                    .filter_map(|part| match part {
                        ContentPart::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                if content.is_empty() {
                    eprintln!("[{tool_name}] {status}");
                } else {
                    eprintln!("[{tool_name}] {status}\n{content}");
                }
            }
            Item::Reasoning { .. } if verbose => {
                eprintln!();
            }
            _ => {}
        },
        ServerEventPayload::StepCompleted { step } if verbose && !step.usage.is_empty() => {
            let input = step.usage.input_tokens.unwrap_or(0);
            let output = step.usage.output_tokens.unwrap_or(0);
            let reasoning = step.usage.reasoning_tokens.unwrap_or(0);
            if reasoning > 0 {
                eprintln!(
                    "[step {}] tokens: in={input} out={output} reasoning={reasoning}",
                    step.step_index
                );
            } else {
                eprintln!("[step {}] tokens: in={input} out={output}", step.step_index);
            }
        }
        ServerEventPayload::ContextPruned {
            trigger,
            pruned_count,
            saved_tokens,
            ..
        } if verbose && *pruned_count > 0 => {
            eprintln!(
                "[context] pruned {pruned_count} tool output(s) ({trigger:?}, saved ~{saved_tokens} tokens)"
            );
        }
        ServerEventPayload::StreamResyncRequired { .. } if verbose => {
            eprintln!("rpi: event stream resync required; execution continues");
        }
        _ => {}
    }
}

/// Prints the final settled run output (stdout) and any error/incomplete diagnostics (stderr).
pub(crate) fn render_run_settled(run: &Run) {
    if run.status == RunStatus::Completed
        && let Some(text) = run.output_text.as_deref()
        && !text.is_empty()
    {
        println!("{text}");
    }
    if let Some(details) = &run.incomplete_details {
        eprintln!("rpi: run incomplete ({:?})", details.reason);
    }
    if let Some(error) = &run.error {
        eprintln!("rpi: {}", error.message);
    }
}

/// Maps a terminal [`Run`] status to the canonical CLI exit code.
pub(crate) fn exit_code(run: &Run) -> ExitCode {
    match run.status {
        RunStatus::Completed => ExitCode::SUCCESS,
        RunStatus::Cancelled => ExitCode::from(130),
        _ => ExitCode::FAILURE,
    }
}

/// Formats a TUI slash-command [`Outcome`] into human-readable notice lines.
pub(crate) fn format_command_outcome(outcome: &Outcome) -> anyhow::Result<Vec<String>> {
    let mut lines = Vec::new();
    match outcome {
        Outcome::ApprovalResponded
        | Outcome::Started
        | Outcome::Steering
        | Outcome::Queued
        | Outcome::Cancelled
        | Outcome::Switched(_)
        | Outcome::Skills(_)
        | Outcome::PermissionsPanel(_)
        | Outcome::ExitRequested => {}
        Outcome::SessionUpdated(session) => {
            lines.push(format!(
                "Session {} updated (model: {}).",
                session.id, session.model.id
            ));
        }
        Outcome::Snapshot(session) => {
            lines.push(serde_json::to_string_pretty(session)?);
        }
        Outcome::SessionsPanel { .. } => {}
        Outcome::SessionDeleted(id) => {
            lines.push(format!("Deleted session {id}."));
        }
        Outcome::Models(models) => {
            if models.is_empty() {
                lines.push("No models configured.".into());
            } else {
                lines.push(format!("Models · {}", models.len()));
                for model in models {
                    let default_tag = if model.is_default { " (default)" } else { "" };
                    lines.push(format!(
                        "  {} [{}/{}]{default_tag}",
                        model.id, model.provider, model.api
                    ));
                }
                lines.push("Use /model MODEL_ID to switch while idle.".into());
            }
        }
        Outcome::CheckedOut(resp) => {
            let head = resp
                .head_item_id
                .as_ref()
                .map_or_else(|| "root".into(), ToString::to_string);
            lines.push(format!("Checked out {head}."));
        }
        Outcome::Tree(tree) => {
            for node in &tree.nodes {
                let parent = node
                    .parent_item_id
                    .as_ref()
                    .map_or_else(|| "root".into(), ToString::to_string);
                let marker = if tree.head_item_id.as_ref() == Some(&node.item_id) {
                    "* "
                } else {
                    "  "
                };
                let preview = node
                    .preview
                    .as_deref()
                    .map(|p| format!(" — {p}"))
                    .unwrap_or_default();
                lines.push(format!(
                    "{marker}{} <- {parent} [{:?}]{preview}",
                    node.item_id, node.node_kind
                ));
            }
            if tree.head_item_id.is_none() {
                lines.push("* root".into());
            }
        }
        Outcome::Context(view) => {
            lines.extend(format_context_view(view));
        }
        Outcome::Pruned(resp) => {
            if resp.pruned_count == 0 {
                lines.push("No historical tool outputs eligible to prune.".into());
            } else {
                lines.push(format!(
                    "Pruned {} tool output(s), saving ~{} tokens.",
                    resp.pruned_count, resp.saved_tokens
                ));
            }
        }
        Outcome::Compacted(resp) => {
            if let Item::Compaction {
                retained_from_item_id,
                ..
            } = &resp.compaction_item
            {
                lines.push(format!(
                    "Compacted context; retained history starts at item {retained_from_item_id}."
                ));
            } else {
                lines.push("Compacted context.".into());
            }
        }
        Outcome::PermissionsUpdated(view) => {
            lines.push(format!(
                "Permission mode updated to {:?} (sandbox: {}, trust: {}).",
                view.mode, view.sandbox_mode, view.workspace_trust
            ));
        }
        Outcome::GrantsRevoked {
            grant_id,
            revoked_count,
        } => {
            if let Some(id) = grant_id {
                if *revoked_count > 0 {
                    lines.push(format!("Revoked session grant `{id}`."));
                } else {
                    lines.push(format!("No active session grant matched `{id}`."));
                }
            } else {
                lines.push(format!("Cleared {revoked_count} live session grant(s)."));
            }
        }
        Outcome::Help(text) => {
            lines.push(text.clone());
        }
    }
    Ok(lines)
}

fn format_context_view(view: &SessionContextView) -> Vec<String> {
    const BAR_WIDTH: usize = 24;
    let source = match view.budget.source {
        BudgetSource::ProviderAnchored => "provider_anchored",
        BudgetSource::Estimated => "estimated",
    };
    let state_tag = if view.loaded { "loaded" } else { "offline" };
    let mut lines = Vec::with_capacity(18);
    lines.push(format!(
        "Context · {} ({source}, {state_tag})",
        view.model_id
    ));

    if let (Some(usable), Some(util)) = (view.budget.usable_input_tokens, view.budget.utilization) {
        let clamped = util.clamp(0.0, 1.0);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped in [0.0, 1.0] multiplied by small BAR_WIDTH"
        )]
        let filled = ((clamped * BAR_WIDTH as f64).round() as usize).min(BAR_WIDTH);
        let bar = format!(
            "[{}{}] {:>5.1}%",
            "#".repeat(filled),
            ".".repeat(BAR_WIDTH - filled),
            util * 100.0
        );
        lines.push(format!(
            "  Budget:   {bar}  {} / {} usable tokens",
            view.budget.current_input_tokens, usable
        ));
        let window = view.budget.context_window.unwrap_or(0);
        let max_out = view.budget.max_output_tokens.unwrap_or(0);
        let reserve = view.budget.safety_reserve_tokens.unwrap_or(0);
        let prune_at = view.budget.prune_at_tokens.unwrap_or(0);
        let compact_at = view.budget.compact_at_tokens.unwrap_or(0);
        lines.push(format!(
            "  Window:   {window} total (max_out={max_out}, reserve={reserve}, prune_at={prune_at}, compact_at={compact_at})"
        ));
    } else {
        let max_out = view
            .budget
            .max_output_tokens
            .map_or_else(|| "unset".into(), |n| n.to_string());
        lines.push(format!(
            "  Budget:   {} input tokens (context_window=unknown, max_out={max_out})",
            view.budget.current_input_tokens
        ));
    }

    if let Some(cache) = &view.budget.last_step_cache {
        lines.push(format!(
            "  Cache:    {:.1}% hit (read={} · write={})",
            cache.hit_rate * 100.0,
            cache.cache_read_tokens,
            cache.cache_write_tokens
        ));
    }

    let b = &view.breakdown;
    lines.push(format!(
        "  System:   {} tok (base={}, instructions={}, skills_catalog={})",
        b.system_total(),
        b.system_base,
        b.instructions,
        b.skills_catalog
    ));
    lines.push(format!(
        "  Tools:    {} tok across {} tools (builtin={}, extension={}, mcp={})",
        b.tools_total(),
        view.tools.total_count,
        b.tools_builtin,
        b.tools_extension,
        b.tools_mcp
    ));
    lines.push(format!(
        "  History:  {} tok (compaction={}, runtime_ctx={}, user={}, assistant_text={}, thinking={}, tool_results={})",
        b.history_total(),
        b.compaction_summary,
        b.runtime_context,
        b.user_messages,
        b.assistant_text,
        b.assistant_thinking,
        b.tool_results
    ));

    let mut full = 0usize;
    let mut truncated = 0usize;
    let mut pruned = 0usize;
    let mut compacted = 0usize;
    for node in &view.nodes {
        match node.status {
            ContextNodeStatus::Full => full += 1,
            ContextNodeStatus::Truncated => truncated += 1,
            ContextNodeStatus::Pruned => pruned += 1,
            ContextNodeStatus::Compacted => compacted += 1,
        }
    }
    lines.push(format!(
        "  Nodes:    {} active-branch (full={full}, truncated={truncated}, pruned={pruned}, compacted={compacted})",
        view.nodes.len()
    ));
    lines
}
