//! Owner-only approval state. Durable facts and runtime waiters are separate.
use super::{
    identity::{fresh_approval_id, now_utc, timestamp_ms},
    owner::Session,
    record::Fact,
};
use crate::{
    ApprovalChannel, ApprovalMode, ApprovalOptions, PermissionEffect, SessionError,
    permissions::{self, Registry, Resource},
};
use rpi_agent::{RegisteredTool, ToolCallDecision};
use rpi_ai::ToolCall;
use rpi_policy::{
    ApprovalOption, ClassifierInput, CompiledRule, ConfigTier, DecisionSource, GuardianEvaluator,
    GuardianOutcome, HookEvent, HookExecutor, HookPayload, MAX_MODIFY_INPUT_ITERATIONS,
    McpAnnotations, PermissionRequestOutcome, PersistScope, PolicyDecision, PolicySnapshot,
    PreToolUseOutcome, RiskLevel, RuleDraft, SessionRuleStore, SuggestedApproval, WorkspaceTrust,
    inspect_policy_snapshot, persist_rule_for_scope, redact_secrets, rule_config_from_draft,
    summarize_action_redacted, utc_now_rfc3339,
};
use rpi_protocol::{
    ApprovalDecision, ApprovalId, ApprovalKind, ApprovalOutcome, ApprovalReply, ApprovalRequest,
    ApprovalScope, ApprovalStatus, ContentPart, EffectiveRuleDto, Item, ItemId,
    PermissionEffectDto, RecentDecisionDto, RiskLevelDto, RunId, Sequence, ServerEventPayload,
    SessionGrantDto, SessionPermissionsView, Timestamp, ToolOrigin,
};
use std::collections::{BTreeMap, VecDeque};
use tokio::time::Instant;

const MAX_RECENT_DECISIONS: usize = 200;

type CallKey = (RunId, ItemId, String);

