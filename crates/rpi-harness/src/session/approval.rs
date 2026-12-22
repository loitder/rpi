//! Owner-only approval state. Durable facts and runtime waiters are separate.
use super::owner::Session;
use crate::{
    ApprovalChannel, ApprovalMode, ApprovalOptions, SessionError,
    permissions::{self, Registry, Resource},
};
use rpi_agent::{RegisteredTool, ToolCallDecision};
use rpi_ai::ToolCall;
use rpi_policy::{
    ApprovalOption, CompiledRule, ConfigTier, PersistScope, PolicyDecision, PolicySnapshot,
    RiskLevel, RuleDraft, SessionRuleStore, SuggestedApproval, WorkspaceTrust,
    inspect_policy_snapshot, redact_secrets, rule_config_from_draft,
};
use rpi_protocol::{
    ApprovalDecision, ApprovalId, ApprovalKind, ApprovalReply, ApprovalRequest, ApprovalScope,
    ApprovalStatus, EffectiveRule, ItemId, PermissionEffect, PolicyTier, RepoPolicySummary, RunId,
    Sequence, ServerEventPayload, SessionGrant, SessionPermissionsView, Timestamp, ToolOrigin,
};
use rpi_session::{
    LogEvent, PermissionDecidedEvent, RecordedToolCall, StoreError, fresh_approval_id,
};
use std::collections::BTreeMap;
use tokio::time::Instant;

type CallKey = (RunId, ItemId, String);

pub(super) struct PendingApproval {
    pub entry_id: ItemId,
    pub request: ApprovalRequest,
    registration: RegisteredTool,
    resource: Resource,
    suggested: SuggestedApproval,
    reply: crate::execution::Reply<ToolCallDecision>,
    deadline: Option<Instant>,
}

#[derive(Clone)]
struct Grant {
    id: String,
    tool_name: String,
    registration: RegisteredTool,
    scope: ApprovalScope,
    created_at: Timestamp,
    session_rule_id: Option<String>,
}

struct Permit {
    registration: RegisteredTool,
    call: ToolCall,
    resource: Resource,
    authorization_seq: Sequence,
}

pub(super) struct Approvals {
    pub options: ApprovalOptions,
    pub registry: Registry,
    pub policy_snapshot: PolicySnapshot,
    pub session_rules: SessionRuleStore,
    pub pending: BTreeMap<ApprovalId, PendingApproval>,
    grants: Vec<Grant>,
    next_grant_seq: u64,
    permits: BTreeMap<CallKey, Permit>,
    resolved: BTreeMap<ApprovalId, (ApprovalDecision, ApprovalRequest)>,
}

