//! Control-plane session management subcommands (`rpi session ls/show/rename/archive/unarchive/fork/close/rm`).

use crate::{
    args::{SessionAction, SessionSubcommand},
    connect,
};
use rpi_client::{CloseMode, ListSessionsQuery};
use rpi_protocol::{ArchivedFilter, ForkSessionRequest, UpdateSessionRequest};
use std::{path::Path, process::ExitCode};

pub(crate) async fn run(args: SessionSubcommand) -> anyhow::Result<ExitCode> {
    let conn = connect::connect_target(&args.target).await?;
    let result = execute(&conn.client, &conn.cwd, args.action).await;
    let shutdown = conn.shutdown().await;
    result?;
    shutdown?;
    Ok(ExitCode::SUCCESS)
}

async fn execute(
    client: &rpi_client::Client,
    cwd: &Path,
    action: SessionAction,
) -> anyhow::Result<()> {
    match action {
        SessionAction::Ls { global, all, json } => {
            let archived = if all {
                ArchivedFilter::All
            } else {
                ArchivedFilter::False
            };
            let mut query = ListSessionsQuery::new().with_archived(archived);
            if !global {
                query = query.with_cwd(cwd.to_string_lossy().into_owned());
            }
            let page = client.list_sessions(query).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&page)?);
            } else if page.data.is_empty() {
                if global {
                    println!("No sessions found.");
                } else {
                    println!(
                        "No sessions found in {} (use -g/--global to list all workspaces).",
                        cwd.display()
                    );
                }
            } else if global {
                println!(
                    "{:<24} {:<10} {:<8} {:<20} {:<32} CWD",
                    "SESSION ID", "STATUS", "STATE", "MODEL", "TITLE"
                );
                for session in &page.data {
                    let state = session_state_label(session);
                    let title = session.title.as_deref().unwrap_or("-");
                    println!(
                        "{:<24} {:<10} {:<8} {:<20} {:<32} {}",
                        session.id,
                        format!("{:?}", session.status).to_lowercase(),
                        state,
                        session.model.id,
                        truncate_column(title, 32),
                        session.cwd,
                    );
                }
            } else {
                println!(
                    "{:<24} {:<10} {:<8} {:<20} TITLE",
                    "SESSION ID", "STATUS", "STATE", "MODEL"
                );
                for session in &page.data {
                    let state = session_state_label(session);
                    let title = session.title.as_deref().unwrap_or("-");
                    println!(
                        "{:<24} {:<10} {:<8} {:<20} {}",
                        session.id,
                        format!("{:?}", session.status).to_lowercase(),
                        state,
                        session.model.id,
                        title,
                    );
                }
            }
        }
        SessionAction::Show { session_id, json } => {
            let session = client.get_session(&session_id).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&session)?);
            } else {
                println!("Session:  {}", session.id);
                if let Some(title) = &session.title {
                    println!("Title:    {title}");
                }
                println!("Status:   {:?}", session.status);
                println!("Loaded:   {}", session.loaded);
                if let Some(archived_at) = &session.archived_at {
                    println!("Archived: {archived_at}");
                }
                println!("Model:    {}", session.model.id);
                println!("CWD:      {}", session.cwd);
                println!("Records:  {}", session.record_seq.value());
                if let Some(run_id) = &session.active_run_id {
                    println!("Run:      {run_id}");
                }
                if let Some(parent) = &session.parent_session_id {
                    println!("Parent:   {parent}");
                }
                println!("Updated:  {}", session.updated_at);
            }
        }
        SessionAction::Rename {
            session_id,
            title,
            json,
        } => {
            let updated = client
                .update_session(
                    &session_id,
                    UpdateSessionRequest {
                        title: Some(title),
                        ..Default::default()
                    },
                )
                .await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&updated)?);
            } else {
                println!(
                    "Renamed session {}: {}",
                    updated.id,
                    updated.title.as_deref().unwrap_or("")
                );
            }
        }
        SessionAction::Archive { session_id, json } => {
            let updated = client
                .update_session(
                    &session_id,
                    UpdateSessionRequest {
                        archived: Some(true),
                        ..Default::default()
                    },
                )
                .await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&updated)?);
            } else {
                println!("Archived session {}.", updated.id);
            }
        }
        SessionAction::Unarchive { session_id, json } => {
            let updated = client
                .update_session(
                    &session_id,
                    UpdateSessionRequest {
                        archived: Some(false),
                        ..Default::default()
                    },
                )
                .await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&updated)?);
            } else {
                println!("Unarchived session {}.", updated.id);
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
        SessionAction::Rm {
            session_id,
            force,
            json,
        } => {
            let mode = if force {
                CloseMode::Force
            } else {
                CloseMode::Graceful
            };
            let deleted = client.delete_session(&session_id, mode).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&deleted)?);
            } else {
                println!("Deleted session {}.", deleted.id);
            }
        }
    }
    Ok(())
}

fn session_state_label(session: &rpi_protocol::Session) -> &'static str {
    if session.archived_at.is_some() {
        "archived"
    } else if session.loaded {
        "loaded"
    } else {
        "disk"
    }
}

fn truncate_column(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}
