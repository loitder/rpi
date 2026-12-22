//! Lock-checked offline maintenance operations: `update_metadata`, `delete`, `gc`, `export`, `repair`.

use super::{ExportOptions, OfflineMetadataPatch, SessionStore};
use crate::{
    ArchiveUpdate, AssistantBlock, LiveSessionOverlay, LogEvent, LogPayload, LogRecord,
    NodePayload, SCHEMA_VERSION, SessionMetadataPatch, SessionState, StoreError, StoredPart,
    TitleUpdate, error,
    storage::{
        BACKUPS_DIR, EVENTS_FILE, FileLog, clean_orphan_tmp_files, delete_session_dir_locked,
        dir_size_bytes, read_fresh_meta, try_lock_session,
    },
};
use rpi_protocol::{
    CorruptSessionRecord, ExportFormat, ExportedSession, GcOptions, GcReport, RepairReport,
    RepairTarget, Session, SessionId, Timestamp, TitleSource, TruncatedTailRecord,
};
use std::{
    fs,
    path::Path,
    time::{Duration, SystemTime},
};

impl SessionStore {
    /// Updates metadata (`title`, `metadata`, `archived`) of an unlocked persisted session without
    /// spawning a live owner, MCP connections, or model clients.
    ///
    /// # Errors
    /// Returns [`StoreError::NotFound`], [`StoreError::Locked`], [`StoreError::Corrupt`], or
    /// [`StoreError::Io`].
    pub fn update_metadata(
        &self,
        id: &SessionId,
        patch: OfflineMetadataPatch,
    ) -> Result<Session, StoreError> {
        let dir = self.session_dir(id);
        let (mut file_log, loaded) = match FileLog::open(&dir) {
            Ok(pair) => pair,
            Err(StoreError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
                return Err(StoreError::NotFound(id.clone()));
            }
            Err(err) => return Err(err),
        };
        if loaded.records.is_empty() {
            return Err(StoreError::Corrupt {
                record_seq: 1,
                reason: "missing complete session header".into(),
            });
        }
        file_log.repair_tail(loaded.tail)?;
        let mut state = SessionState::replay(loaded.records)?;

        if patch.title.is_some() || patch.metadata.is_some() || patch.archived.is_some() {
            let now = Timestamp::now_utc();
            let event = LogEvent::SessionMetadataUpdated(SessionMetadataPatch {
                title: patch.title.map(|value| TitleUpdate {
                    value,
                    source: TitleSource::User,
                }),
                metadata: patch.metadata,
                archive: patch.archived.map(|archived| {
                    if archived {
                        ArchiveUpdate::Archive {
                            at: state.archived_at().cloned().unwrap_or_else(|| now.clone()),
                        }
                    } else {
                        ArchiveUpdate::Unarchive
                    }
                }),
                model: None,
                updated_at: now.clone(),
            });
            state.validate(&event)?;
            let next_seq = state
                .record_seq()
                .checked_next()
                .ok_or_else(|| StoreError::Invalid("record sequence exhausted".into()))?;
            let record = LogRecord {
                schema_version: SCHEMA_VERSION,
                record_seq: next_seq,
                timestamp: now.clone(),
                payload: LogPayload::Event(Box::new(event.clone())),
            };
            file_log.append_bytes(&record.encode()?)?;
            state.apply(event, next_seq, now);
            let meta = state.to_meta(file_log.len());
            file_log.write_meta(&meta)?;
        }
        drop(file_log);
        self.invalidate_cache(id);
        Ok(state.session_snapshot(LiveSessionOverlay::persisted(
            state.inferred_persisted_status(),
        )))
    }

    /// Permanently removes a persisted session directory (`ses_xxx/`) after acquiring its exclusive
    /// file lock and atomically renaming it out of sight.
    ///
    /// # Errors
    /// Returns [`StoreError::NotFound`], [`StoreError::Locked`], or [`StoreError::Io`].
    pub fn delete(&self, id: &SessionId) -> Result<(), StoreError> {
        let dir = self.session_dir(id);
        match delete_session_dir_locked(&dir) {
            Ok(_) => {
                self.invalidate_cache(id);
                Ok(())
            }
            Err(StoreError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
                Err(StoreError::NotFound(id.clone()))
            }
            Err(err) => Err(err),
        }
    }

