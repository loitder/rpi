use crate::{
    args::{Args, Mode, SubCommand},
    error::invalid,
    serve,
    sessions::{SessionSource, Sessions},
    settings,
};
use rpi_agent::CancellationToken;
use rpi_harness::{ResourceCatalog, Runtime, SessionStore, mcp::McpConnection};
use std::{
    collections::BTreeMap,
    io::{self, IsTerminal},
    process::ExitCode,
    sync::Arc,
};

#[derive(Default)]
pub(crate) struct Lifecycle {
    pub runtime: Arc<Runtime>,
    connections: Vec<McpConnection>,
    finished: bool,
}

impl Lifecycle {
    pub async fn shutdown(&mut self) -> anyhow::Result<()> {
        if self.finished {
            return Ok(());
        }
        let shutdown = self.runtime.shutdown().await;
        let mut first = None;
        for connection in &self.connections {
            if let Err(error) = connection.close().await {
                first.get_or_insert(error);
            }
        }
        self.connections.clear();
        self.finished = true;
        shutdown?;
        if let Some(error) = first {
            return Err(error.into());
        }
        Ok(())
    }
}

pub(crate) async fn run(args: Args) -> anyhow::Result<ExitCode> {
    if let Some(SubCommand::Serve(serve_args)) = args.command {
        return serve::run(serve_args).await;
    }
    if args.tui && (!io::stdin().is_terminal() || !io::stdout().is_terminal()) {
        return Err(invalid("--tui requires a terminal on stdin and stdout").into());
    }
    let args = args.launch(io::stdin().is_terminal());
    let settings::Loaded {
        client,
        model,
        request_options,
        mut settings,
        mcp_servers,
    } = settings::load(&args.overrides)?;
    let mut lifecycle = Lifecycle::default();
    let result = async {
        for config in mcp_servers {
            lifecycle
                .connections
                .push(McpConnection::connect(config, CancellationToken::new()).await?);
            let connection = lifecycle
                .connections
                .last()
                .expect("successful MCP connection retained for cleanup");
            settings
                .extensions
                .push(connection.extension(CancellationToken::new()).await?);
        }
        let directory = args
            .session_dir
            .unwrap_or_else(|| settings.cwd.join(".rpi/sessions"));
        tokio::fs::create_dir_all(&directory).await?;
        let store = SessionStore::new(directory);
        let resources = ResourceCatalog::discover(&settings).await?;
        let mut sessions = Sessions {
            source: Arc::new(SessionSource {
                approval: rpi_harness::ApprovalOptions {
                    channel: match &args.mode {
                        Mode::Tui
                        | Mode::Lines {
                            interactive: true,
                            output: crate::args::Output { json: false, .. },
                        } => rpi_harness::ApprovalChannel::Handle,
                        _ => rpi_harness::ApprovalChannel::Disabled,
                    },
                    timeout: None,
                },
                client,
                model,
                request_options,
                settings,
                store,
                resources,
            }),
            handles: BTreeMap::new(),
        };
        let handle = sessions
            .source
            .open(&lifecycle.runtime, args.resume.as_deref())
            .await?;
        sessions
            .handles
            .insert(handle.session_id().to_string(), handle.clone());
        match args.mode {
            Mode::Print { prompt, output } => crate::print::run(&handle, prompt, &output).await,
            Mode::Lines {
                output,
                interactive,
            } => {
                crate::repl::run(
                    &lifecycle.runtime,
                    &mut sessions,
                    handle,
                    &output,
                    interactive,
                )
                .await
            }
            Mode::Tui => crate::tui::run(&mut lifecycle, &mut sessions, handle).await,
        }
    }
    .await;
    // Initialization failures and frontend I/O failures also settle every resource.
    let shutdown = lifecycle.shutdown().await;
    let code = result?;
    shutdown?;
    Ok(code)
}
