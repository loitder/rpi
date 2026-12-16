//! Sandbox violation classification and one-shot dynamic escalation (`SandboxExecutor`).

use crate::{
    audit::{AuditSink, DecisionSource, PermissionAuditEvent, redact_secrets, utc_now_rfc3339},
    broker::{
        ApprovalBroker, ApprovalOption, ApprovalUiSummary, BrokerApprovalKind,
        BrokerApprovalRequest,
    },
    error::SandboxError,
    model::{
        DecisionTrace, EvaluationResult, ParseStatus, PermissionMode, PolicyDecision, RiskLevel,
        SandboxMode, ToolAction, WorkspaceTrust,
    },
    sandbox::profile::{
        SandboxCapability, SandboxExecOutput, SandboxProfile, SandboxRuntime, SandboxViolation,
        ShellExecSpec,
    },
};
use std::{fmt, path::PathBuf, sync::Arc, time::Instant};
use tokio::sync::watch;
use uuid::Uuid;

/// Stateless classifier inferring [`SandboxViolation`] from a failed sandboxed command's stderr
/// and exit status.
#[derive(Debug, Clone, Copy, Default)]
pub struct SandboxViolationClassifier;

impl SandboxViolationClassifier {
    /// Inspects `exit_code` and `stderr` under `profile` and returns a structured
    /// [`SandboxViolation`] when an OS sandbox restriction likely caused the failure.
    ///
    /// Returns `None` when `exit_code == 0`, when `profile.mode == SandboxMode::Unrestricted`,
    /// or when the failure looks like an ordinary command error unrelated to sandbox isolation.
    #[must_use]
    pub fn classify(
        exit_code: i32,
        stderr: &str,
        profile: &SandboxProfile,
    ) -> Option<SandboxViolation> {
        if exit_code == 0 || profile.mode == SandboxMode::Unrestricted {
            return None;
        }

        let trimmed = stderr.trim();
        let lower = trimmed.to_ascii_lowercase();
        let raw_evidence = truncate_evidence(trimmed, 512);

        // 1. Network isolation violation detection (only when network is disabled in profile).
        if !profile.allow_network && looks_like_network_block(exit_code, &lower) {
            return Some(SandboxViolation {
                capability: SandboxCapability::NetworkAccess,
                reason: "outbound network access was blocked by the OS sandbox".to_owned(),
                raw_evidence,
            });
        }

        // 2. Filesystem read/write denial detection.
        let is_rofs = lower.contains("read-only file system") || lower.contains("erofs");
        let is_eperm = lower.contains("operation not permitted") || lower.contains("eperm");
        let is_eacces = lower.contains("permission denied") || lower.contains("eacces");

        if is_rofs || is_eperm || is_eacces {
            if let Some(path) = extract_error_path(trimmed) {
                if !is_rofs && looks_like_read_denial(&lower, &path, profile) {
                    return Some(SandboxViolation {
                        capability: SandboxCapability::ExtraReadablePath(path.clone()),
                        reason: format!(
                            "read access to `{}` was blocked by the OS sandbox",
                            path.display()
                        ),
                        raw_evidence,
                    });
                }
                return Some(SandboxViolation {
                    capability: SandboxCapability::ExtraWritablePath(path.clone()),
                    reason: format!(
                        "write access to `{}` was blocked by the OS sandbox",
                        path.display()
                    ),
                    raw_evidence,
                });
            }

            // Fallback when EPERM / EROFS occurred without a specific extractable path.
            if is_eperm || is_rofs {
                return Some(SandboxViolation {
                    capability: SandboxCapability::UnrestrictedExecution,
                    reason: "command failed with an OS sandbox permission restriction".to_owned(),
                    raw_evidence,
                });
            }
        }

        None
    }
}

/// Executes shell commands inside an OS sandbox and orchestrates one-shot dynamic escalation
/// through [`ApprovalBroker`] when the OS sandbox blocks a capability.
pub struct SandboxExecutor {
    runtime: Arc<dyn SandboxRuntime>,
    broker: Arc<ApprovalBroker>,
    base_profile: SandboxProfile,
    audit_sink: Option<Arc<dyn AuditSink>>,
}

impl fmt::Debug for SandboxExecutor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SandboxExecutor")
            .field("base_profile", &self.base_profile)
            .field("has_audit_sink", &self.audit_sink.is_some())
            .finish_non_exhaustive()
    }
}

