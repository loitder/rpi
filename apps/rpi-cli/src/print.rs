use crate::{
    args::Output,
    output::{display_event, emit, exit_code, settled},
};
use rpi_harness::SessionHandle;
use rpi_protocol::Input;
use serde_json::json;
use std::process::ExitCode;

pub(crate) async fn run(
    handle: &SessionHandle,
    text: String,
    args: &Output,
) -> anyhow::Result<ExitCode> {
    let mut events = handle.subscribe();
    if args.json {
        emit(json!({"type":"session", "snapshot":handle.snapshot()}));
    }
    let run = handle.submit(Input::text(text)).await?;
    let run_id = run.id;
    if args.json {
        emit(json!({"type":"accepted", "session_id":handle.session_id(), "run_id":run_id}));
    }
    let signal = tokio::signal::ctrl_c();
    tokio::pin!(signal);
    let wait = handle.wait(&run_id);
    tokio::pin!(wait);
    let mut signalled = false;
    let result = loop {
        tokio::select! {
            result = &mut wait => break result?,
            received = &mut signal, if !signalled => {
                signalled = true;
                handle.cancel(&run_id).await?;
                match received {
                    Ok(()) => eprintln!("rpi: cancelling; waiting for tools to settle..."),
                    Err(error) => eprintln!("rpi: signal handler failed ({error}); cancelling and waiting for tools to settle..."),
                }
            }
            event = events.recv() => {
                display_event(event, args, None);
            }
        }
    };
    // Drain any buffered events emitted right before run completion so --json sees all events.
    while let Ok(event) = events.try_recv() {
        display_event(Ok(event), args, None);
    }
    settled(handle, &result, args, None);
    Ok(exit_code(&result))
}
