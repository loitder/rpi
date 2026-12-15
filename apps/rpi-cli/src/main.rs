//! Local coding sessions with persistent history, interactive control and JSON output.
mod app;
mod approval;
mod args;
mod command;
mod error;
mod output;
mod print;
mod repl;
mod serve;
mod sessions;
mod settings;
mod tui;

use clap::Parser;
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
    let json = args.json;
    match app::run(args).await {
        Ok(code) => code,
        Err(error) => {
            output::report_error(json, &format!("{error:#}"));
            ExitCode::FAILURE
        }
    }
}
