//! Top-level dispatch for the five orthogonal `rpi` CLI entrypoints.

use crate::{
    args::{Approval, Args, SubCommand},
    connect::{self, AutoApprovePolicy},
    error::CliError,
    policy_cmd, run, serve, session_cmd, tui,
};
use std::{
    io::{self, IsTerminal},
    process::ExitCode,
};

pub(crate) async fn run(args: Args) -> anyhow::Result<ExitCode> {
    match args.command {
        Some(SubCommand::Serve(serve_args)) => serve::run(serve_args).await,
        Some(SubCommand::Run(run_args)) => run::run(run_args).await,
        Some(SubCommand::Session(session_args)) => session_cmd::run(session_args).await,
        Some(SubCommand::Policy(policy_args)) => policy_cmd::run(policy_args),
        Some(SubCommand::Attach(attach_args)) => {
            ensure_terminal()?;
            let conn = connect::connect_remote(
                &attach_args.target,
                attach_args.token,
                attach_args.cwd.as_deref(),
            )?;
            let session =
                connect::resolve_session(&conn.client, &attach_args.session, None, &conn.cwd)
                    .await?;
            tui::run(conn, session, attach_args.session.model).await
        }
        None => {
            ensure_terminal()?;
            let auto_approve = if args.session.approval == Some(Approval::AutoApprove) {
                AutoApprovePolicy::AllowFromCli
            } else {
                AutoApprovePolicy::FromConfig
            };
            let conn = connect::connect(&args.connect, auto_approve).await?;
            let session_result =
                connect::resolve_session(&conn.client, &args.session, None, &conn.cwd).await;
            let session = match session_result {
                Ok(session) => session,
                Err(err) => {
                    let _ = conn.shutdown().await;
                    return Err(err);
                }
            };
            tui::run(conn, session, args.session.model).await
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