impl Approvals {
    pub fn new(
        options: ApprovalOptions,
        registry: Registry,
        policy_snapshot: PolicySnapshot,
        session_id: &str,
    ) -> Self {
        Self {
            options,
            registry,
            policy_snapshot,
            session_rules: SessionRuleStore::new(session_id),
            pending: BTreeMap::new(),
            grants: Vec::new(),
            next_grant_seq: 1,
            permits: BTreeMap::new(),
            resolved: BTreeMap::new(),
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.pending.values().filter_map(|p| p.deadline).min()
    }

    fn insert_grant(
        &mut self,
        tool_name: String,
        registration: RegisteredTool,
        scope: ApprovalScope,
        session_rule_id: Option<String>,
    ) -> String {
        let id = format!("grt_{}", self.next_grant_seq);
        self.next_grant_seq = self.next_grant_seq.saturating_add(1);
        self.grants.push(Grant {
            id: id.clone(),
            tool_name,
            registration,
            scope,
            created_at: Timestamp::now_utc(),
            session_rule_id,
        });
        id
    }
}

fn summarize_grant(grant: &Grant) -> String {
    let scope_desc = match &grant.scope {
        ApprovalScope::Path { path } => format!("path={path}"),
        ApprovalScope::Command { command } => format!("command=\"{}\"", redact_secrets(command)),
        ApprovalScope::CommandPrefix { prefix } => format!("cmd_prefix=\"{}\"", prefix.join(" ")),
        ApprovalScope::Directory { path } => format!("dir={path}"),
        ApprovalScope::Arguments { .. } => "exact_args".to_owned(),
        _ => "custom_scope".to_owned(),
    };
    format!("tool={} ({scope_desc})", grant.tool_name)
}

fn to_effect_dto(decision: PolicyDecision) -> PermissionEffect {
    match decision {
        PolicyDecision::Allow => PermissionEffect::Allow,
        PolicyDecision::Ask => PermissionEffect::Ask,
        PolicyDecision::Deny => PermissionEffect::Deny,
    }
}

fn to_policy_tier(tier: ConfigTier) -> PolicyTier {
    match tier {
        ConfigTier::RuntimeCli => PolicyTier::RuntimeCli,
        ConfigTier::SessionMemory => PolicyTier::SessionMemory,
        ConfigTier::WorkspaceLocal => PolicyTier::ProjectLocal,
        ConfigTier::ProjectShared => PolicyTier::ProjectShared,
        ConfigTier::UserGlobal => PolicyTier::UserGlobal,
    }
}

pub(super) fn to_protocol_sandbox_mode(
    mode: &rpi_policy::SandboxMode,
) -> rpi_protocol::SandboxMode {
    match mode {
        rpi_policy::SandboxMode::ReadOnly => rpi_protocol::SandboxMode::ReadOnly,
        rpi_policy::SandboxMode::WorkspaceWrite(_) => rpi_protocol::SandboxMode::WorkspaceWrite,
        rpi_policy::SandboxMode::Unrestricted => rpi_protocol::SandboxMode::Unrestricted,
    }
}

fn to_protocol_workspace_trust(trust: WorkspaceTrust) -> rpi_protocol::WorkspaceTrust {
    match trust {
        WorkspaceTrust::Trusted => rpi_protocol::WorkspaceTrust::Trusted,
        WorkspaceTrust::Untrusted => rpi_protocol::WorkspaceTrust::Untrusted,
    }
}

fn blocked(reason: String) -> ToolCallDecision {
    ToolCallDecision::Block {
        reason,
        terminate: false,
    }
}

fn to_risk_level_dto(level: RiskLevel) -> rpi_protocol::RiskLevel {
    match level {
        RiskLevel::Low => rpi_protocol::RiskLevel::Low,
        RiskLevel::Medium => rpi_protocol::RiskLevel::Medium,
        RiskLevel::High => rpi_protocol::RiskLevel::High,
        RiskLevel::Critical => rpi_protocol::RiskLevel::Critical,
    }
}

fn approval_kind(tool_name: &str, origin: &ToolOrigin) -> ApprovalKind {
    match origin {
        ToolOrigin::Builtin => match tool_name {
            "bash" => ApprovalKind::CommandExecution,
            "edit" | "write" => ApprovalKind::FileChange,
            "read" | "grep" | "find" | "ls" => ApprovalKind::FileRead,
            _ => ApprovalKind::ToolExecution,
        },
        ToolOrigin::Mcp { .. } => ApprovalKind::McpTool,
        ToolOrigin::Extension { .. } | ToolOrigin::Dynamic => ApprovalKind::ToolExecution,
        _ => ApprovalKind::ToolExecution,
    }
}

impl Session {
    pub(super) fn effective_sandbox_status(
        &self,
    ) -> (rpi_policy::SandboxMode, bool, Option<String>) {
        let sandbox_mode = crate::permissions::effective_sandbox_mode(
            self.settings.permissions.mode,
            &self.approvals.policy_snapshot,
        );
        if sandbox_mode == rpi_policy::SandboxMode::Unrestricted {
            return (rpi_policy::SandboxMode::Unrestricted, false, None);
        }
        let runtime = self
            .settings
            .sandbox_runtime
            .clone()
            .unwrap_or_else(rpi_policy::default_sandbox_runtime);
        let availability = runtime.probe_capabilities();
        let active = availability.is_enforced_with_network_isolation();
        let unavailable_reason = match availability {
            rpi_policy::SandboxAvailability::Full { .. } => None,
            rpi_policy::SandboxAvailability::FilesystemOnly { reason, .. }
            | rpi_policy::SandboxAvailability::Unavailable { reason } => Some(reason),
        };
        (sandbox_mode, active, unavailable_reason)
    }

    fn rebuild_tools_for_sandbox(
        &mut self,
        sandbox_mode: &rpi_policy::SandboxMode,
    ) -> Result<(), SessionError> {
        let (tools, declarations, registry) = crate::extensions::assemble_workspace_tools(
            &self.settings,
            sandbox_mode,
            &self.artifacts,
        );
        let context = self
            .environment
            .context
            .clone()
            .with_tools(tools)
            .map_err(|err| SessionError::Invalid(err.to_string()))?;
        self.approvals.registry = registry;
        self.frozen_env.tools = declarations;
        self.environment.context = context;
        Ok(())
    }

    pub(super) fn set_workspace_trust(
        &mut self,
        trust: WorkspaceTrust,
        known: bool,
        policy_snapshot: PolicySnapshot,
        repo_policy_summary: Option<RepoPolicySummary>,
    ) -> Result<(), SessionError> {
        self.check()?;
        let previous_sandbox = crate::permissions::effective_sandbox_mode(
            self.settings.permissions.mode,
            &self.approvals.policy_snapshot,
        );
        self.settings.workspace_trust = trust;
        self.settings.workspace_trust_known = known;
        self.settings.policy_snapshot = Some(policy_snapshot);
        self.settings.repo_policy_summary = repo_policy_summary;
        self.approvals.policy_snapshot = super::owner::load_policy_snapshot(&self.settings)?;
        let next_sandbox = crate::permissions::effective_sandbox_mode(
            self.settings.permissions.mode,
            &self.approvals.policy_snapshot,
        );
        if next_sandbox != previous_sandbox && !self.is_busy() {
            self.rebuild_tools_for_sandbox(&next_sandbox)?;
        }
        Ok(())
    }

