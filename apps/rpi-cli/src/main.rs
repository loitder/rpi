//! Unified CLI frontend for the `rpi` coding agent control plane.

mod app;
mod args;
mod command;
mod connect;
mod daemon_cmd;
mod doctor_cmd;
mod error;
mod output;
mod run;
mod serve;
mod session_cmd;
mod tui;

use clap::Parser;
use error::CliError;
use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    let args = match args::Args::try_parse() {
        Ok(args) => args,
        Err(error) => {
            let code = error.exit_code() as u8;
            let _ = error.print();
            return ExitCode::from(code);
        }
    };
    match app::run(args).await {
        Ok(code) => code,
        Err(error) => {
            eprintln!("rpi: {error:#}");
            if matches!(
                error.downcast_ref::<CliError>(),
                Some(CliError::InvalidArgument(_))
            ) {
                ExitCode::from(2)
            } else {
                ExitCode::FAILURE
            }
        }
    }
}
