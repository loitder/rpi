use crate::args::Output;
use rpi_harness::{RuntimeEvent, SessionHandle};
use rpi_protocol::{DisplayEvent, RunOutcome, RunResult};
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
    event: Result<RuntimeEvent, broadcast::error::RecvError>,
    args: &Output,
    streamed: Option<&mut String>,
) {
    match event {
        Ok(event) => {
            if args.json {
                emit(json!({"type":"event","event":event}));
            } else if streamed.is_some() || args.verbose {
                match event.event {
                    DisplayEvent::ModelRetry { retry, reason, .. } => {
                        if let Some(streamed) = streamed {
                            streamed.clear();
                        }
                        eprintln!("\nrpi: previous model draft discarded; retry {retry}: {reason}");
                    }
                    DisplayEvent::TextDelta { text, .. } => {
                        if let Some(streamed) = streamed {
                            streamed.push_str(&text);
                            print!("{text}");
                            let _ = io::stdout().flush();
                        }
                    }
                    DisplayEvent::ToolPreparing { name, .. } => eprintln!("[{name}] preparing"),
                    DisplayEvent::ToolSettled {
                        name,
                        content,
                        is_error,
                        ..
                    } => {
                        let status = if is_error { "failed" } else { "finished" };
                        if args.verbose {
                            eprintln!("[{name}] {status}\n{content}");
                        } else {
                            eprintln!("[{name}] {status}");
                        }
                    }
                    DisplayEvent::ToolProgress { update, .. } => {
                        if let Some(text) = update["text"].as_str() {
                            eprint!("{text}");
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

pub(crate) fn settled(
    handle: &SessionHandle,
    result: &RunResult,
    args: &Output,
    streamed: Option<&str>,
) {
    if args.json {
        emit(
            json!({"type":"result","session_id":handle.session_id(),"result":result,"snapshot":handle.snapshot()}),
        );
    } else {
        let streamed = streamed.unwrap_or_default();
        if !streamed.is_empty() {
            println!();
        }
        if !result.text.is_empty()
            && result.outcome != RunOutcome::Failed
            && (streamed.is_empty() || !streamed.ends_with(&result.text))
        {
            println!("{}", result.text);
        }
        if let Some(error) = &result.error {
            eprintln!("rpi: {error}");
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

pub(crate) fn exit_code(result: &RunResult) -> ExitCode {
    match result.outcome {
        RunOutcome::Completed => ExitCode::SUCCESS,
        RunOutcome::Cancelled => ExitCode::from(130),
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
            json!({"type":"approval_responded","request_id":id})
        }
        Outcome::Started { session_id, run_id } => {
            json!({"type":"accepted","session_id":session_id,"run_id":run_id})
        }
        Outcome::Steering(run_id) => json!({"type":"steering_accepted","run_id":run_id}),
        Outcome::Queued(run_id) => json!({"type":"queued","run_id":run_id}),
        Outcome::Cancelled(run_id) => json!({"type":"cancel_requested","run_id":run_id}),
        Outcome::Snapshot(snapshot) | Outcome::Branched(snapshot) => {
            if !json_output && matches!(result, Outcome::Snapshot(_)) {
                lines.push(serde_json::to_string_pretty(snapshot)?);
            }
            json!({"type":"snapshot","snapshot":snapshot})
        }
        Outcome::Tree(tree) => {
            if !json_output {
                for entry in &tree.entries {
                    let parent = entry
                        .parent_id
                        .map_or_else(|| "root".into(), |id| id.to_string());
                    let message = serde_json::to_string(&entry.message)?;
                    let preview: String = message.chars().take(120).collect();
                    lines.push(format!(
                        "{}{} <- {parent} {preview}",
                        if tree.cursor == Some(entry.id) {
                            "* "
                        } else {
                            "  "
                        },
                        entry.id
                    ));
                }
                if tree.cursor.is_none() {
                    lines.push("* root".into());
                }
            }
            json!({"type":"tree","tree":tree})
        }
        Outcome::Compacted {
            entry,
            projection,
            snapshot,
        } => {
            lines.push(format!(
                "Compacted context; retained history starts at entry {entry}."
            ));
            json!({"type":"compacted","projection":projection,"snapshot":snapshot})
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
    let choices = if request.session_scope.is_some() {
        "once|session|deny|cancel"
    } else {
        "once|deny|cancel"
    };
    format!(
        "Permission required · {}\n{}\n\n{preview}\n\n{}\nEnter a number to choose, or reply with:
/approve {} {choices} [reason]",
        approval::title(request),
        approval::location(request),
        approval::choices(request)
            .iter()
            .enumerate()
            .map(|(index, (_, label))| format!("{}. {label}", index + 1))
            .collect::<Vec<_>>()
            .join("\n"),
        request.request_id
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