    /// Safely garbage-collects expired **archived** sessions, orphaned `.*.tmp` files, and stale
    /// tail backups.
    ///
    /// Never removes unarchived sessions and never removes sessions currently locked by another
    /// active owner (recording them in [`GcReport::skipped_locked`]).
    ///
    /// # Errors
    /// Returns [`StoreError::Io`] on directory scan errors.
    pub fn gc(&self, options: GcOptions) -> Result<GcReport, StoreError> {
        let mut report = GcReport {
            dry_run: options.dry_run,
            ..GcReport::default()
        };
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(report),
            Err(source) => return Err(error::io(&self.root, source)),
        };

        let now = SystemTime::now();
        let archive_cutoff = options.older_than_days.map(|days| {
            now.checked_sub(Duration::from_secs(u64::from(days) * 86_400))
                .unwrap_or(SystemTime::UNIX_EPOCH)
        });
        let backup_cutoff = options.clean_backups_older_than_days.map(|days| {
            now.checked_sub(Duration::from_secs(u64::from(days) * 86_400))
                .unwrap_or(SystemTime::UNIX_EPOCH)
        });

        for entry in entries {
            let entry = entry.map_err(|source| error::io(&self.root, source))?;
            let dir = entry.path();
            let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with('.') || !dir.is_dir() {
                continue;
            }
            let Ok(id) = name.parse::<SessionId>() else {
                continue;
            };
            let events_path = dir.join(EVENTS_FILE);
            let Ok(events_meta) = fs::metadata(&events_path) else {
                continue;
            };

            // Check if this session is an expired archived session.
            if let Some(cutoff) = archive_cutoff
                && let Ok(Some(session)) = self.load_summary_fast(
                    &dir,
                    &id,
                    events_meta.len(),
                    events_meta.modified().ok(),
                )
                && session.archived_at.is_some()
                && is_older_than_cutoff(&events_meta, &session.updated_at, cutoff)
            {
                match try_lock_session(&dir) {
                    Ok(lock_file) => {
                        let size = dir_size_bytes(&dir);
                        drop(lock_file);
                        if options.dry_run {
                            report.removed_sessions.push(id);
                            report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(size);
                        } else {
                            match delete_session_dir_locked(&dir) {
                                Ok(reclaimed) => {
                                    self.invalidate_cache(&id);
                                    report.removed_sessions.push(id);
                                    report.reclaimed_bytes =
                                        report.reclaimed_bytes.saturating_add(reclaimed);
                                }
                                Err(StoreError::Locked(_)) => {
                                    report.skipped_locked.push(id);
                                }
                                Err(err) => return Err(err),
                            }
                        }
                        continue;
                    }
                    Err(StoreError::Locked(_)) => {
                        report.skipped_locked.push(id);
                        continue;
                    }
                    Err(err) => return Err(err),
                }
            }

            // Otherwise, for unlocked sessions, optionally clean orphan .tmp and stale backups.
            if !options.clean_orphan_tmp && backup_cutoff.is_none() {
                continue;
            }
            let Ok(_lock) = try_lock_session(&dir) else {
                continue;
            };
            if options.clean_orphan_tmp {
                let (removed, reclaimed) = clean_orphan_tmp_files(&dir, options.dry_run)?;
                report.removed_orphan_tmp_files += removed;
                report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(reclaimed);
            }
            if let Some(cutoff) = backup_cutoff {
                let (removed, reclaimed) =
                    clean_stale_backups(&dir.join(BACKUPS_DIR), cutoff, options.dry_run)?;
                report.removed_backup_files += removed;
                report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(reclaimed);
            }
        }

