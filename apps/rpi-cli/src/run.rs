//! Headless single-prompt execution (`rpi run`).

use crate::{
    args::RunSubcommand,
    connect::{self, SessionTarget},
    error::CliError,
    output,
};
use futures::StreamExt;
use rpi_protocol::{
    ApprovalDecision, ApprovalReply, Input, ModelOptionsPatch, PermissionModeDto,
    ServerEventPayload, StartRunRequest,
};
use std::{
    io::{self, IsTerminal, Read},
    process::ExitCode,
};

pub(crate) async fn run(args: RunSubcommand) -> anyhow::Result<ExitCode> {
    let prompt = resolve_prompt(args.prompt, io::stdin().is_terminal(), &mut io::stdin())?;

    let conn = connect::connect_target(&args.target).await?;

    let result = async {
        // Non-interactive `rpi run` defaults to `read_only` when `--mode` is omitted,
        // and auto-denies any interactive approval prompts so headless runs fail closed.
        let session_target = match args.resume.as_deref() {
            Some(id) => SessionTarget::OpenId {
                id_or_prefix: id,
                fork: false,
            },
            None => SessionTarget::CreateNew {
                persistence: args
                    .ephemeral
                    .then_some(rpi_protocol::SessionStorage::Memory),
            },
        };
        let session = connect::resolve_session(
            &conn.client,
            session_target,
            &args.options,
            Some(PermissionModeDto::ReadOnly),
            &conn.cwd,
        )
        .await?;

        // Subscribe before starting the run so every event (including stream.connected) is observed.
        let mut events = conn.client.subscribe_session(&session.id, None).await?;

        let options = args.options.reasoning.map(|reasoning| ModelOptionsPatch {
            reasoning: Some(reasoning.into()),
            ..ModelOptionsPatch::default()
        });
        let started = conn
            .client
            .start_run(
                &session.id,
                StartRunRequest {
                    input: Input::text(prompt),
                    max_steps: args.options.max_steps,
                    options,
                },
                None,
            )
            .await?;
        let run_id = started.id;

        let signal = tokio::signal::ctrl_c();
        tokio::pin!(signal);
        let mut signalled = false;

        let completed_run = loop {
            tokio::select! {
                received = &mut signal, if !signalled => {
                    signalled = true;
                    let _ = conn.client.cancel_run(&session.id, &run_id).await;
                    match received {
                        Ok(()) => eprintln!("rpi: cancelling; waiting for tools to settle..."),
                        Err(err) => eprintln!("rpi: signal handler failed ({err}); cancelling..."),
                    }
                }
                frame = events.next() => {
                    match frame {
                        Some(Ok(event)) => {
                            if args.json {
                                output::emit_server_event(&event)?;
                            } else {
                                output::render_run_event_stderr(&event, args.verbose);
                            }
                            if let ServerEventPayload::ApprovalRequested { ref approval } = event.payload {
                                let _ = conn
                                    .client
                                    .reply_approval(
                                        &approval.id,
                                        ApprovalReply {
                                            decision: ApprovalDecision::Deny,
                                            reason: Some(
                                                "non-interactive `rpi run` cannot prompt for approval"
                                                    .into(),
                                            ),
                                        },
                                    )
                                    .await;
                            }
                            if let ServerEventPayload::RunCompleted { run } = event.payload
                                && run.id == run_id
                            {
                                break *run;
                            }
                        }
                        Some(Err(err)) => {
                            return Err(err.into());
                        }
                        None => {
                            // Stream closed before RunCompleted; read authoritative run state.
                            break conn.client.get_run(&session.id, &run_id).await?;
                        }
                    }
                }
            }
        };

        if !args.json {
            output::render_run_settled(&completed_run);
        }
        Ok::<ExitCode, anyhow::Error>(output::exit_code(&completed_run))
    }
    .await;

    let shutdown = conn.shutdown().await;
    let code = result?;
    shutdown?;
    Ok(code)
}

fn resolve_prompt(
    arg: Option<String>,
    stdin_is_tty: bool,
    stdin: &mut impl Read,
) -> anyhow::Result<String> {
    let text = match arg.as_deref() {
        Some("-") => read_stdin(stdin)?,
        Some(prompt) => prompt.to_owned(),
        None if !stdin_is_tty => read_stdin(stdin)?,
        None => {
            return Err(CliError::invalid_arg(
                "missing prompt: pass [PROMPT], `-`, or pipe input on stdin",
            )
            .into());
        }
    };
    if text.trim().is_empty() {
        return Err(CliError::invalid_arg("prompt must not be blank").into());
    }
    Ok(text)
}

fn read_stdin(stdin: &mut impl Read) -> anyhow::Result<String> {
    let mut buf = String::new();
    stdin.read_to_string(&mut buf)?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn resolves_prompt_from_arg_dash_or_piped_stdin_and_rejects_missing_tty_prompt() {
        let mut empty = Cursor::new(b"");
        assert_eq!(
            resolve_prompt(Some("hello".into()), true, &mut empty).unwrap(),
            "hello"
        );

        let mut piped = Cursor::new(b"from stdin\n");
        assert_eq!(
            resolve_prompt(None, false, &mut piped).unwrap(),
            "from stdin\n"
        );

        let mut dashed = Cursor::new(b"via dash");
        assert_eq!(
            resolve_prompt(Some("-".into()), true, &mut dashed).unwrap(),
            "via dash"
        );

        let err = resolve_prompt(None, true, &mut empty).unwrap_err();
        assert!(matches!(
            err.downcast_ref::<CliError>(),
            Some(CliError::InvalidArgument(_))
        ));

        let err = resolve_prompt(Some("   ".into()), true, &mut empty).unwrap_err();
        assert!(matches!(
            err.downcast_ref::<CliError>(),
            Some(CliError::InvalidArgument(_))
        ));
    }
}