    pub(super) fn set_permission_mode(
        &mut self,
        mode: ApprovalMode,
    ) -> Result<ApprovalMode, SessionError> {
        self.check()?;
        if mode.is_full_access() && !self.settings.allow_full_access {
            return Err(SessionError::Invalid(
                "full_access mode is disallowed by server policy ceiling".into(),
            ));
        }
        let previous = self.settings.permissions.mode;
        if previous == mode {
            return Ok(mode);
        }
        let previous_sandbox =
            crate::permissions::effective_sandbox_mode(previous, &self.approvals.policy_snapshot);
        let next_sandbox =
            crate::permissions::effective_sandbox_mode(mode, &self.approvals.policy_snapshot);
        if self.is_busy() && previous_sandbox != next_sandbox {
            return Err(self.busy_error());
        }
        self.settings.permissions.mode = mode;
        if previous_sandbox != next_sandbox
            && let Err(err) = self.rebuild_tools_for_sandbox(&next_sandbox)
        {
            self.settings.permissions.mode = previous;
            return Err(err);
        }
        Ok(mode)
    }

    pub(super) fn permissions_view(&self) -> Result<SessionPermissionsView, SessionError> {
        self.check()?;
        let (sandbox_mode, sandbox_active, sandbox_unavailable_reason) =
            self.effective_sandbox_status();
        let diag = inspect_policy_snapshot(
            &self.approvals.policy_snapshot,
            self.settings.permissions.mode.to_policy_mode(),
            sandbox_mode.clone(),
            self.approvals.session_rules.list(),
        );

        let effective_rules: Vec<EffectiveRule> = diag
            .effective_rules
            .into_iter()
            .map(|r| EffectiveRule {
                tier: to_policy_tier(r.tier),
                id: r.rule_id,
                effect: to_effect_dto(r.effect),
                priority: r.priority,
                summary: r.summary,
                shadowed_by: r.shadowed_by.map(|s| format!("{}:{}", s.tier, s.rule_id)),
            })
            .collect();

        let shadowed_warnings: Vec<String> = diag
            .shadowed_warnings
            .into_iter()
            .map(|w| w.reason)
            .collect();

        let mut session_grants: Vec<SessionGrant> = self
            .approvals
            .grants
            .iter()
            .map(|g| SessionGrant {
                id: g.id.clone(),
                summary: summarize_grant(g),
                scope: g.scope.clone(),
                created_at: Some(g.created_at.clone()),
            })
            .collect();

        // Also surface any standalone session rules not already linked to a Grant.
        for entry in self.approvals.session_rules.list() {
            let linked = self
                .approvals
                .grants
                .iter()
                .any(|g| g.session_rule_id.as_deref() == Some(entry.id.as_str()));
            if !linked {
                let scope = if let Some(prefix) = entry.draft.command_prefix.first() {
                    ApprovalScope::CommandPrefix {
                        prefix: prefix.clone(),
                    }
                } else if let Some(path) = entry.draft.path_glob.first() {
                    ApprovalScope::Directory { path: path.clone() }
                } else {
                    ApprovalScope::Arguments {
                        arguments: serde_json::Map::new(),
                    }
                };
                session_grants.push(SessionGrant {
                    id: entry.id.clone(),
                    summary: rpi_policy::summarize_compiled_rule(&entry.compiled),
                    scope,
                    created_at: Some(Timestamp::from_unix_millis(
                        (entry.created_at.unix_timestamp_nanos() / 1_000_000).max(0) as u128,
                    )),
                });
            }
        }

        let workspace_trust =
            to_protocol_workspace_trust(self.approvals.policy_snapshot.workspace_trust);
        let ignored_untrusted_count = diag.ignored_untrusted.len();
        let repo_policy_summary = self.settings.repo_policy_summary.clone();

        Ok(SessionPermissionsView {
            session_id: self.state().session_id().clone(),
            live: true,
            mode: self.settings.permissions.mode.to_dto(),
            sandbox_mode: to_protocol_sandbox_mode(&sandbox_mode),
            sandbox_active,
            sandbox_unavailable_reason,
            allow_full_access: self.settings.allow_full_access,
            workspace_trust,
            workspace_trust_known: self.settings.workspace_trust_known,
            ignored_untrusted_count,
            repo_policy_summary,
            effective_rules,
            shadowed_warnings,
            session_grants,
        })
    }

