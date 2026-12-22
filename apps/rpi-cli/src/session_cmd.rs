//! Control-plane session management subcommands (`rpi session ls/show/rename/archive/unarchive/fork/export/gc/repair/close/rm`).

use crate::{
    args::{SessionAction, SessionSubcommand},
    connect,
    error::CliError,
};
use rpi_client::{CloseMode, ExportSessionQuery, ListSessionsQuery};
use rpi_protocol::{
    ArchivedFilter, ForkSessionRequest, GcOptions, RepairTarget, SessionOrigin, SessionStorage,
    UpdateSessionRequest,
};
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
        SessionAction::Ls {
            global,
            exact_cwd,
            query: text_query,
            all,
            include_empty,
            kind,
            json,
        } => {
            let archived = if all {
                ArchivedFilter::All
            } else {
                ArchivedFilter::False
            };
            let mut query = ListSessionsQuery::new()
                .with_archived(archived)
                .with_include_empty(include_empty);
            if exact_cwd {
                query = query.with_cwd(cwd.to_string_lossy().into_owned());
            } else if !global {
                query = query.with_project_cwd(cwd.to_string_lossy().into_owned());
            }
            if let Some(q) = text_query {
                query = query.with_query(q);
            }
            if let Some(kind) = kind {
                query = query.with_kind(kind.into());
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
                    "{:<24} {:<8} {:<5} {:<14} {:<10} {:<28} CWD",
                    "SESSION ID", "STATE", "RUNS", "BRANCH", "UPDATED", "TITLE"
                );
                for session in &page.data {
                    let state = session_state_label(session);
                    let branch = session.workspace.git_branch.as_deref().unwrap_or("-");
                    let updated = format_relative_time(session.updated_at.as_str());
                    let title = format_session_title(session);
                    println!(
                        "{:<24} {:<8} {:<5} {:<14} {:<10} {:<28} {}",
                        session.id,
                        state,
                        session.run_count,
                        truncate_column(branch, 14),
                        updated,
                        truncate_column(&title, 28),
                        session.cwd,
                    );
                }
            } else {
                println!(
                    "{:<24} {:<8} {:<5} {:<14} {:<10} TITLE",
                    "SESSION ID", "STATE", "RUNS", "BRANCH", "UPDATED"
                );
                for session in &page.data {
                    let state = session_state_label(session);
                    let branch = session.workspace.git_branch.as_deref().unwrap_or("-");
                    let updated = format_relative_time(session.updated_at.as_str());
                    let title = format_session_title(session);
                    println!(
                        "{:<24} {:<8} {:<5} {:<14} {:<10} {}",
                        session.id,
                        state,
                        session.run_count,
                        truncate_column(branch, 14),
                        updated,
                        title,
                    );
                }
            }
        }
        SessionAction::Show { session_id, json } => {
            let sid = connect::resolve_session_id(client, &session_id).await?;
            let session = client.get_session(&sid).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&session)?);
            } else {
                println!("Session:  {}", session.id);
                if let Some(title) = &session.title {
                    if let Some(src) = session.title_source {
                        println!("Title:    {title} ({src:?})");
                    } else {
                        println!("Title:    {title}");
                    }
                }
                println!("Status:   {:?}", session.status);
                println!("Storage:  {:?}", session.storage);
                println!("Loaded:   {}", session.loaded);
                if let Some(archived_at) = &session.archived_at {
                    println!("Archived: {archived_at}");
                }
                println!("Model:    {}", session.model.id);
                println!("CWD:      {}", session.cwd);
                if !session.workspace.project_id.is_empty() {
                    println!("Project:  {}", session.workspace.project_id);
                }
                if let Some(branch) = &session.workspace.git_branch {
                    println!("Branch:   {branch}");
                }
                println!(
                    "Counts:   {} runs, {} items (recordSeq {})",
                    session.run_count,
                    session.item_count,
                    session.record_seq.value()
                );
                if let Some(run_id) = &session.active_run_id {
                    println!("Run:      {run_id}");
                }
                if let Some(parent) = session.origin.parent_session_id() {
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
            let sid = connect::resolve_session_id(client, &session_id).await?;
            let updated = client
                .update_session(
                    &sid,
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
            let sid = connect::resolve_session_id(client, &session_id).await?;
            let updated = client
                .update_session(
                    &sid,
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
            let sid = connect::resolve_session_id(client, &session_id).await?;
            let updated = client
                .update_session(
                    &sid,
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
            let sid = connect::resolve_session_id(client, &session_id).await?;
            let forked = client
                .fork_session(
                    &sid,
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
        SessionAction::Export {
            session_id,
            format,
            no_redact,
            out,
            json,
        } => {
            let sid = connect::resolve_session_id(client, &session_id).await?;
            let exported = client
                .export_session(
                    &sid,
                    ExportSessionQuery {
                        format: format.into(),
                        redact: !no_redact,
                    },
                )
                .await?;
            if let Some(path) = out {
                std::fs::write(&path, &exported.content)?;
                if json {
                    println!("{}", serde_json::to_string_pretty(&exported)?);
                } else {
                    println!(
                        "Exported session {} to {} ({} bytes).",
                        exported.session_id,
                        path.display(),
                        exported.content.len()
                    );
                }
            } else if json {
                println!("{}", serde_json::to_string_pretty(&exported)?);
            } else {
                print!("{}", exported.content);
                if !exported.content.ends_with('\n') {
                    println!();
                }
            }
        }
        SessionAction::Gc {
            dry_run,
            older_than_days,
            clean_orphan_tmp,
            clean_backups_older_than_days,
            json,
        } => {
            let report = client
                .gc_sessions(GcOptions {
                    dry_run,
                    older_than_days,
                    clean_orphan_tmp,
                    clean_backups_older_than_days,
                })
                .await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                let prefix = if report.dry_run { "GC dry-run" } else { "GC" };
                println!(
                    "{prefix}: removed {} session(s), {} orphan tmp file(s), {} backup(s); reclaimed {} bytes.",
                    report.removed_sessions.len(),
                    report.removed_orphan_tmp_files,
                    report.removed_backup_files,
                    report.reclaimed_bytes,
                );
                if !report.skipped_locked.is_empty() {
                    println!("Skipped {} locked session(s).", report.skipped_locked.len());
                }
            }
        }
        SessionAction::Repair {
            session_id,
            all,
            json,
        } => {
            let target = if all {
                RepairTarget::All
            } else if let Some(raw) = session_id {
                let sid = connect::resolve_session_id(client, &raw).await?;
                RepairTarget::One { session_id: sid }
            } else {
                return Err(CliError::invalid_arg(
                    "specify a <SESSION_ID> or pass `--all` to repair all unlocked sessions",
                )
                .into());
            };
            let report = client.repair_sessions(target).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "Repaired/scanned {} session(s): {} meta rebuilt, {} truncated tail(s), {} locked skipped, {} corrupt.",
                    report.scanned,
                    report.rebuilt_meta.len(),
                    report.truncated_tails.len(),
                    report.skipped_locked.len(),
                    report.corrupt.len(),
                );
                for entry in &report.corrupt {
                    println!("  corrupt {}: {}", entry.session_id, entry.error);
                }
            }
        }
        SessionAction::Close {
            session_id,
            force,
            json,
        } => {
            let sid = connect::resolve_session_id(client, &session_id).await?;
            let mode = if force {
                CloseMode::Force
            } else {
                CloseMode::Graceful
            };
            let closed = client.close_session(&sid, mode).await?;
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
            let sid = connect::resolve_session_id(client, &session_id).await?;
            let mode = if force {
                CloseMode::Force
            } else {
                CloseMode::Graceful
            };
            let deleted = client.delete_session(&sid, mode).await?;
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
    } else if session.storage == SessionStorage::Draft {
        "draft"
    } else if session.storage == SessionStorage::Memory {
        "memory"
    } else if session.loaded {
        "loaded"
    } else {
        "disk"
    }
}

fn format_session_title(session: &rpi_protocol::Session) -> String {
    let base = session.title.as_deref().unwrap_or("-");
    match &session.origin {
        SessionOrigin::Fork { .. } => {
            if let Some(parent) = session.origin.parent_session_id() {
                let short_parent: String = parent.as_str().chars().take(10).collect();
                format!("{base} [fork:{short_parent}]")
            } else {
                format!("{base} [fork]")
            }
        }
        SessionOrigin::Subagent { .. } => format!("{base} [subagent]"),
        SessionOrigin::User => base.to_owned(),
    }
}

/// Formats an RFC-3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`) into a concise relative string.
pub(crate) fn format_relative_time(ts: &str) -> String {
    let Some(epoch_secs) = parse_rfc3339_utc_secs(ts) else {
        return fallback_timestamp(ts);
    };
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(epoch_secs);
    let diff = now_secs - epoch_secs;
    if diff < 0 {
        return fallback_timestamp(ts);
    }
    if diff < 60 {
        "just now".to_owned()
    } else if diff < 3_600 {
        format!("{}m ago", diff / 60)
    } else if diff < 86_400 {
        format!("{}h ago", diff / 3_600)
    } else if diff < 86_400 * 30 {
        format!("{}d ago", diff / 86_400)
    } else {
        fallback_timestamp(ts)
    }
}

fn fallback_timestamp(ts: &str) -> String {
    if ts.len() >= 16 && ts.as_bytes()[10] == b'T' {
        format!("{} {}", &ts[5..10], &ts[11..16])
    } else {
        ts.to_owned()
    }
}

fn parse_rfc3339_utc_secs(ts: &str) -> Option<i64> {
    if ts.len() < 19
        || ts.as_bytes()[4] != b'-'
        || ts.as_bytes()[7] != b'-'
        || ts.as_bytes()[10] != b'T'
    {
        return None;
    }
    let year: i64 = ts[0..4].parse().ok()?;
    let month: u32 = ts[5..7].parse().ok()?;
    let day: u32 = ts[8..10].parse().ok()?;
    let hour: i64 = ts[11..13].parse().ok()?;
    let minute: i64 = ts[14..16].parse().ok()?;
    let second: i64 = ts[17..19].parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + hour * 3_600 + minute * 60 + second)
}

/// Howard Hinnant's civil-to-days algorithm (days since 1970-01-01).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

fn truncate_column(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}