impl SandboxExecutor {
    /// Creates a new [`SandboxExecutor`] bound to `runtime`, `broker`, and an immutable
    /// `base_profile`.
    #[must_use]
    pub fn new(
        runtime: Arc<dyn SandboxRuntime>,
        broker: Arc<ApprovalBroker>,
        base_profile: SandboxProfile,
    ) -> Self {
        Self {
            runtime,
            broker,
            base_profile,
            audit_sink: None,
        }
    }

    /// Attaches an [`AuditSink`] to emit redacted [`PermissionAuditEvent`] records whenever a
    /// sandbox violation triggers or resolves dynamic escalation.
    #[must_use]
    pub fn with_audit_sink(mut self, sink: Arc<dyn AuditSink>) -> Self {
        self.audit_sink = Some(sink);
        self
    }

    /// Returns a reference to the underlying [`SandboxRuntime`].
    #[must_use]
    pub fn runtime(&self) -> &Arc<dyn SandboxRuntime> {
        &self.runtime
    }

    /// Returns a reference to the immutable base [`SandboxProfile`].
    #[must_use]
    pub const fn base_profile(&self) -> &SandboxProfile {
        &self.base_profile
    }

    /// Executes `cmd` under `self.base_profile`, triggering at most ONE one-shot escalation retry
    /// if a [`SandboxViolation`] occurs and the user approves it via [`ApprovalBroker`].
    ///
    /// # Fail-Closed Invariants
    /// - When `is_background` is `true` OR `mode` is [`PermissionMode::DontAsk`] or
    ///   [`PermissionMode::Plan`], escalation prompts are NEVER triggered; the original violation
    ///   output is returned immediately.
    /// - Approved escalations construct a temporary one-shot profile via
    ///   [`SandboxProfile::with_escalation`] and NEVER mutate `self.base_profile`.
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_with_escalation(
        &self,
        cmd: &ShellExecSpec,
        session_id: &str,
        agent_id: &str,
        mode: PermissionMode,
        is_background: bool,
        cancel: Option<watch::Receiver<bool>>,
    ) -> Result<SandboxExecOutput, SandboxError> {
        self.execute_with_escalation_correlated(
            cmd,
            session_id,
            agent_id,
            &Uuid::new_v4().to_string(),
            mode,
            is_background,
            cancel,
        )
        .await
    }