    pub(super) fn revoke_grant(&mut self, grant_id: &str) -> Result<bool, SessionError> {
        self.check()?;
        let mut removed = false;
        let mut linked_rule_ids = Vec::new();
        self.approvals.grants.retain(|grant| {
            if grant.id == grant_id {
                removed = true;
                if let Some(rule_id) = &grant.session_rule_id {
                    linked_rule_ids.push(rule_id.clone());
                }
                false
            } else {
                true
            }
        });
        for rule_id in linked_rule_ids {
            self.approvals.session_rules.revoke(&rule_id);
        }
        if self.approvals.session_rules.revoke(grant_id) {
            removed = true;
        }
        Ok(removed)
    }

    pub(super) fn clear_grants(&mut self) -> Result<usize, SessionError> {
        self.check()?;
        let grant_count = self.approvals.grants.len();
        let unlinked_rules = self
            .approvals
            .session_rules
            .list()
            .iter()
            .filter(|entry| {
                !self
                    .approvals
                    .grants
                    .iter()
                    .any(|g| g.session_rule_id.as_deref() == Some(entry.id.as_str()))
            })
            .count();
        self.approvals.grants.clear();
        self.approvals.session_rules.clear();
        Ok(grant_count + unlinked_rules)
    }

    pub(super) async fn authorize(
        &mut self,
        run_id: RunId,
        call: ToolCall,
        registration: RegisteredTool,
        reply: crate::execution::Reply<ToolCallDecision>,
    ) {
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.id == run_id && active.cancellation.is_cancelled())
        {
            let _ = reply.send(Ok(blocked("run cancelled before authorization".into())));
            return;
        }
        let result = self
            .prepare_authorization(&run_id, &call, &registration)
            .await;
        match result {
            Ok((entry_id, request, resource, suggested, PolicyDecision::Ask)) => {
                let id = request.id.clone();
                let deadline = self
                    .approvals
                    .options
                    .timeout
                    .map(|timeout| Instant::now() + timeout);
                let result = self
                    .commit(LogEvent::ApprovalRequested {
                        node_id: entry_id.clone(),
                        request: request.clone(),
                    })
                    .await;
                match result {
                    Ok(_) => {
                        self.approvals.pending.insert(
                            id,
                            PendingApproval {
                                entry_id,
                                request: request.clone(),
                                registration,
                                resource,
                                suggested,
                                reply,
                                deadline,
                            },
                        );
                        self.publish();
                        if let Some(run_snap) = self.state().run_snapshot(&run_id, false) {
                            self.emit(ServerEventPayload::RunRequiresAction {
                                run: Box::new(run_snap),
                            });
                        }
                        self.emit(ServerEventPayload::ApprovalRequested {
                            approval: Box::new(request),
                        });
                        self.emit_session_updated();
                    }
                    Err(error) => {
                        let _ = reply.send(Err(error));
                    }
                }
            }
            Ok((entry_id, request, resource, _suggested, effect)) => {
                let allowed = effect == PolicyDecision::Allow;
                let result = self
                    .decide(
                        &entry_id,
                        &request,
                        None,
                        if allowed {
                            ApprovalStatus::Allowed
                        } else {
                            ApprovalStatus::Denied
                        },
                        request.reason.clone(),
                        None,
                    )
                    .await;
                let decision = result.map(|seq| {
                    if allowed {
                        self.approvals.permits.insert(
                            (run_id, entry_id, call.id.clone()),
                            Permit {
                                registration,
                                call,
                                resource,
                                authorization_seq: seq,
                            },
                        );
                        ToolCallDecision::Allow
                    } else {
                        blocked(request.reason)
                    }
                });
                let _ = reply.send(decision);
            }
            Err(error) => {
                let _ = reply.send(Err(error));
            }
        }
    }

