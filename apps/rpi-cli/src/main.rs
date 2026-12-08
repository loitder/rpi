//! Local coding sessions with persistent history, interactive control and JSON output.
mod args;
mod settings;
mod terminal;

use rpi_agent::CancellationToken;
use rpi_ai::{Client, Model};
use rpi_harness::mcp::McpConnection;
use rpi_harness::{
    ResourceCatalog, Runtime, RuntimeEvent, SessionHandle, SessionPersistence, SessionSettings,
    SessionSpec,
};
use rpi_protocol::{DisplayEvent, EntryId, PromptInput, RunId, RunOutcome, RunResult, SessionId};
use serde_json::json;
use std::{
    collections::BTreeMap,
    io::{self, BufRead, IsTerminal, Write},
    path::PathBuf,
    process::ExitCode,
    time::{SystemTime, UNIX_EPOCH},
};
use terminal::{Key, Terminal};
use tokio::sync::{broadcast, mpsc};

type CliResult<T> = Result<T, Box<dyn std::error::Error>>;

#[tokio::main]
async fn main() -> ExitCode {
    let args = match args::parse(std::env::args().skip(1)) {
        Ok(args::Command::Help) => {
            println!("{}", args::USAGE);
            return ExitCode::SUCCESS;
        }
        Ok(args::Command::Version) => {
            println!("rpi {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Ok(args::Command::Run(args)) => *args,
        Err(error) => {
            eprintln!("rpi: {error}");
            return ExitCode::from(2);
        }
    };
    let json = args.json;
    match run(args).await {
        Ok(code) => code,
        Err(error) => {
            report_error(json, &error.to_string());
            ExitCode::FAILURE
        }
    }
}

struct Sessions {
    client: Client,
    model: Model,
    settings: SessionSettings,
    directory: PathBuf,
    resources: ResourceCatalog,
    handles: BTreeMap<String, SessionHandle>,
}

impl Sessions {
    async fn open(&mut self, runtime: &Runtime, id: Option<&str>) -> CliResult<SessionHandle> {
        if let Some(handle) = id.and_then(|id| self.handles.get(id)) {
            return Ok(handle.clone());
        }
        let spec = SessionSpec::new(
            self.client.clone(),
            self.model.clone(),
            self.settings.clone(),
        );
        let handle = if let Some(id) = id {
            let id: SessionId = id.parse()?;
            runtime
                .open_session(spec, self.directory.join(format!("{id}.jsonl")))
                .await?
        } else {
            let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
            let name = format!("session-{nanos}-{}", std::process::id());
            runtime
                .create_session(
                    spec,
                    SessionPersistence::Jsonl(self.directory.join(format!("{name}.jsonl"))),
                )
                .await?
        };
        self.handles
            .insert(handle.session_id().to_string(), handle.clone());
        Ok(handle)
    }
}

async fn run(args: args::Args) -> CliResult<ExitCode> {
    if args.tui && (!io::stdin().is_terminal() || !io::stdout().is_terminal()) {
        return Err(invalid("--tui requires a terminal on stdin and stdout").into());
    }
    let settings::Loaded {
        client,
        model,
        mut settings,
        mcp_servers,
    } = settings::load(&args)?;
    let runtime = Runtime::new();
    let mut connections = Vec::new();
    let result: CliResult<ExitCode> = async {
        for config in mcp_servers {
            connections.push(McpConnection::connect(config, CancellationToken::new()).await?);
            let connection = connections
                .last()
                .expect("successful MCP connection was just retained for cleanup");
            settings
                .extensions
                .push(connection.extension(CancellationToken::new()).await?);
        }
        let directory = args
            .session_dir
            .clone()
            .unwrap_or_else(|| settings.cwd.join(".rpi/sessions"));
        std::fs::create_dir_all(&directory)?;
        let resources = ResourceCatalog::discover(&settings).await?;
        let mut sessions = Sessions {
            client,
            model,
            settings,
            directory,
            resources,
            handles: BTreeMap::new(),
        };
        let handle = sessions.open(&runtime, args.resume.as_deref()).await?;
        if let Some(prompt) = &args.prompt {
            print(&handle, prompt.clone(), &args).await
        } else if args.tui {
            tui(&runtime, &mut sessions, handle, &args).await
        } else {
            repl(&runtime, &mut sessions, handle, &args).await
        }
    }
    .await;
    // Every exit path waits for started tools and releases all journal locks.
    let shutdown = runtime.shutdown().await;
    let mut close_error = None;
    for connection in connections {
        if let Err(error) = connection.close().await {
            close_error.get_or_insert(error);
        }
    }
    let code = result?;
    shutdown?;
    if let Some(error) = close_error {
        return Err(error.into());
    }
    Ok(code)
}

async fn print(handle: &SessionHandle, text: String, args: &args::Args) -> CliResult<ExitCode> {
    let mut events = handle.subscribe();
    if args.json {
        emit(json!({"type":"session", "snapshot":handle.snapshot()}));
    }
    let run_id = handle.submit(PromptInput { text }).await?;
    if args.json {
        emit(json!({"type":"accepted", "session_id":handle.session_id(), "run_id":run_id}));
    }
    let signal = tokio::signal::ctrl_c();
    tokio::pin!(signal);
    let wait = handle.wait(run_id);
    tokio::pin!(wait);
    let mut signalled = false;
    let result = loop {
        tokio::select! {
            result = &mut wait => break result?,
            received = &mut signal, if !signalled => {
                signalled = true;
                handle.cancel(run_id).await?;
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
    settled(handle, &result, args, None);
    Ok(exit_code(&result))
}

async fn repl(
    runtime: &Runtime,
    sessions: &mut Sessions,
    mut handle: SessionHandle,
    args: &args::Args,
) -> CliResult<ExitCode> {
    let interactive = io::stdin().is_terminal();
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
                let line = line.trim();
                if line.is_empty() { if interactive { prompt_marker(args); } continue; }
                match command(runtime, sessions, &mut handle, line, args, None).await {
                    Ok(Action::Continue) => {}
                    Ok(Action::Started(run_id)) => pending = Some(run_id),
                    Ok(Action::Switched) => {
                        events = handle.subscribe();
                        pending = handle.snapshot().active_run;
                        streamed.clear();
                        announce_session(&handle, args, interactive);
                        continue;
                    }
                    Ok(Action::Exit) => return Ok(ExitCode::SUCCESS),
                    Err(error) => report_error(args.json, &error.to_string()),
                }
                if interactive && handle.snapshot().active_run.is_none() { prompt_marker(args); }
            }
            event = events.recv() => { display_event(event, args, interactive.then_some(&mut streamed)); }
        }
    }
}

enum Action {
    Continue,
    Started(RunId),
    Switched,
    Exit,
}

async fn tui(
    runtime: &Runtime,
    sessions: &mut Sessions,
    mut handle: SessionHandle,
    args: &args::Args,
) -> CliResult<ExitCode> {
    let mut terminal = Terminal::enter()?;
    let mut keys = Terminal::input();
    let mut events = handle.subscribe();
    let mut pending: Option<RunId> = None;
    let mut exiting = None;
    let mut refresh = tokio::time::interval(std::time::Duration::from_millis(100));
    loop {
        if let Some(code) = exiting
            && pending.is_none()
        {
            return Ok(code);
        }
        let list: Vec<_> = sessions
            .handles
            .iter()
            .map(|(id, handle)| (id.clone(), format!("{:?}", handle.snapshot().status)))
            .collect();
        terminal.draw(&handle.snapshot(), &list)?;
        tokio::select! {
            biased;
            result = async { handle.wait(pending.expect("wait is enabled only with a pending run")).await }, if pending.is_some() => {
                pending = None;
                match result {
                    Ok(result) => {
                        terminal.event(&DisplayEvent::RunSettled(result.clone()));
                        terminal.notice(&format!("Run {} {:?}", result.run_id.0, result.outcome));
                        if let Some(error) = result.error { terminal.notice(&error); }
                    }
                    Err(error) => terminal.notice(&error.to_string()),
                }
            }
            received = tokio::signal::ctrl_c() => {
                received?;
                if let Some(run_id) = handle.snapshot().active_run {
                    if let Err(error) = handle.cancel(run_id).await { terminal.notice(&error.to_string()); }
                    terminal.notice("Cancelling; waiting for tools to settle...");
                } else { exiting = Some(ExitCode::from(130)); }
            }
            key = keys.recv(), if exiting.is_none() => {
                let key = match key {
                    Some(Ok(key)) => key,
                    Some(Err(error)) => return Err(error.into()),
                    None => Key::EndOfInput,
                };
                let line = match key {
                    Key::Cancel => {
                        if let Some(run_id) = handle.snapshot().active_run {
                            if let Err(error) = handle.cancel(run_id).await { terminal.notice(&error.to_string()); }
                            terminal.notice("Cancelling; waiting for tools to settle...");
                        } else { exiting = Some(ExitCode::from(130)); }
                        None
                    }
                    Key::EndOfInput if terminal.input_is_empty() => Some("/exit".into()),
                    Key::EndOfInput => { terminal.edit(Key::Delete); None }
                    Key::NewSession => Some("/new".into()),
                    Key::NextSession => {
                        let ids: Vec<_> = sessions.handles.keys().collect();
                        let index = ids.iter().position(|id| **id == handle.session_id().to_string()).unwrap_or(0);
                        ids.get((index + 1) % ids.len()).map(|id| format!("/resume {id}"))
                    }
                    key => terminal.edit(key),
                };
                if let Some(line) = line && !line.trim().is_empty() {
                    if line.starts_with('/') { terminal.notice(&format!("> {line}")); }
                    match command(runtime, sessions, &mut handle, line.trim(), args, Some(&mut terminal)).await {
                        Ok(Action::Continue) => {}
                        Ok(Action::Started(run_id)) => pending = Some(run_id),
                        Ok(Action::Switched) => { events = handle.subscribe(); pending = handle.snapshot().active_run; terminal.reset(); }
                        Ok(Action::Exit) => {
                            exiting = Some(ExitCode::SUCCESS);
                            if let Some(run_id) = handle.snapshot().active_run {
                                if let Err(error) = handle.cancel(run_id).await { terminal.notice(&error.to_string()); }
                                terminal.notice("Cancelling; waiting for tools to settle before exit...");
                            }
                        }
                        Err(error) => terminal.notice(&error.to_string()),
                    }
                }
            }
            event = events.recv() => {
                match event {
                    Ok(event) => terminal.event(&event.event),
                    Err(broadcast::error::RecvError::Lagged(_)) => terminal.notice("Display updates skipped; committed history synchronized."),
                    Err(broadcast::error::RecvError::Closed) => return Err(invalid("session event stream closed").into()),
                }
            }
            _ = refresh.tick() => {}
        }
    }
}

fn reply(terminal: Option<&mut Terminal>, text: &str) {
    if let Some(terminal) = terminal {
        terminal.notice(text);
    } else {
        println!("{text}");
    }
}

async fn command(
    runtime: &Runtime,
    sessions: &mut Sessions,
    handle: &mut SessionHandle,
    line: &str,
    args: &args::Args,
    mut terminal: Option<&mut Terminal>,
) -> CliResult<Action> {
    let (verb, value) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let value = value.trim();
    let active = handle.snapshot().active_run;
    match verb {
        "/exit" | "/quit" => return Ok(Action::Exit),
        "/help" => {
            let text = "/new: create session; /resume SESSION: switch session; /tree: show history; /branch ENTRY (or root): continue from an earlier entry; /status: snapshot; /cancel: stop current run; /follow-up TEXT: enqueue input; /skills /skill NAME [ARGS]: discover and activate skills; /templates /template NAME [ARGS]: expand prompts; /exit: cancel, settle and exit. Text entered during a run steers it.";
            if args.json {
                emit(json!({"type":"help","text":text}));
            } else {
                reply(terminal.as_deref_mut(), text);
            }
        }
        "/status" => {
            let snapshot = handle.snapshot();
            if args.json {
                emit(json!({"type":"snapshot","snapshot":snapshot}));
            } else {
                reply(
                    terminal.as_deref_mut(),
                    &serde_json::to_string_pretty(&snapshot)?,
                );
            }
        }
        "/cancel" => {
            let run_id = active.ok_or_else(|| invalid("no active run"))?;
            handle.cancel(run_id).await?;
            if args.json {
                emit(json!({"type":"cancel_requested","run_id":run_id}));
            }
        }
        "/follow-up" => {
            let run_id = active.ok_or_else(|| invalid("no active run"))?;
            if value.is_empty() {
                return Err(invalid("usage: /follow-up TEXT").into());
            }
            handle
                .follow_up(run_id, PromptInput { text: value.into() })
                .await?;
            if args.json {
                emit(json!({"type":"queued","run_id":run_id}));
            }
        }
        "/new" | "/resume" => {
            if verb == "/resume" && value.is_empty() {
                return Err(invalid("usage: /resume SESSION").into());
            }
            *handle = sessions
                .open(runtime, (verb == "/resume").then_some(value))
                .await?;
            return Ok(Action::Switched);
        }
        "/tree" => {
            let tree = handle.tree().await?;
            if args.json {
                emit(json!({"type":"tree","tree":tree}));
            } else {
                for entry in tree.entries {
                    let parent = entry
                        .parent_id
                        .map_or_else(|| "root".into(), |id| id.to_string());
                    let message = serde_json::to_string(&entry.message)?;
                    let preview: String = message.chars().take(120).collect();
                    reply(
                        terminal.as_deref_mut(),
                        &format!(
                            "{}{} <- {parent} {preview}",
                            if tree.cursor == Some(entry.id) {
                                "* "
                            } else {
                                "  "
                            },
                            entry.id
                        ),
                    );
                }
                if tree.cursor.is_none() {
                    reply(terminal.as_deref_mut(), "* root");
                }
            }
        }
        "/branch" => {
            idle(active)?;
            if value == "root" {
                handle.navigate(None).await?;
            } else {
                let entry: EntryId = value
                    .parse()
                    .map_err(|_| invalid("usage: /branch ENTRY (or root)"))?;
                handle.branch(entry).await?;
            }
            if args.json {
                emit(json!({"type":"snapshot","snapshot":handle.snapshot()}));
            }
        }
        "/skills" => {
            if args.json {
                let skills: Vec<_> = sessions.resources.skills.iter().map(|skill| json!({"name":skill.name,"description":skill.description,"path":skill.path})).collect();
                emit(json!({"type":"skills","skills":skills}));
            } else {
                for skill in &sessions.resources.skills {
                    reply(
                        terminal.as_deref_mut(),
                        &format!(
                            "{}: {} ({})",
                            skill.name,
                            skill.description,
                            skill.path.display()
                        ),
                    );
                }
                if sessions.resources.skills.is_empty() {
                    reply(
                        terminal.as_deref_mut(),
                        "No skills found in .agents/skills or .rpi/skills.",
                    );
                }
            }
        }
        "/compact" => {
            idle(active)?;
            let (entry, summary) = value
                .split_once(char::is_whitespace)
                .ok_or_else(|| invalid("usage: /compact ENTRY SUMMARY"))?;
            let entry: EntryId = entry
                .parse()
                .map_err(|_| invalid("usage: /compact ENTRY SUMMARY"))?;
            let projection = handle.compact(summary.trim().into(), entry).await?;
            if args.json {
                emit(
                    json!({"type":"compacted","projection":projection,"snapshot":handle.snapshot()}),
                );
            } else {
                reply(
                    terminal.as_deref_mut(),
                    &format!("Compacted context; retained history starts at entry {entry}."),
                );
            }
        }
        "/templates" => {
            if args.json {
                let templates: Vec<_> = sessions
                    .resources
                    .templates
                    .iter()
                    .map(|template| json!({"name":template.name,"path":template.path}))
                    .collect();
                emit(json!({"type":"templates","templates":templates}));
            } else {
                for template in &sessions.resources.templates {
                    reply(
                        terminal.as_deref_mut(),
                        &format!("{} ({})", template.name, template.path.display()),
                    );
                }
                if sessions.resources.templates.is_empty() {
                    reply(terminal, "No prompt templates found in .rpi/prompts.");
                }
            }
        }
        "/skill" | "/template" => {
            let (name, arguments) = value.split_once(char::is_whitespace).unwrap_or((value, ""));
            let text = if verb == "/skill" {
                let skill = sessions
                    .resources
                    .skills
                    .iter()
                    .find(|skill| skill.name == name)
                    .ok_or_else(|| invalid("unknown skill; use /skills"))?;
                format!(
                    "Use skill {} from {}:\n\n{}\n\n{}",
                    skill.name,
                    skill.path.display(),
                    skill.load().await?,
                    arguments.trim()
                )
            } else {
                sessions
                    .resources
                    .templates
                    .iter()
                    .find(|template| template.name == name)
                    .ok_or_else(|| invalid("unknown template; use /templates"))?
                    .expand(arguments.trim())
            };
            return submit(handle, active, text, args).await;
        }
        _ if line.starts_with('/') => return Err(invalid("unknown command; use /help").into()),
        _ => {
            return submit(handle, active, line.into(), args).await;
        }
    }
    Ok(Action::Continue)
}

async fn submit(
    handle: &SessionHandle,
    active: Option<RunId>,
    text: String,
    args: &args::Args,
) -> CliResult<Action> {
    let input = PromptInput { text };
    if let Some(run_id) = active {
        handle.steer(run_id, input).await?;
        if args.json {
            emit(json!({"type":"steering_accepted","run_id":run_id}));
        }
        Ok(Action::Continue)
    } else {
        let run_id = handle.submit(input).await?;
        if args.json {
            emit(json!({"type":"accepted","session_id":handle.session_id(),"run_id":run_id}));
        }
        Ok(Action::Started(run_id))
    }
}

fn idle(active: Option<RunId>) -> io::Result<()> {
    if active.is_some() {
        return Err(invalid(
            "wait for the active run or use /cancel before changing history",
        ));
    }
    Ok(())
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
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

fn announce_session(handle: &SessionHandle, args: &args::Args, interactive: bool) {
    if args.json {
        emit(json!({"type":"session","snapshot":handle.snapshot()}));
    } else if interactive {
        eprintln!("rpi: session {}; /help for commands", handle.session_id());
    }
    if interactive {
        prompt_marker(args);
    }
}

fn prompt_marker(args: &args::Args) {
    if !args.json {
        eprint!("rpi> ");
        let _ = io::stderr().flush();
    }
}

fn display_event(
    event: Result<RuntimeEvent, broadcast::error::RecvError>,
    args: &args::Args,
    streamed: Option<&mut String>,
) {
    match event {
        Ok(event) => {
            if args.json {
                emit(json!({"type":"event","event":event}));
            } else if streamed.is_some() || args.verbose {
                match event.event {
                    DisplayEvent::ModelRetry { retry, reason, .. } => {
                        if let Some(streamed) = streamed {
                            streamed.clear();
                        }
                        eprintln!("\nrpi: previous model draft discarded; retry {retry}: {reason}");
                    }
                    DisplayEvent::TextDelta { text, .. } => {
                        if let Some(streamed) = streamed {
                            streamed.push_str(&text);
                            print!("{text}");
                            let _ = io::stdout().flush();
                        }
                    }
                    DisplayEvent::ToolPreparing { name, .. } => eprintln!("[{name}] preparing"),
                    DisplayEvent::ToolSettled {
                        name,
                        content,
                        is_error,
                        ..
                    } => {
                        let status = if is_error { "failed" } else { "finished" };
                        if args.verbose {
                            eprintln!("[{name}] {status}\n{content}");
                        } else {
                            eprintln!("[{name}] {status}");
                        }
                    }
                    DisplayEvent::ToolProgress { update, .. } => {
                        if let Some(text) = update["text"].as_str() {
                            eprint!("{text}");
                        }
                    }
                    _ => {}
                }
            }
        }
        Err(broadcast::error::RecvError::Lagged(skipped)) => {
            if args.json {
                emit(json!({"type":"lagged","skipped":skipped,"resync":"/status"}));
            } else if args.verbose {
                eprintln!("rpi: progress skipped; execution continues");
            }
        }
        Err(broadcast::error::RecvError::Closed) => {}
    }
}

fn settled(handle: &SessionHandle, result: &RunResult, args: &args::Args, streamed: Option<&str>) {
    if args.json {
        emit(
            json!({"type":"result","session_id":handle.session_id(),"result":result,"snapshot":handle.snapshot()}),
        );
    } else {
        let streamed = streamed.unwrap_or_default();
        if !streamed.is_empty() {
            println!();
        }
        if !result.text.is_empty()
            && result.outcome != RunOutcome::Failed
            && (streamed.is_empty() || !streamed.ends_with(&result.text))
        {
            println!("{}", result.text);
        }
        if let Some(error) = &result.error {
            eprintln!("rpi: {error}");
        }
    }
}

fn emit(value: serde_json::Value) {
    println!("{value}");
}

fn report_error(json: bool, message: &str) {
    if json {
        emit(json!({"type":"error","message":message}));
    } else {
        eprintln!("rpi: {message}");
    }
}

fn exit_code(result: &RunResult) -> ExitCode {
    match result.outcome {
        RunOutcome::Completed => ExitCode::SUCCESS,
        RunOutcome::Cancelled => ExitCode::from(130),
        _ => ExitCode::FAILURE,
    }
}
