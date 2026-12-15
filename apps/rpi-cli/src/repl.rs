use crate::{
    args::Output,
    command::{self, Input, Outcome},
    output::{
        announce_session, command_result, display_event, prompt_marker, report_error, settled,
    },
    sessions::Sessions,
};
use rpi_harness::{Runtime, SessionHandle};
use rpi_protocol::{ApprovalId, ApprovalReply, ApprovalRequest, RunId};
use std::{
    io::{self, BufRead},
    process::ExitCode,
};
use tokio::sync::mpsc;

pub(crate) async fn run(
    runtime: &Runtime,
    sessions: &mut Sessions,
    mut handle: SessionHandle,
    args: &Output,
    interactive: bool,
) -> anyhow::Result<ExitCode> {
    let mut input = input_lines();
    let mut events = handle.subscribe();
    let mut snapshots = handle.watch();
    let mut shown_approval: Option<ApprovalId> = None;
    let mut eof = false;
    let mut pending: Option<RunId> = None;
    let mut streamed = String::new();
    announce_session(&handle, args, interactive);
    loop {
        let active = pending.clone();
        if eof && active.is_none() {
            return Ok(ExitCode::SUCCESS);
        }
        tokio::select! {
            biased;
            result = async {
                let run_id = active.as_ref().expect("wait is enabled only for an active run");
                handle.wait(run_id).await
            }, if active.is_some() => {
                pending = None;
                match result {
                    Ok(result) => settled(&handle, &result, args, Some(&streamed)),
                    Err(error) => report_error(args.json, &error.to_string()),
                }
                streamed.clear();
                if interactive && !eof { prompt_marker(args); }
            }
            received = tokio::signal::ctrl_c() => {
                received?;
                if let Some(run_id) = handle.snapshot().session.active_run_id {
                    handle.cancel(&run_id).await?;
                    eprintln!("rpi: cancelling; waiting for tools to settle...");
                } else {
                    return Ok(ExitCode::from(130));
                }
            }
            line = input.recv(), if !eof => {
                let Some(line) = line else {
                    eof = true;
                    if interactive && let Some(run_id) = &pending {
                        handle.cancel(run_id).await?;
                    }
                    continue;
                };
                let line = match line {
                    Ok(line) => line,
                    Err(error) => {
                        report_error(args.json, &error.to_string());
                        eof = true;
                        if interactive && let Some(run_id) = &pending {
                            handle.cancel(run_id).await?;
                        }
                        continue;
                    }
                };
                // Only a numbered answer to a request already displayed to this
                // interactive client is an approval. Other input keeps steering.
                if interactive && !args.json {
                    let snapshot = handle.snapshot();
                    if let Some(request) = snapshot.pending_approvals.first()
                        && shown_approval.as_ref() == Some(&request.id)
                        && let Some((approval_id, reply)) = numbered_approval(&line, request)
                    {
                        if let Err(error) = handle.respond_approval(&approval_id, reply).await {
                            report_error(false, &error.to_string());
                        }
                        continue;
                    }
                }
                if line.trim().is_empty() {
                    if interactive { prompt_marker(args); }
                    continue;
                }
                let result = match Input::parse(&line) {
                    Ok(input) => command::execute(runtime, &sessions.source, &handle, input).await,
                    Err(error) => Err(error),
                };
                match result {
                    Ok(Outcome::Started { run_id, session_id }) => {
                        for line in command_result(&Outcome::Started { run_id: run_id.clone(), session_id }, args.json)? {
                            println!("{line}");
                        }
                        pending = Some(run_id);
                    }
                    Ok(Outcome::Switched(next)) => {
                        handle = next;
                        sessions.handles.insert(handle.session_id().to_string(), handle.clone());
                        events = handle.subscribe();
                        snapshots = handle.watch();
                        shown_approval = None;
                        if interactive && !args.json && let Some(request) = handle.snapshot().pending_approvals.first() {
                            eprintln!("{}", crate::output::format_approval(request));
                            shown_approval = Some(request.id.clone());
                        }
                        pending = handle.watch().borrow().session.active_run_id.clone();
                        streamed.clear();
                        announce_session(&handle, args, interactive);
                        continue;
                    }
                    Ok(Outcome::ExitRequested) => return Ok(ExitCode::SUCCESS),
                    Ok(result) => {
                        for line in command_result(&result, args.json)? {
                            println!("{line}");
                        }
                    }
                    Err(error) => report_error(args.json, &format!("{error:#}")),
                }
                if interactive && handle.snapshot().session.active_run_id.is_none() {
                    prompt_marker(args);
                }
            }
            changed = snapshots.changed() => {
                if changed.is_ok() && interactive && !args.json {
                    let snapshot = snapshots.borrow_and_update();
                    if let Some(request) = snapshot.pending_approvals.first() {
                        if shown_approval.as_ref() != Some(&request.id) {
                            eprintln!("\n{}", crate::output::format_approval(request));
                            shown_approval = Some(request.id.clone());
                        }
                    } else {
                        shown_approval = None;
                    }
                }
            }
            event = events.recv() => { display_event(event, args, interactive.then_some(&mut streamed)); }
        }
    }
}

fn numbered_approval(line: &str, request: &ApprovalRequest) -> Option<(ApprovalId, ApprovalReply)> {
    let index = match line.trim() {
        "1" => 0,
        "2" => 1,
        "3" => 2,
        _ => return None,
    };
    let choices = crate::approval::choices(request);
    let (decision, _) = choices.get(index)?;
    Some((
        request.id.clone(),
        ApprovalReply {
            decision: *decision,
            reason: None,
        },
    ))
}

fn input_lines() -> mpsc::Receiver<io::Result<String>> {
    let (sender, receiver) = mpsc::channel(32);
    // A detached input thread avoids blocking Tokio runtime shutdown on a pending
    // stdin read when Ctrl+C arrives or /exit is entered in a terminal.
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            if sender.blocking_send(line).is_err() {
                break;
            }
        }
    });
    receiver
}

#[cfg(test)]
mod tests {
    use super::*;
    use rpi_protocol::ApprovalDecision;

    #[test]
    fn numbered_answers_follow_the_displayed_choices() {
        let mut request = crate::approval::fixture();
        assert_eq!(
            numbered_approval("2", &request).unwrap().1.decision,
            ApprovalDecision::AllowSession
        );
        request.session_scope = None;
        request
            .allowed_decisions
            .retain(|d| *d != ApprovalDecision::AllowSession);
        assert_eq!(
            numbered_approval("2", &request).unwrap().1.decision,
            ApprovalDecision::Deny
        );
        for text in ["", "3", "yes", "1\nrun something", "4"] {
            assert!(
                numbered_approval(text, &request).is_none(),
                "{text:?} must not approve"
            );
        }
    }
}