        report.removed_sessions.sort();
        report.skipped_locked.sort();
        Ok(report)
    }

    /// Exports a persisted session as Markdown or JSON with optional secret redaction (lock-free).
    ///
    /// # Errors
    /// Returns [`StoreError::NotFound`], [`StoreError::Corrupt`], or [`StoreError::Invalid`].
    pub fn export(
        &self,
        id: &SessionId,
        options: ExportOptions,
    ) -> Result<ExportedSession, StoreError> {
        let state = self.read_state(id)?;
        let content = match options.format {
            ExportFormat::Markdown => render_markdown(&state),
            ExportFormat::Json => {
                let session = state.session_snapshot(LiveSessionOverlay::persisted(
                    state.inferred_persisted_status(),
                ));
                let payload = serde_json::json!({
                    "session": session,
                    "tree": state.tree_view(),
                    "items": state.active_items(),
                });
                serde_json::to_string_pretty(&payload)
                    .map_err(|err| StoreError::Invalid(err.to_string()))?
            }
        };
        let content = if options.redact {
            redact_secrets(&content)
        } else {
            content
        };
        Ok(ExportedSession {
            session_id: id.clone(),
            format: options.format,
            content,
        })
    }

    /// Scans one or all persisted sessions, truncating incomplete crash tails, cleaning orphan
    /// `.tmp` files, rebuilding stale/missing `meta.json`, and reporting locked or corrupt logs.
    ///
    /// # Errors
    /// Returns [`StoreError::NotFound`] (when `RepairTarget::One` does not exist) or [`StoreError::Io`].
    pub fn repair(&self, target: RepairTarget) -> Result<RepairReport, StoreError> {
        let mut report = RepairReport::default();
        let ids: Vec<SessionId> = match target {
            RepairTarget::One { session_id } => {
                if !self.session_dir(&session_id).join(EVENTS_FILE).is_file() {
                    return Err(StoreError::NotFound(session_id));
                }
                vec![session_id]
            }
            RepairTarget::All => {
                let entries = match fs::read_dir(&self.root) {
                    Ok(entries) => entries,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(report),
                    Err(source) => return Err(error::io(&self.root, source)),
                };
                let mut found = Vec::new();
                for entry in entries {
                    let entry = entry.map_err(|source| error::io(&self.root, source))?;
                    let dir = entry.path();
                    if !dir.is_dir() || !dir.join(EVENTS_FILE).is_file() {
                        continue;
                    }
                    if let Some(name) = dir.file_name().and_then(|n| n.to_str())
                        && let Ok(id) = name.parse::<SessionId>()
                    {
                        found.push(id);
                    }
                }
                found.sort();
                found
            }
        };

        for id in ids {
            report.scanned += 1;
            let dir = self.session_dir(&id);
            let (mut file_log, loaded) = match FileLog::open(&dir) {
                Ok(pair) => pair,
                Err(StoreError::Locked(_)) => {
                    report.skipped_locked.push(id);
                    continue;
                }
                Err(
                    err
                    @ (StoreError::Corrupt { .. } | StoreError::UnsupportedSchemaVersion { .. }),
                ) => {
                    report.corrupt.push(CorruptSessionRecord {
                        session_id: id,
                        error: err.to_string(),
                    });
                    continue;
                }
                Err(err) => return Err(err),
            };

            let truncated = file_log.repair_tail(loaded.tail)?;
            if truncated > 0 {
                report.truncated_tails.push(TruncatedTailRecord {
                    session_id: id.clone(),
                    truncated_bytes: truncated,
                });
            }
            let _ = clean_orphan_tmp_files(&dir, false);

            match SessionState::replay(loaded.records) {
                Ok(state) => {
                    let needs_meta =
                        truncated > 0 || read_fresh_meta(&dir, file_log.len()).is_none();
                    if needs_meta {
                        let meta = state.to_meta(file_log.len());
                        file_log.write_meta(&meta)?;
                        self.invalidate_cache(&id);
                        report.rebuilt_meta.push(id);
                    }
                }
                Err(err) => {
                    report.corrupt.push(CorruptSessionRecord {
                        session_id: id,
                        error: err.to_string(),
                    });
                }
            }
        }
        Ok(report)
    }
}

