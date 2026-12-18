//! Local background daemon lifecycle subcommands (`rpi daemon status|start|stop|restart|logs`).

use crate::{
    args::{DaemonAction, DaemonArgs},
    connect,
};
use rpi_client::{
    CloseMode,
    daemon::{
        DaemonStatus, StopDaemonOutcome, connect_or_spawn, daemon_status, read_log_tail,
        stop_daemon,
    },
};
use std::process::ExitCode;

pub(crate) async fn run(args: DaemonArgs) -> anyhow::Result<ExitCode> {
    let spec = connect::default_daemon_spec()?;

    match args.action {
        DaemonAction::Status { json } => {
            let status = daemon_status(&spec).await?;
            print_status(&status, json)?;
            Ok(ExitCode::SUCCESS)
        }
        DaemonAction::Start { json } => {
            let _ = connect_or_spawn(&spec).await?;
            let status = daemon_status(&spec).await?;
            print_status(&status, json)?;
            Ok(ExitCode::SUCCESS)
        }
        DaemonAction::Stop { force, json } => {
            let mode = if force {
                CloseMode::Force
            } else {
                CloseMode::Graceful
            };
            let outcome = stop_daemon(&spec, mode).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&outcome)?);
            } else {
                print_stop_outcome(&outcome);
            }
            if matches!(outcome, StopDaemonOutcome::Busy { .. }) {
                Ok(ExitCode::FAILURE)
            } else {
                Ok(ExitCode::SUCCESS)
            }
        }
        DaemonAction::Restart { force, json } => {
            let mode = if force {
                CloseMode::Force
            } else {
                CloseMode::Graceful
            };
            let outcome = stop_daemon(&spec, mode).await?;
            if let StopDaemonOutcome::Busy {
                active_runs,
                session_ids,
            } = outcome
            {
                if json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&StopDaemonOutcome::Busy {
                            active_runs,
                            session_ids,
                        })?
                    );
                } else {
                    print_stop_outcome(&StopDaemonOutcome::Busy {
                        active_runs,
                        session_ids,
                    });
                }
                return Ok(ExitCode::FAILURE);
            }

            let _ = connect_or_spawn(&spec).await?;
            let status = daemon_status(&spec).await?;
            print_status(&status, json)?;
            Ok(ExitCode::SUCCESS)
        }
        DaemonAction::Logs { lines } => {
            match read_log_tail(&spec.log, lines)? {
                Some(text) if !text.is_empty() => println!("{text}"),
                Some(_) => println!("Daemon log is empty ({}).", spec.log.display()),
                None => println!("No daemon log found at {}.", spec.log.display()),
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn print_status(status: &DaemonStatus, json: bool) -> anyhow::Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(status)?);
        return Ok(());
    }
    if !status.running {
        println!("Status:   stopped");
        println!("Socket:   {}", status.socket.display());
        return Ok(());
    }
    println!("Status:   running");
    if let Some(pid) = status.pid {
        println!("PID:      {pid}");
    }
    println!("Socket:   unix://{}", status.socket.display());
    if let Some(version) = &status.version {
        println!("Version:  {version}");
    }
    if let Some(proto) = &status.protocol_version {
        if status.version_mismatch {
            println!("Protocol: {proto} (mismatch — run `rpi daemon restart`)");
        } else {
            println!("Protocol: {proto}");
        }
    }
    println!("Loaded:   {} session(s)", status.loaded_sessions);
    println!("Active:   {} run(s)", status.active_runs);
    Ok(())
}

fn print_stop_outcome(outcome: &StopDaemonOutcome) {
    match outcome {
        StopDaemonOutcome::Stopped { pid } => {
            println!("Stopped local daemon (pid {pid}).");
        }
        StopDaemonOutcome::NotRunning => {
            println!("Local daemon is not running.");
        }
        StopDaemonOutcome::Busy {
            active_runs,
            session_ids,
        } => {
            let ids: Vec<&str> = session_ids.iter().map(|id| id.as_str()).collect();
            eprintln!(
                "rpi: refusing to stop daemon while {active_runs} active run(s) are in progress ({}); pass `--force` to stop anyway.",
                ids.join(", ")
            );
        }
        _ => {
            println!("Daemon stop completed.");
        }
    }
}
