use crate::{
    args::Output,
    command::{self, Input, Outcome},
    output::{
        announce_session, command_result, display_event, prompt_marker, report_error, settled,
    },
    sessions::Sessions,
};
use rpi_harness::{Runtime, SessionHandle};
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
    let mut eof = false;
    let mut pending = None;
    let mut streamed = String::new();
    announce_session(&handle, args, interactive);
    loop {
        let active = pending;
        if eof && active.is_none() {
            return Ok(ExitCode::SUCCESS);
        }
        tokio::select! {
            biased;
            result = async { handle.wait(active.expect("wait is enabled only for an active run")).await }, if active.is_some() => {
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
                if let Some(run_id) = handle.snapshot().active_run {
                    handle.cancel(run_id).await?;
                    eprintln!("rpi: cancelling; waiting for tools to settle...");
                } else {
                    return Ok(ExitCode::from(130));
                }
            }
            line = input.recv(), if !eof => {
                let Some(line) = line else { eof = true; continue; };
                let line = match line {
                    Ok(line) => line,
                    Err(error) => { report_error(args.json, &error.to_string()); eof = true; continue; }
                };
                if line.trim().is_empty() { if interactive { prompt_marker(args); } continue; }
                let result = match Input::parse(&line) {
                    Ok(input) => command::execute(runtime, &sessions.source, &handle, input).await,
                    Err(error) => Err(error),
                };
                match result {
                    Ok(Outcome::Started { run_id, session_id }) => {
                        for line in command_result(&Outcome::Started { run_id, session_id }, args.json)? { println!("{line}"); }
                        pending = Some(run_id);
                    }
                    Ok(Outcome::Switched(next)) => {
                        handle = next;
                        sessions.handles.insert(handle.session_id().to_string(), handle.clone());
                        events = handle.subscribe();
                        pending = handle.watch().borrow().active_run;
                        streamed.clear();
                        announce_session(&handle, args, interactive);
                        continue;
                    }
                    Ok(Outcome::ExitRequested) => return Ok(ExitCode::SUCCESS),
                    Ok(result) => for line in command_result(&result, args.json)? { println!("{line}"); },
                    Err(error) => report_error(args.json, &format!("{error:#}")),
                }
                if interactive && handle.snapshot().active_run.is_none() { prompt_marker(args); }
            }
            event = events.recv() => { display_event(event, args, interactive.then_some(&mut streamed)); }
        }
    }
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