fn is_older_than_cutoff(
    events_meta: &fs::Metadata,
    updated_at: &Timestamp,
    cutoff: SystemTime,
) -> bool {
    if let Ok(mtime) = events_meta.modified() {
        return mtime <= cutoff;
    }
    let cutoff_ms = cutoff
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let cutoff_ts = Timestamp::from_unix_millis(cutoff_ms);
    updated_at <= &cutoff_ts
}

fn clean_stale_backups(
    backups_dir: &Path,
    cutoff: SystemTime,
    dry_run: bool,
) -> Result<(usize, u64), StoreError> {
    let entries = match fs::read_dir(backups_dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok((0, 0)),
        Err(source) => return Err(error::io(backups_dir, source)),
    };
    let mut removed = 0usize;
    let mut reclaimed = 0u64;
    for entry in entries {
        let entry = entry.map_err(|source| error::io(backups_dir, source))?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if let Ok(mtime) = meta.modified()
            && mtime <= cutoff
        {
            if !dry_run {
                let _ = fs::remove_file(&path);
            }
            removed += 1;
            reclaimed = reclaimed.saturating_add(meta.len());
        }
    }
    Ok((removed, reclaimed))
}

fn render_markdown(state: &SessionState) -> String {
    use std::fmt::Write as _;

    let mut out = String::new();
    let title = state.title().unwrap_or(state.session_id().as_str());
    let _ = writeln!(out, "# {title}\n");
    let _ = writeln!(out, "- **Session**: `{}`", state.session_id());
    if let Some(branch) = &state.workspace().git_branch {
        let _ = writeln!(
            out,
            "- **Project**: `{}` (`{branch}`)",
            state.workspace().project_id
        );
    } else {
        let _ = writeln!(out, "- **Project**: `{}`", state.workspace().project_id);
    }
    let _ = writeln!(out, "- **Model**: `{}`", state.model().id);
    let usage = state.usage();
    let _ = writeln!(
        out,
        "- **Usage**: {} in / {} out ({} cache read)",
        usage.input_tokens.unwrap_or(0),
        usage.output_tokens.unwrap_or(0),
        usage.cache_read_tokens.unwrap_or(0),
    );
    out.push_str("\n---\n");

    for node in state.active_nodes() {
        match &node.payload {
            NodePayload::User(user) => {
                let _ = writeln!(out, "\n## User (`{}`, {})\n", node.id, node.created_at);
                for part in &user.parts {
                    match part {
                        StoredPart::Text { text } => {
                            let _ = writeln!(out, "{text}\n");
                        }
                        StoredPart::Image {
                            artifact_id,
                            media_type,
                            bytes,
                        } => {
                            let _ = writeln!(
                                out,
                                "> Attachment: `{artifact_id}` (`{media_type}`, {bytes} B)\n"
                            );
                        }
                        StoredPart::File { path, .. } => {
                            let _ = writeln!(out, "> File: `{path}`\n");
                        }
                    }
                }
            }
            NodePayload::Assistant(assistant) => {
                let step = node
                    .step_index
                    .map(|s| format!(", Step {s}"))
                    .unwrap_or_default();
                let _ = writeln!(out, "\n## Assistant (`{}`{step})\n", node.id);
                for block in &assistant.content {
                    match block {
                        AssistantBlock::Text { text } => {
                            let _ = writeln!(out, "{text}\n");
                        }
                        AssistantBlock::Thinking { thinking, .. } => {
                            let _ = writeln!(
                                out,
                                "<details><summary>Reasoning</summary>\n\n{thinking}\n\n</details>\n"
                            );
                        }
                        AssistantBlock::RedactedThinking { .. } => {
                            let _ = writeln!(out, "_[redacted reasoning]_\n");
                        }
                        AssistantBlock::ToolCall {
                            id: _,
                            name,
                            arguments,
                        } => {
                            let args = serde_json::to_string_pretty(arguments)
                                .unwrap_or_else(|_| arguments.to_string());
                            let _ =
                                writeln!(out, "### Tool Call: `{name}`\n```json\n{args}\n```\n");
                        }
                    }
                }
            }
            NodePayload::ToolResult(result) => {
                let status = if result.is_error { "error" } else { "ok" };
                let _ = writeln!(out, "### Tool Result: `{}` ({status})", result.tool_name);
                if let Some(art) = &result.artifact_id {
                    let _ = writeln!(out, "> Full output artifact: `{art}`");
                }
                let _ = writeln!(out, "```text\n{}\n```\n", result.content);
            }
            NodePayload::Compaction(compaction) => {
                let _ = writeln!(out, "\n## Compaction (`{}`)\n", node.id);
                let _ = writeln!(out, "{}\n", compaction.summary);
            }
        }
    }
    out
}

