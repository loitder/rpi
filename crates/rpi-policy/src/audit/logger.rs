//! Structured permission audit events, in-memory ring buffer, async non-blocking JSONL writer,
//! and multi-sink fanout dispatcher.

use crate::{
    audit::redact::redact_secrets,
    error::AuditError,
    guardian::ClassifierVerdict,
    model::{PermissionMode, PolicyDecision, RuleRef, SandboxMode, ToolAction},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    fmt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::{
    fs::OpenOptions,
    io::AsyncWriteExt,
    sync::{mpsc, oneshot},
};

/// Default bounded capacity for [`InMemoryAuditSink`].
pub const DEFAULT_IN_MEMORY_AUDIT_CAPACITY: usize = 200;

/// Default bounded channel buffer size for [`JsonlAuditLogger`].
const DEFAULT_JSONL_CHANNEL_CAPACITY: usize = 1024;

/// Authoritative component that produced the final authorization decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionSource {
    /// Explicit policy rule (from Managed, CLI, Local, Session, Shared, or User tier).
    PolicyRule,
    /// Stateless `PermissionMode × ToolAction` default fallback matrix.
    ModeDefault,
    /// Programmable `PreToolUse` or `PermissionRequest` hook.
    Hook,
    /// AI Safety Classifier / Guardian in `PermissionMode::Auto`.
    Classifier,
    /// Interactive human decision (or headless transport rejection).
    User,
    /// Dynamic one-shot OS sandbox capability escalation.
    SandboxEscalation,
}

impl DecisionSource {
    /// Returns the canonical snake_case string label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PolicyRule => "policy_rule",
            Self::ModeDefault => "mode_default",
            Self::Hook => "hook",
            Self::Classifier => "classifier",
            Self::User => "user",
            Self::SandboxEscalation => "sandbox_escalation",
        }
    }
}

impl fmt::Display for DecisionSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Structured, secret-redacted audit record emitted for every tool authorization decision
/// and sandbox escalation event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PermissionAuditEvent {
    /// RFC3339 UTC timestamp when the decision was recorded.
    pub timestamp: String,
    /// Owning session identifier.
    pub session_id: String,
    /// Invoking agent or subagent identifier.
    pub agent_id: String,
    /// Unique tool call correlation identifier.
    pub tool_call_id: String,
    /// Canonical normalized action kind (`file_read`, `file_write`, `shell_exec`, `network_fetch`, `mcp_call`, `generic_tool`).
    pub action_kind: String,
    /// Secret-redacted human-readable action summary (never contains plaintext credentials).
    pub action_summary: String,
    /// Effective [`PermissionMode`] at decision time.
    pub permission_mode: PermissionMode,
    /// Effective [`SandboxMode`] at decision time.
    pub sandbox_mode: SandboxMode,
    /// Final authorization decision (`Allow`, `Ask`, or `Deny`).
    pub final_decision: PolicyDecision,
    /// Component that settled the final decision.
    pub decision_source: DecisionSource,
    /// Winning explicit rule reference, if decided by a rule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_rule: Option<RuleRef>,
    /// Guardian classifier verdict when `Auto` mode evaluated the action.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classifier_verdict: Option<ClassifierVerdict>,
    /// End-to-end authorization latency in milliseconds.
    pub latency_ms: u64,
}

impl PermissionAuditEvent {
    /// Returns a sanitized copy of `self` guaranteeing `action_summary` and any classifier
    /// rationale have passed through [`redact_secrets`].
    #[must_use]
    pub fn redacted(mut self) -> Self {
        self.action_summary = redact_secrets(&self.action_summary);
        if let Some(verdict) = &mut self.classifier_verdict {
            verdict.rationale = redact_secrets(&verdict.rationale);
        }
        self
    }
}

/// Formats the current UTC wall-clock time as an RFC3339 string.
#[must_use]
pub fn utc_now_rfc3339() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_owned())
}

/// Produces `(action_kind, redacted_action_summary)` from a normalized [`ToolAction`].
#[must_use]
pub fn summarize_action_redacted(action: &ToolAction) -> (String, String) {
    let (kind, raw_summary) = match action {
        ToolAction::FileRead { raw_path, .. } => ("file_read", format!("read {raw_path}")),
        ToolAction::FileWrite {
            raw_path, op_kind, ..
        } => ("file_write", format!("write({op_kind:?}) {raw_path}")),
        ToolAction::ShellExec { raw_command, .. } => ("shell_exec", raw_command.clone()),
        ToolAction::NetworkFetch { method, url, .. } => {
            ("network_fetch", format!("{method} {url}"))
        }
        ToolAction::McpCall {
            server_name,
            tool_name,
            args_json,
            ..
        } => (
            "mcp_call",
            format!("{server_name}/{tool_name} {}", args_json),
        ),
        ToolAction::GenericTool {
            tool_name,
            args_json,
        } => ("generic_tool", format!("{tool_name} {}", args_json)),
    };
    (kind.to_owned(), redact_secrets(&raw_summary))
}