pub(super) struct PendingApproval {
    pub entry_id: ItemId,
    pub request: ApprovalRequest,
    registration: RegisteredTool,
    resource: Resource,
    suggested: SuggestedApproval,
    action_kind: String,
    action_summary: String,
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
    pub hook_executor: HookExecutor,
    pub pending: BTreeMap<ApprovalId, PendingApproval>,
    grants: Vec<Grant>,
    next_grant_seq: u64,
    permits: BTreeMap<CallKey, Permit>,
    resolved: BTreeMap<ApprovalId, (ApprovalDecision, ApprovalRequest)>,
    recent_decisions: VecDeque<RecentDecisionDto>,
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
            hook_executor: HookExecutor::new(),
            pending: BTreeMap::new(),
            grants: Vec::new(),
            next_grant_seq: 1,
            permits: BTreeMap::new(),
            resolved: BTreeMap::new(),
            recent_decisions: VecDeque::new(),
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
            created_at: now_utc(),
            session_rule_id,
        });
        id
    }

    fn record_recent_decision(
        &mut self,
        tool_call_id: String,
        action_kind: String,
        action_summary: String,
        decision: PermissionEffectDto,
        source: DecisionSource,
        reason: String,
    ) {
        if self.recent_decisions.len() >= MAX_RECENT_DECISIONS {
            self.recent_decisions.pop_front();
        }
        self.recent_decisions.push_back(RecentDecisionDto {
            timestamp: utc_now_rfc3339(),
            tool_call_id,
            action_kind,
            action_summary: redact_secrets(&action_summary),
            decision,
            source: source.to_string(),
            reason: redact_secrets(&reason),
        });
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

fn to_effect_dto(decision: PolicyDecision) -> PermissionEffectDto {
    match decision {
        PolicyDecision::Allow => PermissionEffectDto::Allow,
        PolicyDecision::Ask => PermissionEffectDto::Ask,
        PolicyDecision::Deny => PermissionEffectDto::Deny,
    }
}

fn describe_session_rule(rule: &crate::PermissionRule) -> String {
    let tool = match &rule.tool {
        crate::ToolSelector::Any => "*".to_owned(),
        crate::ToolSelector::Builtin { name } => format!("builtin:{name}"),
        crate::ToolSelector::Extension { extension, name } => format!("ext:{extension}/{name}"),
        crate::ToolSelector::Mcp { server, tool } => format!("mcp:{server}/{tool}"),
        crate::ToolSelector::Dynamic { name } => format!("dynamic:{name}"),
    };
    match &rule.resource {
        None => format!("tool=[{tool}]"),
        Some(crate::ResourceMatcher::Workspace) => format!("tool=[{tool}] resource=workspace"),
        Some(crate::ResourceMatcher::External) => format!("tool=[{tool}] resource=external"),
        Some(crate::ResourceMatcher::Path { path }) => {
            format!("tool=[{tool}] path={}", path.display())
        }
        Some(crate::ResourceMatcher::Command { command }) => {
            format!("tool=[{tool}] command=\"{}\"", redact_secrets(command))
        }
    }
}

fn blocked(reason: String) -> ToolCallDecision {
    ToolCallDecision::Block {
        reason,
        terminate: false,
    }
}

fn to_risk_level_dto(level: RiskLevel) -> RiskLevelDto {
    match level {
        RiskLevel::Low => RiskLevelDto::Low,
        RiskLevel::Medium => RiskLevelDto::Medium,
        RiskLevel::High => RiskLevelDto::High,
        RiskLevel::Critical => RiskLevelDto::Critical,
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
    fn effective_sandbox_status(&self) -> (rpi_policy::SandboxMode, bool) {
        if self.settings.sandbox_mode == rpi_policy::SandboxMode::Unrestricted {
            return (
                self.approvals.policy_snapshot.default_sandbox.clone(),
                false,
            );
        }
        let runtime = self
            .settings
            .sandbox_runtime
            .clone()
            .unwrap_or_else(rpi_policy::default_sandbox_runtime);
        let active = runtime
            .probe_capabilities()
            .is_enforced_with_network_isolation();
        (self.settings.sandbox_mode.clone(), active)
    }

    pub(super) fn set_permission_mode(
        &mut self,
        mode: ApprovalMode,
    ) -> Result<ApprovalMode, SessionError> {
        self.check()?;
        let governance = self.approvals.policy_snapshot.governance;
        if governance.disable_bypass_mode && mode.is_bypass() {
            return Err(SessionError::Invalid(format!(
                "permission mode `{}` is disabled by managed governance policy",
                mode.to_policy_mode()
            )));
        }
        if governance.disable_auto_mode && mode == ApprovalMode::Auto {
            return Err(SessionError::Invalid(
                "permission mode `auto` is disabled by managed governance policy".into(),
            ));
        }
        if let Some(scope) = &self.settings.subagent_scope {
            if scope.is_background
                && mode.strictness_rank() < ApprovalMode::DontAsk.strictness_rank()
            {
                return Err(SessionError::Invalid(
                    "background subagent permission mode cannot be relaxed beyond dont_ask".into(),
                ));
            }
            if mode.strictness_rank() < scope.parent_mode.strictness_rank() {
                return Err(SessionError::Invalid(
                    "subagent cannot escalate beyond parent permission mode".into(),
                ));
            }
        }
        self.settings.permissions.mode = mode;
        Ok(mode)
    }

    pub(super) fn permissions_view(&self) -> Result<SessionPermissionsView, SessionError> {
        self.check()?;
        let (sandbox_mode, _) = self.effective_sandbox_status();
        let diag = inspect_policy_snapshot(
            &self.approvals.policy_snapshot,
            self.settings.permissions.mode.to_policy_mode(),
            sandbox_mode.clone(),
            self.approvals.session_rules.list(),
            &[],
        );

        let mut effective_rules: Vec<EffectiveRuleDto> = diag
            .effective_rules
            .into_iter()
            .map(|r| EffectiveRuleDto {
                tier: r.tier.to_string(),
                id: r.rule_id,
                effect: to_effect_dto(r.effect),
                priority: r.priority,
                summary: r.summary,
                shadowed_by: r.shadowed_by.map(|s| format!("{}:{}", s.tier, s.rule_id)),
            })
            .collect();

        for rule in &self.settings.permissions.rules {
            effective_rules.push(EffectiveRuleDto {
                tier: "session_config".to_owned(),
                id: rule.id.clone(),
                effect: rule.effect.to_dto(),
                priority: 0,
                summary: describe_session_rule(rule),
                shadowed_by: None,
            });
        }

        let shadowed_warnings: Vec<String> = diag
            .shadowed_warnings
            .into_iter()
            .map(|w| w.reason)
            .collect();

        let mut session_grants: Vec<SessionGrantDto> = self
            .approvals
            .grants
            .iter()
            .map(|g| SessionGrantDto {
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
                session_grants.push(SessionGrantDto {
                    id: entry.id.clone(),
                    summary: rpi_policy::summarize_compiled_rule(&entry.compiled),
                    scope,
                    created_at: Some(Timestamp::from_unix_millis(
                        (entry.created_at.unix_timestamp_nanos() / 1_000_000).max(0) as u128,
                    )),
                });
            }
        }

        let workspace_trust = match self.approvals.policy_snapshot.workspace_trust {
            WorkspaceTrust::Trusted => "trusted",
            WorkspaceTrust::Untrusted => "untrusted",
        };
        let governance = self.approvals.policy_snapshot.governance;

        Ok(SessionPermissionsView {
            session_id: self.state.session_id.clone(),
            mode: self.settings.permissions.mode.to_dto(),
            sandbox_mode: sandbox_mode.to_string(),
            workspace_trust: workspace_trust.to_owned(),
            disable_bypass_mode: governance.disable_bypass_mode,
            disable_auto_mode: governance.disable_auto_mode,
            allow_managed_hooks_only: governance.allow_managed_hooks_only,
            effective_rules,
            shadowed_warnings,
            session_grants,
            recent_decisions: self.approvals.recent_decisions.iter().cloned().collect(),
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

    fn latest_user_goal(&self) -> String {
        for item in self.state.active_items().into_iter().rev() {
            if let Item::UserMessage { content, .. } = item {
                let text: String = content
                    .into_iter()
                    .filter_map(|part| match part {
                        ContentPart::Text { text } => Some(text),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                if !text.trim().is_empty() {
                    return text;
                }
            }
        }
        String::new()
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
            Ok((
                entry_id,
                request,
                resource,
                suggested,
                action_kind,
                action_summary,
                _decision_source,
                PermissionEffect::Ask,
            )) => {
                let id = request.id.clone();
                let deadline = self
                    .approvals
                    .options
                    .timeout
                    .map(|timeout| Instant::now() + timeout);
                let result = self
                    .commit(Fact::ApprovalRequested {
                        entry_id: entry_id.clone(),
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
                                action_kind,
                                action_summary,
                                reply,
                                deadline,
                            },
                        );
                        self.publish();
                        if let Some(run_snap) = self.state.run_snapshot(&run_id, false) {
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
            Ok((
                entry_id,
                request,
                resource,
                _suggested,
                action_kind,
                action_summary,
                decision_source,
                effect,
            )) => {
                let allowed = effect == PermissionEffect::Allow;
                self.approvals.record_recent_decision(
                    request.call_id.clone(),
                    action_kind,
                    action_summary,
                    effect.to_dto(),
                    decision_source,
                    request.reason.clone(),
                );
                let result = self
                    .decide(
                        &entry_id,
                        &request,
                        None,
                        if allowed {
                            ApprovalOutcome::Allowed
                        } else {
                            ApprovalOutcome::Denied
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
            String,
            String,
            DecisionSource,
            PermissionEffect,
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
        let entry_id = self.state.declared_call(run_id, call)?;
        let item_id = self
            .state
            .tool_item_id(&entry_id, &call.id)
            .unwrap_or_else(|| entry_id.clone());
        let step_index = self.state.current_step_index(run_id).unwrap_or(1);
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
        let (sandbox_mode, sandbox_active) = self.effective_sandbox_status();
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
        let (action_kind, action_summary) = summarize_action_redacted(&evaluation.action);
        let mut decision_source = if evaluation.rule_id.is_some() {
            DecisionSource::PolicyRule
        } else {
            DecisionSource::ModeDefault
        };

        if evaluation.rule_id.is_none()
            && resource.resolved
            && self.approvals.grants.iter().any(|grant| {
                grant.registration.same_registration(registration) && grant.scope == resource.scope
            })
        {
            evaluation.effect = PermissionEffect::Allow;
            evaluation.reason = "matching live session grant".into();
            decision_source = DecisionSource::PolicyRule;
        }
        if evaluation.effect == PermissionEffect::Allow && !resource.resolved {
            evaluation.effect = PermissionEffect::Ask;
            evaluation.reason =
                "target cannot be resolved reliably; explicit approval required".into();
        }

        // `Auto` mode AI Safety Classifier / Guardian evaluation (only when unmatched & auto_eval_required).
        if evaluation.effect == PermissionEffect::Ask
            && evaluation.policy_eval.auto_eval_required
            && let Some(classifier) = self.settings.guardian.clone()
        {
            let recent_actions_summary: Vec<String> = self
                .approvals
                .recent_decisions
                .iter()
                .rev()
                .take(10)
                .rev()
                .map(|d| format!("{}: {}", d.action_kind, d.action_summary))
                .collect();
            let input = ClassifierInput {
                user_original_goal: self.latest_user_goal(),
                recent_actions_summary,
                candidate_action: evaluation.action.clone(),
                sandbox_active,
                risk_signals: evaluation.risk_badges.clone(),
            };
            let evaluator = GuardianEvaluator::with_defaults(classifier);
            match evaluator.evaluate(&input).await {
                GuardianOutcome::Allow(verdict) => {
                    evaluation.effect = PermissionEffect::Allow;
                    evaluation.reason = format!(
                        "auto mode guardian allowed (confidence={:.2}): {}",
                        verdict.confidence, verdict.rationale
                    );
                    decision_source = DecisionSource::Classifier;
                }
                GuardianOutcome::Deny {
                    verdict,
                    prompt_injection,
                } => {
                    evaluation.effect = PermissionEffect::Deny;
                    evaluation.reason = if prompt_injection {
                        format!(
                            "[Suspected Prompt Injection] blocked by safety classifier: {}",
                            verdict.rationale
                        )
                    } else {
                        format!("blocked by safety classifier: {}", verdict.rationale)
                    };
                    decision_source = DecisionSource::Classifier;
                }
                GuardianOutcome::Escalate { reason, .. } => {
                    evaluation.reason = reason;
                }
            }
        }

        // Run `PermissionRequest` hooks ONLY when the decision is `Ask` (never on `Deny`).
        if evaluation.effect == PermissionEffect::Ask {
            let effective_hooks = self.approvals.policy_snapshot.effective_hooks();
            if !effective_hooks.is_empty() {
                let agent_id = self
                    .settings
                    .subagent_scope
                    .as_ref()
                    .map(|s| s.role.clone())
                    .unwrap_or_else(|| "main".to_owned());
                let payload = HookPayload {
                    event: HookEvent::PermissionRequest,
                    session_id: self.state.session_id.as_str().to_owned(),
                    agent_id,
                    tool_name: call.name.clone(),
                    raw_args: serde_json::Value::Object(call.arguments.clone()),
                    tool_action: evaluation.action.clone(),
                    evaluation: evaluation.policy_eval.clone(),
                };
                match self
                    .approvals
                    .hook_executor
                    .run_permission_request(&effective_hooks, &payload, None)
                    .await
                {
                    PermissionRequestOutcome::AllowOnce { hook_id } => {
                        evaluation.effect = PermissionEffect::Allow;
                        evaluation.reason =
                            format!("approved once by permission_request hook `{hook_id}`");
                        decision_source = DecisionSource::Hook;
                    }
                    PermissionRequestOutcome::AllowSession { hook_id } => {
                        let mut session_rule_id = None;
                        if let Some(ApprovalOption::AllowSession { mut rule }) = evaluation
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
                        if !evaluation.mandatory && resource.resolved {
                            self.approvals.insert_grant(
                                call.name.clone(),
                                registration.clone(),
                                resource.scope.clone(),
                                session_rule_id,
                            );
                        }
                        evaluation.effect = PermissionEffect::Allow;
                        evaluation.reason =
                            format!("approved for session by permission_request hook `{hook_id}`");
                        decision_source = DecisionSource::Hook;
                    }
                    PermissionRequestOutcome::Denied { hook_id, reason } => {
                        evaluation.effect = PermissionEffect::Deny;
                        evaluation.reason =
                            format!("denied by permission_request hook `{hook_id}`: {reason}");
                        decision_source = DecisionSource::Hook;
                    }
                    PermissionRequestOutcome::ErrorPassthrough { hook_id, reason } => {
                        let note = format!("permission_request hook `{hook_id}` failed: {reason}");
                        if self.settings.permissions.mode.is_fail_closed()
                            || self.approvals.options.channel == ApprovalChannel::Disabled
                        {
                            evaluation.effect = PermissionEffect::Deny;
                            evaluation.reason =
                                format!("{note} (fail-closed in headless/dont_ask mode)");
                            decision_source = DecisionSource::Hook;
                        } else {
                            evaluation.reason = format!("{} [{note}]", evaluation.reason);
                        }
                    }
                    PermissionRequestOutcome::Passthrough => {}
                }
            }
        }

        // Run `PreToolUse` hooks when allowed (never on `Deny`), with mandatory re-eval on `ModifyInput`.
        if evaluation.effect == PermissionEffect::Allow {
            let before_reason = evaluation.reason.clone();
            self.apply_pre_tool_use_hooks(call, &origin, mcp_annotations, &mut evaluation)
                .await;
            if evaluation.effect != PermissionEffect::Allow || evaluation.reason != before_reason {
                decision_source = DecisionSource::Hook;
            }
        }

        if evaluation.effect == PermissionEffect::Ask
            && (self.settings.permissions.mode.is_fail_closed()
                || self.approvals.options.channel == ApprovalChannel::Disabled)
        {
            evaluation.effect = PermissionEffect::Deny;
            evaluation.reason =
                "approval required but no approval channel is enabled (or mode is never/dont_ask)"
                    .into();
        }
        let session_scope =
            (!evaluation.mandatory && resource.resolved).then(|| resource.scope.clone());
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

        let created_at = now_utc();
        let expires_at = self.approvals.options.timeout.map(|timeout| {
            Timestamp::from_unix_millis(timestamp_ms().saturating_add(timeout.as_millis()))
        });
        let kind = approval_kind(&call.name, &origin);
        let agent_label = self
            .settings
            .subagent_scope
            .as_ref()
            .map(|scope| scope.agent_label.clone());
        let request = ApprovalRequest {
            id: fresh_approval_id(),
            session_id: self.state.session_id.clone(),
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
            agent_label,
        };
        Ok((
            entry_id,
            request,
            resource,
            evaluation.suggested,
            action_kind,
            action_summary,
            decision_source,
            evaluation.effect,
        ))
    }

    async fn decide(
        &mut self,
        entry_id: &ItemId,
        request: &ApprovalRequest,
        approval_id: Option<ApprovalId>,
        outcome: ApprovalOutcome,
        reason: String,
        scope: Option<ApprovalScope>,
    ) -> Result<Sequence, SessionError> {
        let seq = self
            .commit(Fact::PermissionDecided {
                run_id: request.run_id.clone(),
                entry_id: entry_id.clone(),
                item_id: request.item_id.clone(),
                call_id: request.call_id.clone(),
                approval_id: approval_id.clone(),
                outcome,
                reason,
                origin: request.origin.clone(),
                rule_id: request.rule_id.clone(),
                scope,
            })
            .await?;
        if let Some(id) = approval_id {
            let mut resolved = request.clone();
            resolved.status = ApprovalStatus::from(outcome);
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
                Err(SessionError::ApprovalConflict(approval_id))
            };
        }
        let pending = self
            .approvals
            .pending
            .get(&approval_id)
            .ok_or_else(|| SessionError::UnknownApproval(approval_id.clone()))?;
        if pending
            .deadline
            .is_some_and(|deadline| deadline <= Instant::now())
        {
            self.expire_approvals().await;
            return Err(SessionError::UnknownApproval(approval_id));
        }
        self.check_run(&pending.request.run_id)?;
        if self
            .active
            .as_ref()
            .is_none_or(|active| active.cancellation.is_cancelled())
        {
            return Err(SessionError::UnknownApproval(approval_id));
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
        let mut outcome = match reply.decision {
            ApprovalDecision::AllowOnce
            | ApprovalDecision::AllowSession
            | ApprovalDecision::AllowAlways => ApprovalOutcome::Allowed,
            ApprovalDecision::Deny | ApprovalDecision::DenyAlways => ApprovalOutcome::Denied,
            ApprovalDecision::CancelRun => ApprovalOutcome::Cancelled,
        };
        if outcome == ApprovalOutcome::Cancelled
            && let Some(active) = &self.active
        {
            active.cancellation.cancel();
        }
        let mut reason = match (reply.decision, reply.reason.as_deref()) {
            (ApprovalDecision::Deny | ApprovalDecision::DenyAlways, Some(feedback))
                if !feedback.trim().is_empty() =>
            {
                format!("User rejected tool call: {}", feedback.trim())
            }
            (_, Some(text)) if !text.trim().is_empty() => text.to_owned(),
            _ => format!("client decision: {:?}", reply.decision),
        };
        // After interactive approval, still enforce `PreToolUse` hooks fail-closed before granting a Permit.
        if outcome == ApprovalOutcome::Allowed
            && !self.approvals.policy_snapshot.effective_hooks().is_empty()
        {
            let call = ToolCall {
                id: pending.request.call_id.clone(),
                name: pending.request.tool_name.clone(),
                arguments: pending.request.arguments.clone(),
            };
            let mcp_annotations = self
                .approvals
                .registry
                .mcp_annotations(&pending.registration);
            let session_rules = self.approvals.session_rules.compiled_rules();
            let (sandbox_mode, sandbox_active) = self.effective_sandbox_status();
            let mut post_eval = permissions::evaluate(
                &self.settings.permissions,
                &self.approvals.policy_snapshot,
                &session_rules,
                &sandbox_mode,
                sandbox_active,
                &call.name,
                &pending.request.origin,
                mcp_annotations,
                &call.arguments,
                &pending.resource,
                &self.settings.cwd,
            )
            .await;
            post_eval.effect = PermissionEffect::Allow;
            self.apply_pre_tool_use_hooks(
                &call,
                &pending.request.origin,
                mcp_annotations,
                &mut post_eval,
            )
            .await;
            if post_eval.effect != PermissionEffect::Allow {
                outcome = ApprovalOutcome::Denied;
                reason = post_eval.reason;
            }
        }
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
                if outcome == ApprovalOutcome::Allowed {
                    if let Some(scope) = scope {
                        self.approvals.insert_grant(
                            pending.request.tool_name.clone(),
                            pending.registration.clone(),
                            scope,
                            None,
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
                self.approvals.record_recent_decision(
                    pending.request.call_id.clone(),
                    pending.action_kind,
                    pending.action_summary,
                    if outcome == ApprovalOutcome::Allowed {
                        PermissionEffectDto::Allow
                    } else {
                        PermissionEffectDto::Deny
                    },
                    DecisionSource::User,
                    reason.clone(),
                );
                let mut resolved_request = pending.request;
                resolved_request.status = ApprovalStatus::from(outcome);
                self.approvals
                    .resolved
                    .insert(approval_id, (reply.decision, resolved_request.clone()));
                let _ = pending
                    .reply
                    .send(Ok(if outcome == ApprovalOutcome::Allowed {
                        ToolCallDecision::Allow
                    } else {
                        blocked(reason)
                    }));
                if should_reevaluate_pending {
                    self.reevaluate_pending_approvals().await;
                }
                self.publish();
                self.emit_session_updated();
                if outcome == ApprovalOutcome::Cancelled {
                    self.clear_approvals(ApprovalOutcome::Cancelled).await;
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
        let target_path =
            persist_rule_for_scope(&self.settings.cwd, None, scope, &draft).map_err(|err| {
                SessionError::Invalid(format!("failed to persist approval rule: {err}"))
            })?;
        let rule_cfg = rule_config_from_draft(&draft).map_err(|err| {
            SessionError::Invalid(format!("invalid persisted approval rule: {err}"))
        })?;
        let tier = match scope {
            PersistScope::ProjectLocal => ConfigTier::ProjectLocal,
            PersistScope::UserGlobal => ConfigTier::UserGlobal,
        };
        let compiled = CompiledRule::from_config(tier, &rule_cfg, None, &target_path)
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
        let (sandbox_mode, sandbox_active) = self.effective_sandbox_status();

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
                evaluation.effect = PermissionEffect::Allow;
                evaluation.reason = "auto-approved by matching live session grant".into();
            }

            if evaluation.effect == PermissionEffect::Ask {
                continue;
            }

            let Some(pending) = self.approvals.pending.remove(&id) else {
                continue;
            };
            let allowed = evaluation.effect == PermissionEffect::Allow;
            let outcome = if allowed {
                ApprovalOutcome::Allowed
            } else {
                ApprovalOutcome::Denied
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
                    resolved_request.status = ApprovalStatus::from(outcome);
                    self.approvals.record_recent_decision(
                        resolved_request.call_id.clone(),
                        pending.action_kind,
                        pending.action_summary,
                        if allowed {
                            PermissionEffectDto::Allow
                        } else {
                            PermissionEffectDto::Deny
                        },
                        DecisionSource::PolicyRule,
                        evaluation.reason.clone(),
                    );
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
            self.resolve_without_client(&id, ApprovalOutcome::Expired)
                .await;
        }
    }

    async fn resolve_without_client(&mut self, id: &ApprovalId, outcome: ApprovalOutcome) {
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

    pub(super) async fn clear_approvals(&mut self, outcome: ApprovalOutcome) {
        let ids: Vec<_> = self.approvals.pending.keys().cloned().collect();
        for id in ids {
            self.resolve_without_client(&id, outcome).await;
        }
        self.approvals.permits.clear();
    }

    /// Executes `PreToolUse` hooks for an allowed call, enforcing fail-closed behavior on hook
    /// faults and mandatory re-normalization/re-evaluation whenever a hook returns `ModifyInput`.
    async fn apply_pre_tool_use_hooks(
        &mut self,
        call: &ToolCall,
        origin: &ToolOrigin,
        mcp_annotations: Option<McpAnnotations>,
        evaluation: &mut permissions::Evaluation,
    ) {
        let effective_hooks = self.approvals.policy_snapshot.effective_hooks();
        if effective_hooks.is_empty() {
            return;
        }
        let agent_id = self
            .settings
            .subagent_scope
            .as_ref()
            .map(|s| s.role.clone())
            .unwrap_or_else(|| "main".to_owned());

        let mut current_args = serde_json::Value::Object(call.arguments.clone());
        let mut modify_iterations = 0usize;

        loop {
            let payload = HookPayload {
                event: HookEvent::PreToolUse,
                session_id: self.state.session_id.as_str().to_owned(),
                agent_id: agent_id.clone(),
                tool_name: call.name.clone(),
                raw_args: current_args.clone(),
                tool_action: evaluation.action.clone(),
                evaluation: evaluation.policy_eval.clone(),
            };

            match self
                .approvals
                .hook_executor
                .run_pre_tool_use(&effective_hooks, &payload, None)
                .await
            {
                PreToolUseOutcome::Continue => return,
                PreToolUseOutcome::Denied { hook_id, reason } => {
                    evaluation.effect = PermissionEffect::Deny;
                    evaluation.reason = format!("pre_tool_use hook `{hook_id}` denied: {reason}");
                    return;
                }
                PreToolUseOutcome::ModifyInput {
                    hook_id,
                    updated_args,
                } => {
                    if updated_args == current_args {
                        return;
                    }
                    modify_iterations += 1;
                    if modify_iterations > MAX_MODIFY_INPUT_ITERATIONS {
                        evaluation.effect = PermissionEffect::Deny;
                        evaluation.reason = format!(
                            "pre_tool_use hook `{hook_id}` exceeded max modify_input iterations ({MAX_MODIFY_INPUT_ITERATIONS}); fail-closed"
                        );
                        return;
                    }
                    let Some(updated_map) = updated_args.as_object().cloned() else {
                        evaluation.effect = PermissionEffect::Deny;
                        evaluation.reason = format!(
                            "pre_tool_use hook `{hook_id}` returned non-object updated_args; fail-closed"
                        );
                        return;
                    };

                    // Mandatory re-resolution, re-normalization, and re-evaluation of modified input.
                    current_args = updated_args;
                    let modified_call = ToolCall {
                        id: call.id.clone(),
                        name: call.name.clone(),
                        arguments: updated_map,
                    };
                    let new_resource =
                        Resource::resolve(&self.settings.cwd, &modified_call, origin).await;
                    let session_rules = self.approvals.session_rules.compiled_rules();
                    let (sandbox_mode, sandbox_active) = self.effective_sandbox_status();
                    let re_eval = permissions::evaluate(
                        &self.settings.permissions,
                        &self.approvals.policy_snapshot,
                        &session_rules,
                        &sandbox_mode,
                        sandbox_active,
                        &modified_call.name,
                        origin,
                        mcp_annotations,
                        &modified_call.arguments,
                        &new_resource,
                        &self.settings.cwd,
                    )
                    .await;

                    *evaluation = re_eval;
                    if evaluation.effect != PermissionEffect::Allow {
                        evaluation.reason = format!(
                            "modified input from pre_tool_use hook `{hook_id}` re-evaluated as {:?}: {}",
                            evaluation.effect, evaluation.reason
                        );
                        return;
                    }
                }
            }
        }
    }

    pub(super) async fn start_authorized_tool(
        &mut self,
        run_id: &RunId,
        call: ToolCall,
    ) -> Result<(), SessionError> {
        let entry_id = self.state.declared_call(run_id, &call)?;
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
        self.commit(Fact::ToolStarted {
            run_id: run_id.clone(),
            call,
            authorization_seq: permit.authorization_seq,
        })
        .await
        .map(|_| ())
    }
}