    async fn prepare_authorization(
        &mut self,
        run_id: &RunId,
        call: &ToolCall,
        registration: &RegisteredTool,
    ) -> Result<
        (
            ItemId,
            ApprovalRequest,
            Resource,
            SuggestedApproval,
            PolicyDecision,
        ),
        SessionError,
    > {
        self.check_run(run_id)?;
        if self
            .active
            .as_ref()
            .is_none_or(|active| active.cancellation.is_cancelled())
        {
            return Err(SessionError::Invalid(
                "run cancelled before authorization".into(),
            ));
        }
        let recorded = RecordedToolCall {
            id: call.id.clone(),
            name: call.name.clone(),
            arguments: serde_json::Value::Object(call.arguments.clone()),
        };
        let entry_id = self.state().declared_call(run_id, &recorded)?;
        let item_id = self
            .state()
            .tool_item_id(&entry_id, &call.id)
            .unwrap_or_else(|| entry_id.clone());
        let step_index = self.state().current_step_index(run_id).unwrap_or(1);
        if !self.environment.context.tools().iter().any(|tool| {
            tool.same_registration(registration) && tool.declaration().name == call.name
        }) {
            return Err(SessionError::Invalid(
                "tool registration changed before authorization".into(),
            ));
        }
        let origin = self.approvals.registry.origin(registration);
        let mcp_annotations = self.approvals.registry.mcp_annotations(registration);
        let resource = Resource::resolve(&self.settings.cwd, call, &origin).await;
        let session_rules = self.approvals.session_rules.compiled_rules();
        let (sandbox_mode, sandbox_active, _) = self.effective_sandbox_status();
        let mut evaluation = permissions::evaluate(
            &self.settings.permissions,
            &self.approvals.policy_snapshot,
            &session_rules,
            &sandbox_mode,
            sandbox_active,
            &call.name,
            &origin,
            mcp_annotations,
            &call.arguments,
            &resource,
            &self.settings.cwd,
        )
        .await;

        if evaluation.rule_id.is_none()
            && resource.resolved
            && self.approvals.grants.iter().any(|grant| {
                grant.registration.same_registration(registration) && grant.scope == resource.scope
            })
        {
            evaluation.effect = PolicyDecision::Allow;
            evaluation.reason = "matching live session grant".into();
        }
        if evaluation.effect == PolicyDecision::Allow
            && !resource.resolved
            && !self.settings.permissions.mode.is_full_access()
        {
            evaluation.effect = PolicyDecision::Ask;
            evaluation.reason =
                "target cannot be resolved reliably; explicit approval required".into();
        }

        // Headless fail-closed: when no approval channel is attached, unresolved Ask becomes Deny.
        if evaluation.effect == PolicyDecision::Ask
            && self.approvals.options.channel == ApprovalChannel::Disabled
        {
            evaluation.effect = PolicyDecision::Deny;
            evaluation.reason =
                "approval required but no approval channel is enabled (headless mode)".into();
        }

        // Prefer a clean CommandPrefix / Directory scope when RuleSuggester produced one.
        let suggested_session_scope = evaluation.suggested.suggested_rule.as_ref().and_then(|r| {
            if let Some(prefix) = r.command_prefix.first() {
                Some(ApprovalScope::CommandPrefix {
                    prefix: prefix.clone(),
                })
            } else {
                r.path_glob
                    .first()
                    .map(|glob| ApprovalScope::Directory { path: glob.clone() })
            }
        });
        let session_scope = (!evaluation.mandatory && resource.resolved)
            .then(|| suggested_session_scope.unwrap_or_else(|| resource.scope.clone()));
        let can_allow_always = !evaluation.mandatory
            && resource.resolved
            && evaluation
                .suggested
                .allowed_options
                .iter()
                .any(|o| matches!(o, ApprovalOption::AllowAlways { .. }));
        let can_deny_always = evaluation
            .suggested
            .allowed_options
            .iter()
            .any(|o| matches!(o, ApprovalOption::DenyAlways { .. }));

        let mut allowed_decisions = vec![ApprovalDecision::AllowOnce];
        if session_scope.is_some() {
            allowed_decisions.push(ApprovalDecision::AllowSession);
        }
        if can_allow_always {
            allowed_decisions.push(ApprovalDecision::AllowAlways);
        }
        allowed_decisions.push(ApprovalDecision::Deny);
        if can_deny_always {
            allowed_decisions.push(ApprovalDecision::DenyAlways);
        }
        allowed_decisions.push(ApprovalDecision::CancelRun);

        let created_at = Timestamp::now_utc();
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let expires_at =
            self.approvals.options.timeout.map(|timeout| {
                Timestamp::from_unix_millis(now_ms.saturating_add(timeout.as_millis()))
            });
        let kind = approval_kind(&call.name, &origin);
        let request = ApprovalRequest {
            id: fresh_approval_id(),
            session_id: self.state().session_id().clone(),
            run_id: run_id.clone(),
            step_index,
            item_id,
            call_id: call.id.clone(),
            kind,
            tool_name: call.name.clone(),
            origin,
            arguments: call.arguments.clone(),
            cwd: self.settings.cwd.display().to_string(),
            target_path: resource.target.as_ref().map(|p| p.display().to_string()),
            reason: evaluation.reason,
            rule_id: evaluation.rule_id,
            session_scope,
            allowed_decisions,
            status: ApprovalStatus::Pending,
            created_at,
            expires_at,
            risk_level: Some(to_risk_level_dto(evaluation.risk_level)),
            risk_badges: evaluation.risk_badges,
            agent_label: None,
        };
        Ok((
            entry_id,
            request,
            resource,
            evaluation.suggested,
            evaluation.effect,
        ))
    }