/// Sink accepting structured [`PermissionAuditEvent`] records (JSONL, in-memory ring buffer, OTel/SIEM).
pub trait AuditSink: Send + Sync {
    /// Records one redacted [`PermissionAuditEvent`]. Implementations must be non-blocking.
    fn record(&self, event: PermissionAuditEvent);
}

/// Thread-safe bounded ring-buffer [`AuditSink`] suitable for tests and live `/permissions`
/// recent-decision inspection.
#[derive(Debug)]
pub struct InMemoryAuditSink {
    capacity: usize,
    events: Mutex<VecDeque<PermissionAuditEvent>>,
}

impl InMemoryAuditSink {
    /// Creates an [`InMemoryAuditSink`] retaining at most `capacity` most recent events (minimum 1).
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            events: Mutex::new(VecDeque::with_capacity(cap.min(256))),
        }
    }

    /// Creates an [`InMemoryAuditSink`] with [`DEFAULT_IN_MEMORY_AUDIT_CAPACITY`].
    #[must_use]
    pub fn with_default_capacity() -> Self {
        Self::new(DEFAULT_IN_MEMORY_AUDIT_CAPACITY)
    }

    /// Returns a cloned snapshot of all recorded events in chronological order (oldest first).
    #[must_use]
    pub fn events(&self) -> Vec<PermissionAuditEvent> {
        let guard = self.events.lock().unwrap_or_else(|e| e.into_inner());
        guard.iter().cloned().collect()
    }

    /// Returns the number of currently retained events.
    #[must_use]
    pub fn len(&self) -> usize {
        let guard = self.events.lock().unwrap_or_else(|e| e.into_inner());
        guard.len()
    }

    /// Returns `true` when no events have been recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Removes all retained events from memory.
    pub fn clear(&self) {
        let mut guard = self.events.lock().unwrap_or_else(|e| e.into_inner());
        guard.clear();
    }
}

impl Default for InMemoryAuditSink {
    fn default() -> Self {
        Self::with_default_capacity()
    }
}

impl AuditSink for InMemoryAuditSink {
    fn record(&self, event: PermissionAuditEvent) {
        let sanitized = event.redacted();
        let mut guard = self.events.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() >= self.capacity {
            guard.pop_front();
        }
        guard.push_back(sanitized);
    }
}

/// Multi-sink dispatcher forwarding each [`PermissionAuditEvent`] to every registered [`AuditSink`].
#[derive(Default)]
pub struct FanoutAuditSink {
    sinks: Vec<Arc<dyn AuditSink>>,
}

impl fmt::Debug for FanoutAuditSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FanoutAuditSink")
            .field("sink_count", &self.sinks.len())
            .finish()
    }
}

impl FanoutAuditSink {
    /// Creates a [`FanoutAuditSink`] from a list of downstream sinks.
    #[must_use]
    pub fn new(sinks: Vec<Arc<dyn AuditSink>>) -> Self {
        Self { sinks }
    }

    /// Appends another downstream [`AuditSink`].
    pub fn push(&mut self, sink: Arc<dyn AuditSink>) {
        self.sinks.push(sink);
    }
}

impl AuditSink for FanoutAuditSink {
    fn record(&self, event: PermissionAuditEvent) {
        let sanitized = event.redacted();
        for sink in &self.sinks {
            sink.record(sanitized.clone());
        }
    }
}

enum AuditTarget {
    SingleFile(PathBuf),
    DailyDirectory { dir: PathBuf, prefix: String },
}

impl AuditTarget {
    fn resolve_path(&self) -> PathBuf {
        match self {
            Self::SingleFile(path) => path.clone(),
            Self::DailyDirectory { dir, prefix } => {
                let now = OffsetDateTime::now_utc();
                let date = format!(
                    "{:04}-{:02}-{:02}",
                    now.year(),
                    u8::from(now.month()),
                    now.day()
                );
                dir.join(format!("{prefix}-{date}.jsonl"))
            }
        }
    }
}

enum WriterCommand {
    Record(Box<PermissionAuditEvent>),
    Flush(oneshot::Sender<Result<(), AuditError>>),
}

/// Asynchronous, non-blocking JSONL audit logger writing one secret-redacted JSON object per line
/// on a dedicated background Tokio task.
#[derive(Debug, Clone)]
pub struct JsonlAuditLogger {
    tx: mpsc::Sender<WriterCommand>,
    target_path: PathBuf,
}

