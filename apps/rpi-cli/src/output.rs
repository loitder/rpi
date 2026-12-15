use crate::args::Output;
use rpi_harness::SessionHandle;
use rpi_protocol::{
    ApprovalDecision, ContentPart, Item, ItemDelta, Run, RunStatus, ServerEvent, ServerEventPayload,
};
use serde_json::json;
use std::{
    io::{self, Write},
    process::ExitCode,
};
use tokio::sync::broadcast;

pub(crate) fn announce_session(handle: &SessionHandle, args: &Output, interactive: bool) {
    if args.json {
        emit(json!({"type":"session","snapshot":handle.snapshot()}));
    } else if interactive {
        eprintln!("rpi: session {}; /help for commands", handle.session_id());
    }
    if interactive {
        prompt_marker(args);
    }
}

pub(crate) fn prompt_marker(args: &Output) {
    if !args.json {
        eprint!("rpi> ");
        let _ = io::stderr().flush();
    }
}

pub(crate) fn display_event(
    event: Result<ServerEvent, broadcast::error::RecvError>,
    args: &Output,
    streamed: Option<&mut String>,
) {
    match event {
        Ok(event) => {
            if args.json {
                emit(json!({"type":"event","event":event}));
            } else if streamed.is_some() || args.verbose {
                match event.payload {
                    ServerEventPayload::StepRetrying { attempt, error, .. } => {
                        if let Some(streamed) = streamed {
                            streamed.clear();
                        }
                        eprintln!(
                            "\nrpi: previous model draft discarded; retry {attempt}: {}",
                            error.message
                        );
                    }
                    ServerEventPayload::ItemDelta {
                        delta: ItemDelta::TextDelta { text },
                        ..
                    } => {
                        if let Some(streamed) = streamed {
                            streamed.push_str(&text);
                            print!("{text}");
                            let _ = io::stdout().flush();
                        }
                    }
                    ServerEventPayload::ItemDelta {
                        delta: ItemDelta::ReasoningDelta { text },
                        ..
                    } => {
                        if args.verbose {
                            eprint!("{text}");
                            let _ = io::stderr().flush();
                        }
                    }
                    ServerEventPayload::ItemDelta {
                        delta: ItemDelta::ToolOutputDelta { update },
                        ..
                    } => {
                        if let Some(text) = update["text"].as_str() {
                            eprint!("{text}");
                        }
                    }
                    ServerEventPayload::ItemStarted { item, .. } => {
                        if let Item::ToolCall { tool_name, .. } = item.as_ref() {
                            eprintln!("[{tool_name}] preparing");
                        } else if args.verbose && matches!(item.as_ref(), Item::Reasoning { .. }) {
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
                        } => {
                            let status = if is_error.unwrap_or(false) {
                                "failed"
                            } else {
                                "finished"
                            };
                            if args.verbose {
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
                                eprintln!("[{tool_name}] {status}\n{content}");
                            } else {
                                eprintln!("[{tool_name}] {status}");
                            }
                        }
                        Item::Reasoning { .. } if args.verbose => {
                            eprintln!();
                        }
                        _ => {}
                    },
                    ServerEventPayload::StepCompleted { step } => {
                        if args.verbose && !step.usage.is_empty() {
                            let input = step.usage.input_tokens.unwrap_or(0);
                            let output = step.usage.output_tokens.unwrap_or(0);
                            let reasoning = step.usage.reasoning_tokens.unwrap_or(0);
                            if reasoning > 0 {
                                eprintln!(
                                    "[step {}] tokens: in={input} out={output} reasoning={reasoning}",
                                    step.step_index
                                );
                            } else {
                                eprintln!(
                                    "[step {}] tokens: in={input} out={output}",
                                    step.step_index
                                );
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        Err(broadcast::error::RecvError::Lagged(skipped)) => {
            if args.json {
                emit(json!({"type":"lagged","skipped":skipped,"resync":"/status"}));
            } else if args.verbose {
                eprintln!("rpi: progress skipped; execution continues");
            }
        }
        Err(broadcast::error::RecvError::Closed) => {}
    }
}

pub(crate) fn settled(handle: &SessionHandle, run: &Run, args: &Output, streamed: Option<&str>) {
    if args.json {
        emit(
            json!({"type":"result","session_id":handle.session_id(),"result":run,"snapshot":handle.snapshot()}),
        );
    } else {
        let streamed = streamed.unwrap_or_default();
        if !streamed.is_empty() {
            println!();
        }
        let text = run.output_text.as_deref().unwrap_or_default();
        if !text.is_empty()
            && run.status == RunStatus::Completed
            && (streamed.is_empty() || !streamed.ends_with(text))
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
}

pub(crate) fn emit(value: serde_json::Value) {
    println!("{value}");
}

pub(crate) fn report_error(json: bool, message: &str) {
    if json {
        emit(json!({"type":"error","message":message}));
    } else {
        eprintln!("rpi: {message}");
    }
}

pub(crate) fn exit_code(run: &Run) -> ExitCode {
    match run.status {
        RunStatus::Completed => ExitCode::SUCCESS,
        RunStatus::Cancelled => ExitCode::from(130),
        _ => ExitCode::FAILURE,
    }
}

pub(crate) fn command_result(
    result: &crate::command::Outcome,
    json_output: bool,
) -> anyhow::Result<Vec<String>> {
    use crate::command::Outcome;
    let mut lines = Vec::new();
    let record = match result {
        Outcome::Approvals(requests) => {
            if !json_output {
                for request in requests {
                    lines.push(format_approval(request));
                }
                if requests.is_empty() {
                    lines.push("No pending approvals.".into());
                }
            }
            json!({"type":"approvals","requests":requests})
        }
        Outcome::ApprovalResponded(id) => {
            lines.push(format!("Approval {id} resolved."));
            json!({"type":"approval_responded","approval_id":id})
        }
        Outcome::Started { session_id, run_id } => {
            json!({"type":"accepted","session_id":session_id,"run_id":run_id})
        }
        Outcome::Steering(run_id) => json!({"type":"steering_accepted","run_id":run_id}),
        Outcome::Queued(run_id) => json!({"type":"queued","run_id":run_id}),
        Outcome::Cancelled(run_id) => json!({"type":"cancel_requested","run_id":run_id}),
        Outcome::Snapshot(snapshot) | Outcome::CheckedOut(snapshot) => {
            if !json_output && matches!(result, Outcome::Snapshot(_)) {
                lines.push(serde_json::to_string_pretty(snapshot)?);
            }
            json!({"type":"snapshot","snapshot":snapshot})
        }
        Outcome::Tree(tree) => {
            if !json_output {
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
            json!({"type":"tree","tree":tree})
        }
        Outcome::Compacted {
            item,
            compaction_item,
            snapshot,
        } => {
            lines.push(format!(
                "Compacted context; retained history starts at item {item}."
            ));
            json!({"type":"compacted","compactionItem":compaction_item,"snapshot":snapshot})
        }
        Outcome::Skills(skills) => {
            if !json_output {
                lines.push(format!("Skills · {}", skills.len()));
                if skills.is_empty() {
                    lines.push("No skills found in .agents/skills or .rpi/skills.".into());
                }
                for skill in skills {
                    lines.push(skill.name.clone());
                    lines.extend(skill.description.lines().map(|line| format!("  {line}")));
                    lines.push(String::new());
                }
                lines.push("Use /skill NAME [ARGS] to run a skill.".into());
            }
            let skills: Vec<_> = skills
                .iter()
                .map(|s| json!({"name":s.name,"description":s.description,"path":s.path}))
                .collect();
            json!({"type":"skills","skills":skills})
        }
        Outcome::Templates(templates) => {
            lines.extend(
                templates
                    .iter()
                    .map(|t| format!("{} ({})", t.name, t.path.display())),
            );
            if templates.is_empty() {
                lines.push("No prompt templates found in .rpi/prompts.".into());
            }
            let templates: Vec<_> = templates
                .iter()
                .map(|t| json!({"name":t.name,"path":t.path}))
                .collect();
            json!({"type":"templates","templates":templates})
        }
        Outcome::Help(text) => {
            lines.push(text.clone());
            json!({"type":"help","text":text})
        }
        Outcome::Switched(_) | Outcome::ExitRequested => return Ok(lines),
    };
    if json_output {
        emit(record);
        lines.clear();
    }
    Ok(lines)
}

pub(crate) fn format_approval(request: &rpi_protocol::ApprovalRequest) -> String {
    use crate::approval;
    let preview = approval::preview(request)
        .into_iter()
        .map(|(marker, line)| format!("  {marker} {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    let choices = if request
        .allowed_decisions
        .contains(&ApprovalDecision::AllowSession)
    {
        "allow-once|allow-session|deny|cancel-run"
    } else {
        "allow-once|deny|cancel-run"
    };
    format!(
        "Permission required · {}\n{}\n\n{preview}\n\n{}\nEnter a number to choose, or reply with:\n/approve {} {choices} [reason]",
        approval::title(request),
        approval::location(request),
        approval::choices(request)
            .iter()
            .enumerate()
            .map(|(index, (_, label))| format!("{}. {label}", index + 1))
            .collect::<Vec<_>>()
            .join("\n"),
        request.id
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::Outcome;
    use rpi_harness::Skill;

    #[test]
    fn skill_text_groups_names_and_full_descriptions_without_repeating_paths() {
        let description = "Review code carefully. ".repeat(30) + "\n保留第二行。";
        let result = Outcome::Skills(vec![Skill {
            name: "review".into(),
            description: description.clone(),
            path: "/private/full/path/review/SKILL.md".into(),
        }]);
        let lines = command_result(&result, false).unwrap();
        let text = lines.join("\n");
        assert!(text.starts_with("Skills · 1\nreview\n  Review code carefully."));
        assert!(text.contains(&description.replace('\n', "\n  ")));
        assert!(!text.contains("/private/full/path"));
        assert!(text.ends_with("Use /skill NAME [ARGS] to run a skill."));
        let empty = command_result(&Outcome::Skills(Vec::new()), false)
            .unwrap()
            .join("\n");
        assert!(empty.contains("No skills found"));
    }
}