    async fn decide(
        &mut self,
        entry_id: &ItemId,
        request: &ApprovalRequest,
        approval_id: Option<ApprovalId>,
        outcome: ApprovalStatus,
        reason: String,
        scope: Option<ApprovalScope>,
    ) -> Result<Sequence, SessionError> {
        let seq = self
            .commit(LogEvent::PermissionDecided(PermissionDecidedEvent {
                run_id: request.run_id.clone(),
                node_id: entry_id.clone(),
                item_id: request.item_id.clone(),
                call_id: request.call_id.clone(),
                approval_id: approval_id.clone(),
                outcome,
                reason,
                origin: request.origin.clone(),
                rule_id: request.rule_id.clone(),
                scope,
            }))
            .await?;
        if let Some(id) = approval_id {
            let mut resolved = request.clone();
            resolved.status = outcome;
            self.emit(ServerEventPayload::ApprovalResolved {
                approval: Box::new(resolved),
            });
            let _ = id;
        }
        Ok(seq)
    }

    pub(super) async fn respond_approval(
        &mut self,
        approval_id: ApprovalId,
        reply: ApprovalReply,
    ) -> Result<ApprovalRequest, SessionError> {
        if let Some((previous_decision, resolved_request)) =
            self.approvals.resolved.get(&approval_id)
        {
            return if *previous_decision == reply.decision {
                Ok(resolved_request.clone())
            } else {
                Err(SessionError::Store(StoreError::ApprovalConflict(
                    approval_id,
                )))
            };
        }
        let pending =
            self.approvals.pending.get(&approval_id).ok_or_else(|| {
                SessionError::Store(StoreError::UnknownApproval(approval_id.clone()))
            })?;
        if pending
            .deadline
            .is_some_and(|deadline| deadline <= Instant::now())
        {
            self.expire_approvals().await;
            return Err(SessionError::Store(StoreError::UnknownApproval(
                approval_id,
            )));
        }
        self.check_run(&pending.request.run_id)?;
        if self
            .active
            .as_ref()
            .is_none_or(|active| active.cancellation.is_cancelled())
        {
            return Err(SessionError::Store(StoreError::UnknownApproval(
                approval_id,
            )));
        }
        if !pending.request.allowed_decisions.contains(&reply.decision) {
            return Err(SessionError::InvalidApprovalDecision(format!(
                "decision `{:?}` is not allowed for approval `{approval_id}`",
                reply.decision
            )));
        }
        let pending = self
            .approvals
            .pending
            .remove(&approval_id)
            .expect("checked pending request");
        let outcome = match reply.decision {
            ApprovalDecision::AllowOnce
            | ApprovalDecision::AllowSession
            | ApprovalDecision::AllowAlways => ApprovalStatus::Allowed,
            ApprovalDecision::Deny | ApprovalDecision::DenyAlways => ApprovalStatus::Denied,
            ApprovalDecision::CancelRun => ApprovalStatus::Cancelled,
        };
        if outcome == ApprovalStatus::Cancelled
            && let Some(active) = &self.active
        {
            active.cancellation.cancel();
        }
        let reason = match (reply.decision, reply.reason.as_deref()) {
            (ApprovalDecision::Deny | ApprovalDecision::DenyAlways, Some(feedback))
                if !feedback.trim().is_empty() =>
            {
                format!("User rejected tool call: {}", feedback.trim())
            }
            (_, Some(text)) if !text.trim().is_empty() => text.to_owned(),
            _ => format!("client decision: {:?}", reply.decision),
        };
        let scope = matches!(
            reply.decision,
            ApprovalDecision::AllowSession | ApprovalDecision::AllowAlways
        )
        .then(|| pending.request.session_scope.clone())
        .flatten();
        let committed = self
            .decide(
                &pending.entry_id,
                &pending.request,
                Some(approval_id.clone()),
                outcome,
                reason.clone(),
                scope.clone(),
            )
            .await;
        match committed {
            Ok(seq) => {
                let mut should_reevaluate_pending = false;
                if outcome == ApprovalStatus::Allowed {
                    if let Some(scope) = scope {
                        let mut session_rule_id = None;
                        if reply.decision == ApprovalDecision::AllowSession
                            && let Some(ApprovalOption::AllowSession { mut rule }) = pending
                                .suggested
                                .allowed_options
                                .iter()
                                .find(|opt| matches!(opt, ApprovalOption::AllowSession { .. }))
                                .cloned()
                        {
                            rule.effect = PolicyDecision::Allow;
                            if let Ok(compiled) = self.approvals.session_rules.add(rule) {
                                session_rule_id = Some(compiled.id);
                            }
                        }
                        self.approvals.insert_grant(
                            pending.request.tool_name.clone(),
                            pending.registration.clone(),
                            scope,
                            session_rule_id,
                        );
                        should_reevaluate_pending = true;
                    }
                    if reply.decision == ApprovalDecision::AllowAlways
                        && let Some(ApprovalOption::AllowAlways { mut rule, scope }) = pending
                            .suggested
                            .allowed_options
                            .iter()
                            .find(|opt| matches!(opt, ApprovalOption::AllowAlways { .. }))
                            .cloned()
                    {
                        rule.effect = PolicyDecision::Allow;
                        self.persist_and_activate_rule(rule, scope)?;
                        should_reevaluate_pending = true;
                    }
                    let call = ToolCall {
                        id: pending.request.call_id.clone(),
                        name: pending.request.tool_name.clone(),
                        arguments: pending.request.arguments.clone(),
                    };
                    self.approvals.permits.insert(
                        (
                            pending.request.run_id.clone(),
                            pending.entry_id.clone(),
                            pending.request.call_id.clone(),
                        ),
                        Permit {
                            registration: pending.registration,
                            call,
                            resource: pending.resource,
                            authorization_seq: seq,
                        },
                    );
                } else if reply.decision == ApprovalDecision::DenyAlways
                    && let Some(ApprovalOption::DenyAlways { mut rule, scope }) = pending
                        .suggested
                        .allowed_options
                        .iter()
                        .find(|opt| matches!(opt, ApprovalOption::DenyAlways { .. }))
                        .cloned()
                {
                    rule.effect = PolicyDecision::Deny;
                    self.persist_and_activate_rule(rule, scope)?;
                    should_reevaluate_pending = true;
                }
                let mut resolved_request = pending.request;
                resolved_request.status = outcome;
                self.approvals
                    .resolved
                    .insert(approval_id, (reply.decision, resolved_request.clone()));
                let _ = pending
                    .reply
                    .send(Ok(if outcome == ApprovalStatus::Allowed {
                        ToolCallDecision::Allow
                    } else {
                        blocked(reason)
                    }));
                if should_reevaluate_pending {
                    self.reevaluate_pending_approvals().await;
                }
                self.publish();
                self.emit_session_updated();
                if outcome == ApprovalStatus::Cancelled {
                    self.clear_approvals(ApprovalStatus::Cancelled).await;
                }
                Ok(resolved_request)
            }
            Err(error) => {
                let message = error.to_string();
                let _ = pending.reply.send(Err(error));
                Err(SessionError::Faulted(message))
            }
        }
    }