    /// Correlated variant of [`Self::execute_with_escalation`] attaching an explicit `tool_call_id`
    /// to emitted [`PermissionAuditEvent`] records.
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_with_escalation_correlated(
        &self,
        cmd: &ShellExecSpec,
        session_id: &str,
        agent_id: &str,
        tool_call_id: &str,
        mode: PermissionMode,
        is_background: bool,
        cancel: Option<watch::Receiver<bool>>,
    ) -> Result<SandboxExecOutput, SandboxError> {
        let started = Instant::now();
        let initial = self.runtime.execute(cmd, &self.base_profile).await?;
        let Some(ref violation) = initial.violation else {
            return Ok(initial);
        };

        // Fail-Closed in headless / background / read-only modes: never prompt or block.
        if is_background || matches!(mode, PermissionMode::DontAsk | PermissionMode::Plan) {
            self.emit_escalation_audit(
                session_id,
                agent_id,
                tool_call_id,
                cmd,
                violation,
                mode,
                PolicyDecision::Deny,
                started,
            );
            return Ok(initial);
        }

        let request = build_escalation_request(
            cmd,
            violation,
            session_id,
            agent_id,
            mode,
            &self.base_profile,
        );

        match self
            .broker
            .request_decision(request, mode, self.base_profile.mode.clone(), cancel)
            .await
        {
            Ok(decision) if decision.allowed => {
                self.emit_escalation_audit(
                    session_id,
                    agent_id,
                    tool_call_id,
                    cmd,
                    violation,
                    mode,
                    PolicyDecision::Allow,
                    started,
                );
                // One-shot escalation: never mutates `self.base_profile`.
                let escalated = self.base_profile.with_escalation(&violation.capability);
                self.runtime.execute(cmd, &escalated).await
            }
            Ok(_) => {
                self.emit_escalation_audit(
                    session_id,
                    agent_id,
                    tool_call_id,
                    cmd,
                    violation,
                    mode,
                    PolicyDecision::Deny,
                    started,
                );
                Ok(initial)
            }
            Err(crate::error::BrokerError::Cancelled)
            | Err(crate::error::BrokerError::Transport(
                crate::error::TransportError::Unavailable(_),
            )) => {
                self.emit_escalation_audit(
                    session_id,
                    agent_id,
                    tool_call_id,
                    cmd,
                    violation,
                    mode,
                    PolicyDecision::Deny,
                    started,
                );
                Ok(initial)
            }
            Err(err) => {
                self.emit_escalation_audit(
                    session_id,
                    agent_id,
                    tool_call_id,
                    cmd,
                    violation,
                    mode,
                    PolicyDecision::Deny,
                    started,
                );
                Err(SandboxError::Broker(err))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_escalation_audit(
        &self,
        session_id: &str,
        agent_id: &str,
        tool_call_id: &str,
        cmd: &ShellExecSpec,
        violation: &SandboxViolation,
        mode: PermissionMode,
        final_decision: PolicyDecision,
        started: Instant,
    ) {
        let Some(sink) = &self.audit_sink else {
            return;
        };
        let latency_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        let summary = format!(
            "sandbox_escalation({}) {}",
            violation.capability, cmd.command
        );
        sink.record(PermissionAuditEvent {
            timestamp: utc_now_rfc3339(),
            session_id: session_id.to_owned(),
            agent_id: agent_id.to_owned(),
            tool_call_id: tool_call_id.to_owned(),
            action_kind: "shell_exec".to_owned(),
            action_summary: redact_secrets(&summary),
            permission_mode: mode,
            sandbox_mode: self.base_profile.mode.clone(),
            final_decision,
            decision_source: DecisionSource::SandboxEscalation,
            matched_rule: None,
            classifier_verdict: None,
            latency_ms,
        });
    }
}

fn build_escalation_request(
    cmd: &ShellExecSpec,
    violation: &SandboxViolation,
    session_id: &str,
    agent_id: &str,
    mode: PermissionMode,
    profile: &SandboxProfile,
) -> BrokerApprovalRequest {
    let action = ToolAction::ShellExec {
        raw_command: cmd.command.clone(),
        cwd: cmd.cwd.clone(),
        subcommands: Vec::new(),
        synthetic_writes: Vec::new(),
        parse_status: ParseStatus::Exact,
    };

    let trace = DecisionTrace {
        mode,
        sandbox_mode: profile.mode.clone(),
        workspace_trust: WorkspaceTrust::Untrusted,
        candidates: Vec::new(),
        winner: None,
        ignored_rules: Vec::new(),
        notes: vec![format!(
            "sandbox blocked `{}`: {}",
            violation.capability, violation.reason
        )],
    };

    let evaluation = EvaluationResult {
        decision: PolicyDecision::Ask,
        reason: violation.reason.clone(),
        risk_level: RiskLevel::High,
        matched_rule: None,
        suggested_rule: None,
        auto_eval_required: false,
        sub_results: Vec::new(),
        trace,
    };

    let capability_str = violation.capability.to_string();
    let ui_summary = ApprovalUiSummary {
        title: format!("Sandbox escalation: {capability_str}"),
        command_preview: Some(cmd.command.clone()),
        diff_preview: None,
        risk_level: RiskLevel::High,
        risk_badges: vec!["sandbox_escalation".to_owned(), capability_str.clone()],
        matched_rule: None,
        reason: violation.reason.clone(),
        agent_label: None,
    };

    BrokerApprovalRequest {
        request_id: Uuid::new_v4(),
        session_id: session_id.to_owned(),
        agent_id: agent_id.to_owned(),
        action,
        evaluation,
        kind: BrokerApprovalKind::SandboxEscalation {
            capability: capability_str,
            detail: violation.reason.clone(),
        },
        ui_summary,
        allowed_options: vec![ApprovalOption::AllowOnce, ApprovalOption::DenyOnce],
    }
}

fn looks_like_network_block(exit_code: i32, lower_stderr: &str) -> bool {
    const DIRECT_PATTERNS: &[&str] = &[
        "could not resolve host",
        "network is unreachable",
        "temporary failure in name resolution",
        "couldn't connect",
        "could not connect",
        "failed to connect",
        "nodename nor servname provided",
        "name or service not known",
        "network is down",
        "can't assign requested address",
        "cannot assign requested address",
    ];
    if DIRECT_PATTERNS.iter().any(|p| lower_stderr.contains(p)) {
        return true;
    }

    if lower_stderr.contains("/dev/tcp/")
        && (lower_stderr.contains("operation not permitted")
            || lower_stderr.contains("permission denied")
            || lower_stderr.contains("network")
            || lower_stderr.contains("invalid argument")
            || lower_stderr.contains("unreachable"))
    {
        return true;
    }

    let mentions_net = [
        "socket", "connect", "network", "dns", "tcp", "udp", "curl", "http://", "https://",
    ]
    .iter()
    .any(|kw| lower_stderr.contains(kw));
    let mentions_perm = lower_stderr.contains("operation not permitted")
        || lower_stderr.contains("eperm")
        || lower_stderr.contains("permission denied");
    if mentions_net && mentions_perm {
        return true;
    }

    // curl exit codes 6 (couldn't resolve host) and 7 (failed to connect).
    matches!(exit_code, 6 | 7)
        && (lower_stderr.contains("curl")
            || lower_stderr.contains("resolve")
            || lower_stderr.contains("connect"))
}

fn looks_like_read_denial(
    lower_stderr: &str,
    path: &std::path::Path,
    profile: &SandboxProfile,
) -> bool {
    // Explicit write indicators always win as write denials.
    const WRITE_HINTS: &[&str] = &[
        "touch:",
        "mkdir:",
        "tee:",
        "rm:",
        "mv:",
        "cp:",
        "chmod:",
        "truncate:",
        "cannot create",
        "cannot remove",
        "write error",
        "for writing",
    ];
    if WRITE_HINTS.iter().any(|h| lower_stderr.contains(h)) {
        return false;
    }

    // If the blocked path lies inside `denied_read_paths`, classify as read denial.
    if profile
        .denied_read_paths
        .iter()
        .any(|denied| path.starts_with(denied))
    {
        return true;
    }

    const READ_HINTS: &[&str] = &[
        "cat:",
        "head:",
        "tail:",
        "less:",
        "grep:",
        "ls:",
        "stat:",
        "cannot open",
        "reading",
    ];
    READ_HINTS.iter().any(|h| lower_stderr.contains(h))
}

/// Extracts a best-effort filesystem path from standard Unix/bash error messages such as:
/// - `touch: /outside/pwn: Operation not permitted`
/// - `bash: .git/hooks/pre-commit: Operation not permitted`
/// - `rm: cannot remove '/path/to/file': Read-only file system`
fn extract_error_path(stderr: &str) -> Option<PathBuf> {
    for line in stderr.lines() {
        let lower = line.to_ascii_lowercase();
        if !(lower.contains("operation not permitted")
            || lower.contains("permission denied")
            || lower.contains("read-only file system")
            || lower.contains("eperm")
            || lower.contains("eacces")
            || lower.contains("erofs"))
        {
            continue;
        }

        // Pattern 1: single-quoted or double-quoted path (e.g. `cannot create directory '/foo/bar'`).
        for quote in ['\'', '"'] {
            if let Some(start) = line.find(quote) {
                let rest = &line[start + 1..];
                if let Some(end) = rest.find(quote) {
                    let candidate = rest[..end].trim();
                    if looks_like_path(candidate) {
                        return Some(PathBuf::from(candidate));
                    }
                }
            }
        }

        // Pattern 2: colon-delimited segments (e.g. `bash: /path/to/file: Operation not permitted`).
        let parts: Vec<&str> = line.split(':').map(str::trim).collect();
        if parts.len() >= 3 {
            // Check middle segments from right to left (excluding the final error text).
            for seg in parts[1..parts.len() - 1].iter().rev() {
                if looks_like_path(seg) {
                    return Some(PathBuf::from(*seg));
                }
            }
        }
    }
    None
}

fn looks_like_path(candidate: &str) -> bool {
    if candidate.is_empty() || candidate.len() > 512 {
        return false;
    }
    if candidate.starts_with('/')
        || candidate.starts_with("./")
        || candidate.starts_with("../")
        || candidate.starts_with(".git/")
        || candidate.starts_with("~/")
    {
        return true;
    }
    candidate.contains('/') && !candidate.contains(' ')
}

fn truncate_evidence(input: &str, max_chars: usize) -> String {
    if input.chars().count() <= max_chars {
        input.to_owned()
    } else {
        let mut out: String = input.chars().take(max_chars).collect();
        out.push_str("...");
        out
    }
}
