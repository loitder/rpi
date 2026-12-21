//! Top-level dispatch for the orthogonal `rpi` CLI entrypoints.

use crate::{
    args::{Args, SubCommand},
    connect::{self, SessionTarget},
    daemon_cmd, doctor_cmd,
    error::CliError,
    run, serve, session_cmd, tui,
};
use std::{
    io::{self, IsTerminal},
    process::ExitCode,
};

pub(crate) async fn run(args: Args) -> anyhow::Result<ExitCode> {
    match args.command {
        Some(SubCommand::Serve(serve_args)) => serve::run(serve_args).await,
        Some(SubCommand::Daemon(daemon_args)) => daemon_cmd::run(daemon_args).await,
        Some(SubCommand::Run(run_args)) => run::run(run_args).await,
        Some(SubCommand::Session(session_args)) => session_cmd::run(session_args).await,
        Some(SubCommand::Doctor(doctor_args)) => doctor_cmd::run(doctor_args),
        Some(SubCommand::Attach(attach_args)) => {
            ensure_terminal()?;
            let (endpoint, session_id) = match (attach_args.target, attach_args.session_id) {
                (Some(raw), None) if raw.starts_with("ses_") && !raw.contains("://") => {
                    if attach_args.new_session {
                        return Err(CliError::invalid_arg(
                            "cannot combine a session ID with `--new`",
                        )
                        .into());
                    }
                    (connect::default_daemon_endpoint()?, Some(raw))
                }
                (Some(url), sid) => (url, sid),
                (None, sid) => (connect::default_daemon_endpoint()?, sid),
            };
            let conn =
                connect::connect_remote(&endpoint, attach_args.token, attach_args.cwd.as_deref())?;
            let target = if attach_args.new_session {
                SessionTarget::CreateNew { persistence: None }
            } else if let Some(id) = session_id.as_deref() {
                SessionTarget::OpenId {
                    id_or_prefix: id,
                    fork: false,
                }
            } else {
                SessionTarget::AttachLatestOrCreate { exact_cwd: false }
            };
            let session = connect::resolve_session(
                &conn.client,
                target,
                &attach_args.options,
                None,
                &conn.cwd,
            )
            .await?;
            tui::run(conn, session, attach_args.options.model).await
        }
        Some(SubCommand::Resume(resume_args)) => {
            ensure_terminal()?;
            let conn = connect::connect_local(&resume_args.local).await?;
            let target = match resume_args.session_id.as_deref() {
                Some(id) => SessionTarget::OpenId {
                    id_or_prefix: id,
                    fork: resume_args.fork,
                },
                None => SessionTarget::ResumeLatest {
                    exact_cwd: resume_args.exact_cwd,
                    fork: resume_args.fork,
                },
            };
            let session_result = connect::resolve_session(
                &conn.client,
                target,
                &resume_args.options,
                None,
                &conn.cwd,
            )
            .await;
            let session = match session_result {
                Ok(session) => session,
                Err(err) => {
                    let _ = conn.shutdown().await;
                    return Err(err);
                }
            };
            tui::run(conn, session, resume_args.options.model).await
        }
        None => {
            ensure_terminal()?;
            let conn = connect::connect_local(&args.local).await?;
            let session_result = connect::resolve_session(
                &conn.client,
                SessionTarget::CreateNew {
                    persistence: Some(rpi_protocol::SessionStorage::Draft),
                },
                &args.options,
                None,
                &conn.cwd,
            )
            .await;
            let session = match session_result {
                Ok(session) => session,
                Err(err) => {
                    let _ = conn.shutdown().await;
                    return Err(err);
                }
            };
            tui::run(conn, session, args.options.model).await
        }
    }
}

fn ensure_terminal() -> anyhow::Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(CliError::invalid_input(
            "interactive TUI requires a terminal on stdin and stdout (use `rpi run` for non-interactive execution)",
        )
        .into());
    }
    Ok(())
}