    fn persist_and_activate_rule(
        &mut self,
        draft: RuleDraft,
        scope: PersistScope,
    ) -> Result<(), SessionError> {
        let persister = self.settings.rule_persister.as_ref().ok_or_else(|| {
            SessionError::Invalid(
                "persistent approval rules are not configured for this session".into(),
            )
        })?;
        let target_path = persister
            .persist_rule(&self.settings.cwd, scope, &draft)
            .map_err(|err| {
                SessionError::Invalid(format!("failed to persist approval rule: {err}"))
            })?;
        let rule_cfg = rule_config_from_draft(&draft).map_err(|err| {
            SessionError::Invalid(format!("invalid persisted approval rule: {err}"))
        })?;
        let tier = match scope {
            PersistScope::WorkspaceLocal => ConfigTier::WorkspaceLocal,
            PersistScope::UserGlobal => ConfigTier::UserGlobal,
        };
        let compiled = CompiledRule::from_config(
            tier,
            &rule_cfg,
            self.settings.home_dir.as_deref(),
            &target_path,
        )
        .map_err(|err| SessionError::Invalid(format!("failed to compile rule: {err}")))?;
        if let Some(existing) = self
            .approvals
            .policy_snapshot
            .rules
            .iter_mut()
            .find(|r| r.tier == tier && r.id == compiled.id)
        {
            *existing = compiled;
        } else {
            self.approvals.policy_snapshot.rules.push(compiled);
        }
        if draft.effect == PolicyDecision::Allow {
            let _ = self.approvals.session_rules.add(draft);
        }
        Ok(())
    }

