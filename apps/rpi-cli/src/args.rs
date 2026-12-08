use std::{io, path::PathBuf};

pub(crate) const USAGE: &str =
    "Usage: rpi [--cwd DIR] [--config FILE] [--resume SESSION] [--json] [-p 'TASK']

Start an interactive coding session, or run one task with --print.
  -p, --print TASK       Run one task and print its final answer
  --resume SESSION      Resume a saved session ID
  --session-dir DIR     Session logs (default: <cwd>/.rpi/sessions)
  --json                Emit newline-delimited JSON events on stdout
  --tui                 Full-screen terminal interface (requires a terminal)
  --cwd DIR             Workspace directory (default: current directory)
  --config FILE         JSON configuration (default: <cwd>/agent.local.json)
  --model NAME          Override configured model
  --base-url URL        Override configured endpoint
  --api PROTOCOL        openai-chat or anthropic-messages
  --max-tokens N        Override maximum response tokens
  --max-requests N      Maximum model requests per task (default: 32)
  --model-retries N     Retry transient model failures up to N times (default: 0)
  --bash-timeout N      Maximum seconds per shell command (default: 120)
  --tools LIST          Builtins: read,edit,write,bash,grep,find,ls (comma-separated)
                        Default: read,edit,write,bash; empty disables builtins
  -v, --verbose         Show tool progress on stderr
  -h, --help            Show help without loading configuration
  --version             Show version

Ctrl+C requests cancellation and waits for command cleanup.
REPL: /new /resume SESSION /tree /branch ENTRY /compact ENTRY SUMMARY
      /skills /skill NAME [ARGS] /templates /template NAME [ARGS]
      /status /cancel /help /exit
Text entered during a run steers the active task; /follow-up TEXT queues input.
Exit status: 0 completed, 1 failed, 2 invalid arguments, 130 cancelled.
Local tools run with your user permissions; cwd is not a sandbox.";

#[derive(Debug, Default)]
pub(crate) struct Args {
    pub cwd: Option<PathBuf>,
    pub config: Option<PathBuf>,
    pub prompt: Option<String>,
    pub resume: Option<String>,
    pub session_dir: Option<PathBuf>,
    pub json: bool,
    pub tui: bool,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub api: Option<String>,
    pub max_tokens: Option<u32>,
    pub max_requests: Option<usize>,
    pub model_retries: Option<usize>,
    pub bash_timeout: Option<u64>,
    pub tools: Option<Vec<rpi_harness::tools::BuiltinTool>>,
    pub verbose: bool,
}

pub(crate) enum Command {
    Run(Box<Args>),
    Help,
    Version,
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

pub(crate) fn parse(input: impl IntoIterator<Item = String>) -> io::Result<Command> {
    let mut input = input.into_iter();
    let mut args = Args::default();
    let mut prompt = None;
    while let Some(flag) = input.next() {
        match flag.as_str() {
            "--help" | "-h" => return Ok(Command::Help),
            "--version" => return Ok(Command::Version),
            "-v" | "--verbose" => {
                args.verbose = true;
                continue;
            }
            "--json" => {
                args.json = true;
                continue;
            }
            "--tui" => {
                args.tui = true;
                continue;
            }
            "-p" | "--print" | "--cwd" | "--config" | "--model" | "--base-url" | "--api"
            | "--max-tokens" | "--max-requests" | "--bash-timeout" | "--resume"
            | "--session-dir" | "--model-retries" | "--tools" => {}
            _ => return Err(invalid(format!("unknown argument: {flag}; use --help"))),
        }
        let value = input
            .next()
            .ok_or_else(|| invalid(format!("missing value for {flag}")))?;
        match flag.as_str() {
            "-p" | "--print" => {
                if prompt.replace(value).is_some() {
                    return Err(invalid("only one print task is accepted"));
                }
            }
            "--cwd" => args.cwd = Some(value.into()),
            "--session-dir" => args.session_dir = Some(value.into()),
            "--resume" => {
                if value.trim().is_empty() {
                    return Err(invalid("--resume requires a nonblank session ID"));
                }
                args.resume = Some(value);
            }
            "--config" => args.config = Some(value.into()),
            "--model" => args.model = Some(value),
            "--base-url" => args.base_url = Some(value),
            "--api" => {
                if !matches!(value.as_str(), "openai-chat" | "anthropic-messages") {
                    return Err(invalid("unsupported --api protocol"));
                }
                args.api = Some(value);
            }
            "--max-tokens" => args.max_tokens = Some(positive(&flag, &value)?),
            "--max-requests" => args.max_requests = Some(positive(&flag, &value)?),
            "--model-retries" => {
                args.model_retries = Some(
                    value
                        .parse()
                        .map_err(|_| invalid("--model-retries requires a nonnegative integer"))?,
                )
            }
            "--bash-timeout" => args.bash_timeout = Some(positive(&flag, &value)?),
            "--tools" => {
                let names: Vec<_> = value
                    .split(',')
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .collect();
                let selected = names.into_iter().map(|name| {
                    serde_json::from_value(serde_json::Value::String(name.into()))
                        .map_err(|_| invalid(format!("unknown builtin tool: {name}; use read,edit,write,bash,grep,find,ls")))
                }).collect::<Result<Vec<_>, _>>()?;
                if selected
                    .iter()
                    .enumerate()
                    .any(|(i, tool)| selected[..i].contains(tool))
                {
                    return Err(invalid("--tools must not contain duplicate names"));
                }
                args.tools = Some(selected);
            }
            _ => unreachable!("flags were checked before consuming values"),
        }
    }
    if prompt.as_ref().is_some_and(|s| s.trim().is_empty()) {
        return Err(invalid("-p requires a nonblank task; use --help"));
    }
    args.prompt = prompt;
    if args.tui && (args.json || args.prompt.is_some()) {
        return Err(invalid("--tui cannot be combined with --json or --print"));
    }
    Ok(Command::Run(Box::new(args)))
}

fn positive<T: std::str::FromStr + PartialEq + Default>(flag: &str, text: &str) -> io::Result<T> {
    text.parse::<T>()
        .ok()
        .filter(|v| *v != T::default())
        .ok_or_else(|| invalid(format!("{flag} requires a positive integer")))
}