/// Redacts common API key prefixes, Bearer tokens, PEM blocks, and `key=value` secret assignments.
pub(crate) fn redact_secrets(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut in_pem = false;

    for line in input.split_inclusive('\n') {
        if line.contains("-----BEGIN ") && line.contains("PRIVATE KEY-----") {
            in_pem = true;
            output.push_str("[REDACTED_PRIVATE_KEY]\n");
            continue;
        }
        if in_pem {
            if line.contains("-----END ") && line.contains("PRIVATE KEY-----") {
                in_pem = false;
            }
            continue;
        }
        output.push_str(&redact_line(line));
    }
    output
}

fn redact_line(line: &str) -> String {
    const TOKEN_PREFIXES: &[&str] = &[
        "sk-ant-",
        "sk-proj-",
        "sk-",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "github_pat_",
        "AKIA",
        "xoxb-",
        "xoxp-",
    ];

    let mut result = line.to_owned();

    // Redact `Bearer <token>`
    result = redact_after_marker(&result, "Bearer ");
    result = redact_after_marker(&result, "bearer ");

    // Redact `api_key=...`, `token=...`, `secret=...`, `password=...`
    for key in [
        "api_key=",
        "API_KEY=",
        "apiKey\":",
        "token=",
        "TOKEN=",
        "secret=",
        "SECRET=",
        "password=",
        "PASSWORD=",
    ] {
        result = redact_after_marker(&result, key);
    }

    // Redact known secret token prefixes anywhere in the line.
    for prefix in TOKEN_PREFIXES {
        let mut cursor = 0;
        while let Some(pos) = result[cursor..].find(prefix) {
            let start = cursor + pos;
            let rest = &result[start + prefix.len()..];
            let token_len = rest
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
                .count();
            if token_len >= 8 {
                let end = start + prefix.len() + token_len;
                result.replace_range(start..end, "[REDACTED]");
                cursor = start + "[REDACTED]".len();
            } else {
                cursor = start + prefix.len();
            }
        }
    }
    result
}

fn redact_after_marker(line: &str, marker: &str) -> String {
    let mut out = line.to_owned();
    let mut cursor = 0;
    while let Some(pos) = out[cursor..].find(marker) {
        let val_start = cursor + pos + marker.len();
        let rest = &out[val_start..];
        let trimmed_offset = rest
            .bytes()
            .take_while(|b| matches!(b, b' ' | b'"' | b'\''))
            .count();
        let secret_start = val_start + trimmed_offset;
        let secret_len = out[secret_start..]
            .bytes()
            .take_while(|b| {
                !b.is_ascii_whitespace() && !matches!(b, b'"' | b'\'' | b',' | b'}' | b')')
            })
            .count();
        if secret_len >= 6 && !out[secret_start..].starts_with("[REDACTED") {
            let secret_end = secret_start + secret_len;
            out.replace_range(secret_start..secret_end, "[REDACTED]");
            cursor = secret_start + "[REDACTED]".len();
        } else {
            cursor = val_start;
        }
    }
    out
}
