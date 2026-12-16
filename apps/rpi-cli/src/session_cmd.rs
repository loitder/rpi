//! Control-plane session management subcommands (`rpi session ls/show/fork/close`).

use crate::{
    args::{SessionAction, SessionSubcommand},
    connect::{self, AutoApprovePolicy},
};
use rpi_client::{CloseMode, ListSessionsQuery};
use rpi_protocol::{ArchivedFilter, ForkSessionRequest};
use std::process::ExitCode;

pub(crate) async fn run(args: SessionSubcommand) -> anyhow::Result<ExitCode> {
    let conn = connect::connect(&args.connect, AutoApprovePolicy::FromConfig).await?;
    let result = execute(&conn.client, args.action).await;
    let shutdown = conn.shutdown().await;
    result?;
    shutdown?;
    Ok(ExitCode::SUCCESS)
}

async fn execute(client: &rpi_client::Client, action: SessionAction) -> anyhow::Result<()> {
    match action {
        SessionAction::Ls { all, json } => {
            let archived = if all {
                ArchivedFilter::All
            } else {
                ArchivedFilter::False
            };
            let page = client
                .list_sessions(ListSessionsQuery::new().with_archived(archived))
                .await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&page)?);
            } else if page.data.is_empty() {
                println!("No sessions found.");
            } else {
                println!(
                    "{:<24} {:<10} {:<10} {:<20} TITLE / CWD",
                    "SESSION ID", "STATUS", "LOADED", "MODEL"
                );
                for session in &page.data {
                    let loaded = if session.loaded { "loaded" } else { "disk" };
                    let label = session.title.as_deref().unwrap_or(&session.cwd);
                    println!(
                        "{:<24} {:<10} {:<10} {:<20} {}",
                        session.id,
                        format!("{:?}", session.status).to_lowercase(),
                        loaded,
                        session.model.id,
                        label,
                    );
                }
            }
        }
        SessionAction::Show { session_id, json } => {
            let session = client.get_session(&session_id).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&session)?);
            } else {
                println!("Session: {}", session.id);
                if let Some(title) = &session.title {
                    println!("Title:   {title}");
                }
                println!("Status:  {:?}", session.status);
                println!("Loaded:  {}", session.loaded);
                println!("Model:   {}", session.model.id);
                println!("CWD:     {}", session.cwd);
                println!("Records: {}", session.record_seq.value());
                if let Some(run_id) = &session.active_run_id {
                    println!("Run:     {run_id}");
                }
                if let Some(parent) = &session.parent_session_id {
                    println!("Parent:  {parent}");
                }
                println!("Updated: {}", session.updated_at);
            }
        }
        SessionAction::Fork {
            session_id,
            from,
            title,
            json,
        } => {
            let forked = client
                .fork_session(
                    &session_id,
                    ForkSessionRequest {
                        from_item_id: from,
                        title,
                        metadata: None,
                    },
                )
                .await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&forked)?);
            } else {
                println!("{}", forked.id);
            }
        }
        SessionAction::Close {
            session_id,
            force,
            json,
        } => {
            let mode = if force {
                CloseMode::Force
            } else {
                CloseMode::Graceful
            };
            let closed = client.close_session(&session_id, mode).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&closed)?);
            } else {
                println!("Closed session {}.", closed.id);
            }
        }
    }
    Ok(())
}
