//! Formatting helpers for `rpi run` event output and TUI command notices.

use crate::command::Outcome;
use rpi_protocol::{ContentPart, Item, ItemDelta, Run, RunStatus, ServerEvent, ServerEventPayload};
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
        | Outcome::Started { .. }
        | Outcome::Steering(_)
        | Outcome::Queued(_)
        | Outcome::Cancelled(_)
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
        Outcome::Sessions(sessions) => {
            if sessions.is_empty() {
                lines.push("No sessions found.".into());
            } else {
                lines.push(format!("Sessions · {}", sessions.len()));
                for session in sessions {
                    let loaded = if session.loaded { "loaded" } else { "disk" };
                    let title = session
                        .title
                        .as_deref()
                        .map(|t| format!(" · {t}"))
                        .unwrap_or_default();
                    lines.push(format!(
                        "  {} [{:?}, {loaded}] ({}){title}",
                        session.id, session.status, session.model.id
                    ));
                }
                lines.push("Use /resume SESSION_ID to switch.".into());
            }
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
                lines.push(format!(
                    "{marker}{} <- {parent} [{}]",
                    node.item_id, node.item_type
                ));
            }
            if tree.head_item_id.is_none() {
                lines.push("* root".into());
            }
        }
        Outcome::Compacted { item, .. } => {
            lines.push(format!(
                "Compacted context; retained history starts at item {item}."
            ));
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