impl JsonlAuditLogger {
    /// Spawns a background JSONL audit logger appending to `path` (creating parent directories
    /// on first write).
    ///
    /// Must be called inside a Tokio runtime context.
    #[must_use]
    pub fn open_file(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let target_path = path.clone();
        Self::spawn(AuditTarget::SingleFile(path), target_path)
    }

    /// Spawns a background daily-rotated JSONL audit logger writing `<dir>/<prefix>-YYYY-MM-DD.jsonl`.
    ///
    /// Must be called inside a Tokio runtime context.
    #[must_use]
    pub fn open_daily(dir: impl Into<PathBuf>, prefix: impl Into<String>) -> Self {
        let dir = dir.into();
        let prefix = prefix.into();
        let target = AuditTarget::DailyDirectory { dir, prefix };
        let preview_path = target.resolve_path();
        Self::spawn(target, preview_path)
    }

    fn spawn(target: AuditTarget, target_path: PathBuf) -> Self {
        let (tx, mut rx) = mpsc::channel::<WriterCommand>(DEFAULT_JSONL_CHANNEL_CAPACITY);
        tokio::spawn(async move {
            let mut last_error: Option<String> = None;
            while let Some(cmd) = rx.recv().await {
                match cmd {
                    WriterCommand::Record(event) => {
                        if let Err(err) = write_event_line(&target, &event).await {
                            tracing::warn!(error = %err, "failed to write permission audit event");
                            last_error = Some(err.to_string());
                        }
                    }
                    WriterCommand::Flush(reply) => {
                        let res = match last_error.take() {
                            None => Ok(()),
                            Some(msg) => Err(AuditError::Io {
                                path: target.resolve_path(),
                                source: std::io::Error::other(msg),
                            }),
                        };
                        let _ = reply.send(res);
                    }
                }
            }
        });
        Self { tx, target_path }
    }

    /// Returns the configured file path (or today's rotated path for daily mode).
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.target_path
    }

    /// Asynchronously enqueues one redacted [`PermissionAuditEvent`] onto the writer channel.
    pub async fn record_async(&self, event: PermissionAuditEvent) -> Result<(), AuditError> {
        self.tx
            .send(WriterCommand::Record(Box::new(event.redacted())))
            .await
            .map_err(|_| AuditError::ChannelClosed)
    }

    /// Waits until all previously submitted audit events have been written and flushed to disk.
    pub async fn flush(&self) -> Result<(), AuditError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(WriterCommand::Flush(reply_tx))
            .await
            .map_err(|_| AuditError::ChannelClosed)?;
        reply_rx.await.map_err(|_| AuditError::ChannelClosed)?
    }
}

impl AuditSink for JsonlAuditLogger {
    fn record(&self, event: PermissionAuditEvent) {
        let sanitized = event.redacted();
        if let Err(err) = self.tx.try_send(WriterCommand::Record(Box::new(sanitized))) {
            tracing::warn!(error = %err, "dropped permission audit event (writer channel full or closed)");
        }
    }
}

async fn write_event_line(
    target: &AuditTarget,
    event: &PermissionAuditEvent,
) -> Result<(), AuditError> {
    let path = target.resolve_path();
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|source| AuditError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
    }

    let mut line = serde_json::to_string(event)?;
    line.push('\n');

    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .await
        .map_err(|source| AuditError::Io {
            path: path.clone(),
            source,
        })?;
    file.write_all(line.as_bytes())
        .await
        .map_err(|source| AuditError::Io {
            path: path.clone(),
            source,
        })?;
    file.flush()
        .await
        .map_err(|source| AuditError::Io { path, source })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn jsonl_logger_writes_redacted_lines_and_flushes_cleanly() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("audit.jsonl");
        let logger = JsonlAuditLogger::open_file(&path);

        logger.record(PermissionAuditEvent {
            timestamp: utc_now_rfc3339(),
            session_id: "ses_1".into(),
            agent_id: "main".into(),
            tool_call_id: "call_1".into(),
            action_kind: "shell_exec".into(),
            action_summary: "curl -H 'Authorization: Bearer eyJsecretToken999' https://example.com"
                .into(),
            permission_mode: PermissionMode::Default,
            sandbox_mode: SandboxMode::default(),
            final_decision: PolicyDecision::Deny,
            decision_source: DecisionSource::PolicyRule,
            matched_rule: None,
            classifier_verdict: None,
            latency_ms: 3,
        });
        logger.flush().await.unwrap();

        let content = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 1);
        assert!(!content.contains("eyJsecretToken999"));
        assert!(content.contains("[REDACTED]"));
        let decoded: PermissionAuditEvent = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(decoded.tool_call_id, "call_1");
    }
}