    /// Just-in-Time re-evaluation of all remaining pending approvals after a session or persistent
    /// rule has been installed, auto-settling any waiting sibling calls that now evaluate to
    /// `Allow` or `Deny`.
    async fn reevaluate_pending_approvals(&mut self) {
        let candidate_ids: Vec<ApprovalId> = self.approvals.pending.keys().cloned().collect();
        let session_rules = self.approvals.session_rules.compiled_rules();
        let (sandbox_mode, sandbox_active, _) = self.effective_sandbox_status();

        for id in candidate_ids {
            let Some(pending) = self.approvals.pending.get(&id) else {
                continue;
            };
            let mcp_annotations = self
                .approvals
                .registry
                .mcp_annotations(&pending.registration);
            let mut evaluation = permissions::evaluate(
                &self.settings.permissions,
                &self.approvals.policy_snapshot,
                &session_rules,
                &sandbox_mode,
                sandbox_active,
                &pending.request.tool_name,
                &pending.request.origin,
                mcp_annotations,
                &pending.request.arguments,
                &pending.resource,
                &self.settings.cwd,
            )
            .await;

            if evaluation.rule_id.is_none()
                && pending.resource.resolved
                && self.approvals.grants.iter().any(|grant| {
                    grant.registration.same_registration(&pending.registration)
                        && grant.scope == pending.resource.scope
                })
            {
                evaluation.effect = PolicyDecision::Allow;
                evaluation.reason = "auto-approved by matching live session grant".into();
            }

            if evaluation.effect == PolicyDecision::Ask {
                continue;
            }

            let Some(pending) = self.approvals.pending.remove(&id) else {
                continue;
            };
            let allowed = evaluation.effect == PolicyDecision::Allow;
            let outcome = if allowed {
                ApprovalStatus::Allowed
            } else {
                ApprovalStatus::Denied
            };
            let decision_kind = if allowed {
                ApprovalDecision::AllowSession
            } else {
                ApprovalDecision::Deny
            };
            let committed = self
                .decide(
                    &pending.entry_id,
                    &pending.request,
                    Some(id.clone()),
                    outcome,
                    evaluation.reason.clone(),
                    None,
                )
                .await;
            match committed {
                Ok(seq) => {
                    if allowed {
                        let call = ToolCall {
                            id: pending.request.call_id.clone(),
                            name: pending.request.tool_name.clone(),
                            arguments: pending.request.arguments.clone(),
                        };
                        self.approvals.permits.insert(
                            (
                                pending.request.run_id.clone(),
                                pending.entry_id.clone(),
                                pending.request.call_id.clone(),
                            ),
                            Permit {
                                registration: pending.registration,
                                call,
                                resource: pending.resource,
                                authorization_seq: seq,
                            },
                        );
                    }
                    let mut resolved_request = pending.request;
                    resolved_request.status = outcome;
                    self.approvals
                        .resolved
                        .insert(id, (decision_kind, resolved_request));
                    let _ = pending.reply.send(Ok(if allowed {
                        ToolCallDecision::Allow
                    } else {
                        blocked(evaluation.reason)
                    }));
                }
                Err(error) => {
                    let _ = pending.reply.send(Err(error));
                }
            }
        }
    }

    pub(super) async fn expire_approvals(&mut self) {
        let expired: Vec<_> = self
            .approvals
            .pending
            .iter()
            .filter(|(_, pending)| {
                pending
                    .deadline
                    .is_some_and(|deadline| deadline <= Instant::now())
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired {
            self.resolve_without_client(&id, ApprovalStatus::Expired)
                .await;
        }
    }

    async fn resolve_without_client(&mut self, id: &ApprovalId, outcome: ApprovalStatus) {
        if let Some(pending) = self.approvals.pending.remove(id) {
            let reason = format!("approval {outcome:?}; tool was not executed");
            let result = self
                .decide(
                    &pending.entry_id,
                    &pending.request,
                    Some(id.clone()),
                    outcome,
                    reason.clone(),
                    None,
                )
                .await
                .map(|_| blocked(reason));
            let _ = pending.reply.send(result);
            self.publish();
            self.emit_session_updated();
        }
    }

    pub(super) async fn clear_approvals(&mut self, outcome: ApprovalStatus) {
        let ids: Vec<_> = self.approvals.pending.keys().cloned().collect();
        for id in ids {
            self.resolve_without_client(&id, outcome).await;
        }
        self.approvals.permits.clear();
    }

    pub(super) async fn start_authorized_tool(
        &mut self,
        run_id: &RunId,
        call: ToolCall,
    ) -> Result<(), SessionError> {
        let recorded = RecordedToolCall {
            id: call.id.clone(),
            name: call.name.clone(),
            arguments: serde_json::Value::Object(call.arguments.clone()),
        };
        let entry_id = self.state().declared_call(run_id, &recorded)?;
        let key = (run_id.clone(), entry_id, call.id.clone());
        let permit =
            self.approvals.permits.remove(&key).ok_or_else(|| {
                SessionError::Invalid("tool start has no execution permit".into())
            })?;
        if self
            .active
            .as_ref()
            .is_none_or(|active| active.cancellation.is_cancelled())
            || permit.call != call
        {
            return Err(SessionError::Invalid(
                "cancelled or changed tool call".into(),
            ));
        }
        if !self
            .environment
            .context
            .tools()
            .iter()
            .any(|tool| tool.same_registration(&permit.registration))
        {
            return Err(SessionError::Invalid(
                "tool registration changed after approval".into(),
            ));
        }
        let resource = Resource::resolve(
            &self.settings.cwd,
            &call,
            &self.approvals.registry.origin(&permit.registration),
        )
        .await;
        if resource != permit.resource {
            return Err(SessionError::Invalid(
                "tool target changed after approval".into(),
            ));
        }
        self.commit(LogEvent::ToolStarted {
            run_id: run_id.clone(),
            call: recorded,
            authorization_seq: permit.authorization_seq,
        })
        .await
        .map(|_| ())
    }
}
