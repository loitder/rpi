//! Concurrent [`ApprovalBroker`] with Just-in-Time re-evaluation and unified [`ToolGuard`] entry point.

use crate::{
    audit::{
        AuditSink, DecisionSource, PermissionAuditEvent, redact_secrets, summarize_action_redacted,
        utc_now_rfc3339,
    },
    broker::{
        session_store::SessionRuleStore,
        subagent::{SubagentPolicyScope, SubagentProfile, derive_subagent_policy},
        transport::{ApprovalTransport, HeadlessTransport},
        types::{
            ApprovalOption, AuthorizeOutcome, BrokerApprovalKind, BrokerApprovalRequest,
            BrokerApprovalResponse, BrokerDecision, ToolCallContext, build_ui_summary,
            compute_risk_badges,
        },
    },
    config::{CompiledRule, PolicySnapshot, persist_rule_for_scope, rule_config_from_draft},
    engine::{DefaultPolicyEngine, PolicyEngine, PolicyEvalInput, RuleSuggester},
    error::{BrokerError, PolicyConfigError},
    guardian::{ClassifierInput, ClassifierVerdict, GuardianEvaluator, GuardianOutcome},
    hooks::{
        HookEvent, HookExecutor, HookPayload, MAX_MODIFY_INPUT_ITERATIONS,
        PermissionRequestOutcome, PreToolUseOutcome,
    },
    model::{
        ConfigTier, DecisionTrace, EvaluationResult, PermissionMode, PersistScope, PolicyDecision,
        RiskLevel, SandboxMode, ToolAction,
    },
    normalizer::{ActionNormalizer, DefaultActionNormalizer, NormalizeContext},
};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Instant,
};
use tokio::sync::{Mutex, RwLock, watch};
use uuid::Uuid;

/// Serialized interactive approval orchestrator with Just-in-Time re-evaluation.
///
/// Concurrent `Ask` requests acquire an exclusive queue-head lock before consulting the
/// [`ApprovalTransport`]. When a request reaches the queue head, it re-evaluates against the
/// latest [`PolicySnapshot`] and [`SessionRuleStore`] so a prior `AllowSession`, `AllowAlways`,
/// or `DenyAlways` decision automatically settles waiting sibling calls without prompting again.
pub struct ApprovalBroker {
    queue_gate: Mutex<()>,
    snapshot: Arc<RwLock<PolicySnapshot>>,
    session_store: Arc<RwLock<SessionRuleStore>>,
    transport: Arc<dyn ApprovalTransport>,
    home_dir: Option<PathBuf>,
    engine: DefaultPolicyEngine,
    hook_executor: HookExecutor,
    sandbox_active: bool,
    transport_invocations: AtomicUsize,
}

impl std::fmt::Debug for ApprovalBroker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApprovalBroker")
            .field(
                "transport_invocations",
                &self.transport_invocations.load(Ordering::Relaxed),
            )
            .finish_non_exhaustive()
    }
}

impl ApprovalBroker {
    /// Creates a new [`ApprovalBroker`] sharing `snapshot` and `session_store`.
    #[must_use]
    pub fn new(
        snapshot: Arc<RwLock<PolicySnapshot>>,
        session_store: Arc<RwLock<SessionRuleStore>>,
        transport: Arc<dyn ApprovalTransport>,
        home_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            queue_gate: Mutex::new(()),
            snapshot,
            session_store,
            transport,
            home_dir,
            engine: DefaultPolicyEngine::new(),
            hook_executor: HookExecutor::new(),
            sandbox_active: false,
            transport_invocations: AtomicUsize::new(0),
        }
    }

    /// Configures whether a network-isolated OS sandbox is actively enforced during JIT re-evaluation.
    #[must_use]
    pub const fn with_sandbox_active(mut self, sandbox_active: bool) -> Self {
        self.sandbox_active = sandbox_active;
        self
    }

    /// Returns the total number of times the underlying [`ApprovalTransport`] was invoked.
    #[must_use]
    pub fn transport_invocations(&self) -> usize {
        self.transport_invocations.load(Ordering::SeqCst)
    }

    /// Enqueues an approval request, performs Just-in-Time re-evaluation at the queue head,
    /// invokes `PermissionRequest` hooks (Managed first) and then the transport only if still `Ask`,
    /// and installs session/persistent rules before releasing the queue lock.
    pub async fn request_decision(
        &self,
        request: BrokerApprovalRequest,
        mode: PermissionMode,
        sandbox_mode: SandboxMode,
        cancel: Option<watch::Receiver<bool>>,
    ) -> Result<BrokerDecision, BrokerError> {
        self.request_decision_with_tool(request, None, None, mode, sandbox_mode, cancel)
            .await
    }

    /// Internal/extended variant of [`Self::request_decision`] carrying explicit raw tool name
    /// and arguments for [`HookPayload`] fidelity.
    pub async fn request_decision_with_tool(
        &self,
        mut request: BrokerApprovalRequest,
        tool_name: Option<&str>,
        raw_args: Option<&Value>,
        mode: PermissionMode,
        sandbox_mode: SandboxMode,
        mut cancel: Option<watch::Receiver<bool>>,
    ) -> Result<BrokerDecision, BrokerError> {
        if is_cancelled(cancel.as_ref()) {
            return Err(BrokerError::Cancelled);
        }

        // 1. Acquire the exclusive queue-head lock, aborting cleanly if cancelled while queued.
        let _queue_guard = match cancel.as_mut() {
            Some(rx) => {
                tokio::select! {
                    biased;
                    _ = wait_cancelled(rx) => return Err(BrokerError::Cancelled),
                    guard = self.queue_gate.lock() => guard,
                }
            }
            None => self.queue_gate.lock().await,
        };

        if is_cancelled(cancel.as_ref()) {
            return Err(BrokerError::Cancelled);
        }

        // 2. Just-in-Time Re-evaluation for PolicyAsk against latest snapshot + session rules.
        if matches!(request.kind, BrokerApprovalKind::PolicyAsk) {
            let re_eval = {
                let snap = self.snapshot.read().await;
                let session_rules = self.session_store.read().await.compiled_rules();
                self.engine.evaluate(
                    &snap,
                    &PolicyEvalInput {
                        action: request.action.clone(),
                        mode,
                        sandbox_mode: sandbox_mode.clone(),
                        sandbox_active: self.sandbox_active,
                        session_rules: &session_rules,
                    },
                )
            };

            match re_eval.decision {
                PolicyDecision::Allow => {
                    let source = if re_eval.matched_rule.is_some() {
                        DecisionSource::PolicyRule
                    } else {
                        DecisionSource::ModeDefault
                    };
                    return Ok(BrokerDecision {
                        allowed: true,
                        reason: re_eval.reason.clone(),
                        user_feedback: None,
                        evaluation: re_eval,
                        auto_resolved: true,
                        decision_source: source,
                    });
                }
                PolicyDecision::Deny => {
                    let source = if re_eval.matched_rule.is_some() {
                        DecisionSource::PolicyRule
                    } else {
                        DecisionSource::ModeDefault
                    };
                    return Ok(BrokerDecision {
                        allowed: false,
                        reason: re_eval.reason.clone(),
                        user_feedback: None,
                        evaluation: re_eval,
                        auto_resolved: true,
                        decision_source: source,
                    });
                }
                PolicyDecision::Ask => {
                    request.evaluation = re_eval;
                }
            }

            // 3. `PermissionRequest` Hooks (Managed first -> RuntimeCli -> ProjectLocal -> ProjectShared -> UserGlobal).
            let effective_hooks = self.snapshot.read().await.effective_hooks();
            if !effective_hooks.is_empty() {
                let (inferred_name, inferred_args) = infer_tool_identity(&request.action);
                let payload = HookPayload {
                    event: HookEvent::PermissionRequest,
                    session_id: request.session_id.clone(),
                    agent_id: request.agent_id.clone(),
                    tool_name: tool_name.map(ToOwned::to_owned).unwrap_or(inferred_name),
                    raw_args: raw_args.cloned().unwrap_or(inferred_args),
                    tool_action: request.action.clone(),
                    evaluation: request.evaluation.clone(),
                };

                match self
                    .hook_executor
                    .run_permission_request(&effective_hooks, &payload, cancel.as_ref())
                    .await
                {
                    PermissionRequestOutcome::AllowOnce { hook_id } => {
                        request.evaluation.trace.notes.push(format!(
                            "approved once by permission_request hook `{hook_id}`"
                        ));
                        return Ok(BrokerDecision {
                            allowed: true,
                            reason: format!("approved once by permission_request hook `{hook_id}`"),
                            user_feedback: None,
                            evaluation: request.evaluation,
                            auto_resolved: true,
                            decision_source: DecisionSource::Hook,
                        });
                    }
                    PermissionRequestOutcome::AllowSession { hook_id } => {
                        if let Some(ApprovalOption::AllowSession { mut rule }) = request
                            .allowed_options
                            .iter()
                            .find(|opt| matches!(opt, ApprovalOption::AllowSession { .. }))
                            .cloned()
                        {
                            rule.effect = PolicyDecision::Allow;
                            self.session_store.write().await.add(rule)?;
                        } else {
                            request.evaluation.trace.notes.push(format!(
                                "permission_request hook `{hook_id}` requested allow_session, \
                                 but no safe session rule was eligible; granting once"
                            ));
                        }
                        request.evaluation.trace.notes.push(format!(
                            "approved for session by permission_request hook `{hook_id}`"
                        ));
                        return Ok(BrokerDecision {
                            allowed: true,
                            reason: format!(
                                "approved for session by permission_request hook `{hook_id}`"
                            ),
                            user_feedback: None,
                            evaluation: request.evaluation,
                            auto_resolved: true,
                            decision_source: DecisionSource::Hook,
                        });
                    }
                    PermissionRequestOutcome::Denied { hook_id, reason } => {
                        request.evaluation.trace.notes.push(format!(
                            "denied by permission_request hook `{hook_id}`: {reason}"
                        ));
                        return Ok(BrokerDecision {
                            allowed: false,
                            reason: format!(
                                "denied by permission_request hook `{hook_id}`: {reason}"
                            ),
                            user_feedback: Some(reason),
                            evaluation: request.evaluation,
                            auto_resolved: true,
                            decision_source: DecisionSource::Hook,
                        });
                    }
                    PermissionRequestOutcome::ErrorPassthrough { hook_id, reason } => {
                        let note = format!("permission_request hook `{hook_id}` failed: {reason}");
                        request.evaluation.trace.notes.push(note.clone());
                        if self.transport.is_headless()
                            || mode == PermissionMode::DontAsk
                            || request.evaluation.trace.mode == PermissionMode::DontAsk
                        {
                            return Ok(BrokerDecision {
                                allowed: false,
                                reason: format!("{note} (fail-closed in headless/dont_ask mode)"),
                                user_feedback: None,
                                evaluation: request.evaluation,
                                auto_resolved: true,
                                decision_source: DecisionSource::Hook,
                            });
                        }
                        request.ui_summary.reason =
                            format!("{} [{note}]", request.ui_summary.reason);
                    }
                    PermissionRequestOutcome::Passthrough => {}
                }
            }
        }

        // 4. Still requires decision: invoke transport (SDK callback / ACP / TUI / Headless) while holding queue-head lock.
        self.transport_invocations.fetch_add(1, Ordering::SeqCst);
        let evaluation_before_prompt = request.evaluation.clone();

        let response = match cancel.as_mut() {
            Some(rx) => {
                tokio::select! {
                    biased;
                    _ = wait_cancelled(rx) => return Err(BrokerError::Cancelled),
                    res = self.transport.request_approval(request) => res?,
                }
            }
            None => self.transport.request_approval(request).await?,
        };

        // 4. Apply session or persistent rules BEFORE releasing `_queue_guard` so waiting
        //    requests immediately see the new rule during their JIT re-evaluation.
        match response {
            BrokerApprovalResponse::AllowOnce => Ok(BrokerDecision {
                allowed: true,
                reason: "approved once by user".to_owned(),
                user_feedback: None,
                evaluation: evaluation_before_prompt,
                auto_resolved: false,
                decision_source: DecisionSource::User,
            }),
            BrokerApprovalResponse::AllowSession { mut rule } => {
                rule.effect = PolicyDecision::Allow;
                self.session_store.write().await.add(rule)?;
                Ok(BrokerDecision {
                    allowed: true,
                    reason: "approved for current session".to_owned(),
                    user_feedback: None,
                    evaluation: evaluation_before_prompt,
                    auto_resolved: false,
                    decision_source: DecisionSource::User,
                })
            }
            BrokerApprovalResponse::AllowAlways { mut rule, scope } => {
                rule.effect = PolicyDecision::Allow;
                self.persist_and_activate_rule(&rule, scope).await?;
                Ok(BrokerDecision {
                    allowed: true,
                    reason: format!("approved and persisted to {scope:?}"),
                    user_feedback: None,
                    evaluation: evaluation_before_prompt,
                    auto_resolved: false,
                    decision_source: DecisionSource::User,
                })
            }
            BrokerApprovalResponse::DenyOnce { feedback } => {
                let reason = match &feedback {
                    Some(msg) if !msg.trim().is_empty() => {
                        format!("User rejected tool call: {}", msg.trim())
                    }
                    _ => "rejected by user".to_owned(),
                };
                Ok(BrokerDecision {
                    allowed: false,
                    reason,
                    user_feedback: feedback,
                    evaluation: evaluation_before_prompt,
                    auto_resolved: false,
                    decision_source: DecisionSource::User,
                })
            }
            BrokerApprovalResponse::DenyAlways { mut rule, scope } => {
                rule.effect = PolicyDecision::Deny;
                self.persist_and_activate_rule(&rule, scope).await?;
                Ok(BrokerDecision {
                    allowed: false,
                    reason: format!("denied and persisted to {scope:?}"),
                    user_feedback: None,
                    evaluation: evaluation_before_prompt,
                    auto_resolved: false,
                    decision_source: DecisionSource::User,
                })
            }
        }
    }

    async fn persist_and_activate_rule(
        &self,
        draft: &crate::RuleDraft,
        scope: PersistScope,
    ) -> Result<(), BrokerError> {
        let workspace_root = self.snapshot.read().await.workspace_root.clone();
        let target_path =
            persist_rule_for_scope(&workspace_root, self.home_dir.as_deref(), scope, draft)?;

        let rule_cfg = rule_config_from_draft(draft)?;
        let tier = match scope {
            PersistScope::ProjectLocal => ConfigTier::ProjectLocal,
            PersistScope::UserGlobal => ConfigTier::UserGlobal,
        };
        let compiled =
            CompiledRule::from_config(tier, &rule_cfg, self.home_dir.as_deref(), &target_path)?;

        let mut snap = self.snapshot.write().await;
        if let Some(existing) = snap
            .rules
            .iter_mut()
            .find(|r| r.tier == tier && r.id == compiled.id)
        {
            *existing = compiled;
        } else {
            snap.rules.push(compiled);
        }
        Ok(())
    }
}

/// Unified Agent Loop authorization entry point wrapping policy evaluation, session memory,
/// mode switching, subagent derivation, and the [`ApprovalBroker`].
pub struct ToolGuard {
    snapshot: Arc<RwLock<PolicySnapshot>>,
    session_store: Arc<RwLock<SessionRuleStore>>,
    mode: Arc<RwLock<PermissionMode>>,
    sandbox_mode: Arc<RwLock<SandboxMode>>,
    broker: Arc<ApprovalBroker>,
    normalizer: DefaultActionNormalizer,
    engine: DefaultPolicyEngine,
    hook_executor: HookExecutor,
    guardian: Option<GuardianEvaluator>,
    audit_sink: Option<Arc<dyn AuditSink>>,
    home_dir: Option<PathBuf>,
    sandbox_active: bool,
    allowed_tools: Option<Vec<String>>,
    default_agent_label: Option<String>,
}

impl std::fmt::Debug for ToolGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolGuard")
            .field("allowed_tools", &self.allowed_tools)
            .field("default_agent_label", &self.default_agent_label)
            .finish_non_exhaustive()
    }
}

impl ToolGuard {
    /// Creates a new [`ToolGuard`] initialized from `snapshot`'s default mode and sandbox.
    #[must_use]
    pub fn new(
        snapshot: PolicySnapshot,
        session_id: impl Into<String>,
        transport: Arc<dyn ApprovalTransport>,
        home_dir: Option<PathBuf>,
    ) -> Self {
        let initial_mode = snapshot.default_mode;
        let initial_sandbox = snapshot.default_sandbox.clone();
        let snapshot = Arc::new(RwLock::new(snapshot));
        let session_store = Arc::new(RwLock::new(SessionRuleStore::new(session_id)));
        let broker = Arc::new(ApprovalBroker::new(
            Arc::clone(&snapshot),
            Arc::clone(&session_store),
            transport,
            home_dir.clone(),
        ));
        Self {
            snapshot,
            session_store,
            mode: Arc::new(RwLock::new(initial_mode)),
            sandbox_mode: Arc::new(RwLock::new(initial_sandbox)),
            broker,
            normalizer: DefaultActionNormalizer::new(),
            engine: DefaultPolicyEngine::new(),
            hook_executor: HookExecutor::new(),
            guardian: None,
            audit_sink: None,
            home_dir,
            sandbox_active: false,
            allowed_tools: None,
            default_agent_label: None,
        }
    }

    /// Creates a [`ToolGuard`] from pre-constructed shared state handles.
    #[must_use]
    pub fn from_parts(
        snapshot: Arc<RwLock<PolicySnapshot>>,
        session_store: Arc<RwLock<SessionRuleStore>>,
        mode: Arc<RwLock<PermissionMode>>,
        sandbox_mode: Arc<RwLock<SandboxMode>>,
        broker: Arc<ApprovalBroker>,
        home_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            snapshot,
            session_store,
            mode,
            sandbox_mode,
            broker,
            normalizer: DefaultActionNormalizer::new(),
            engine: DefaultPolicyEngine::new(),
            hook_executor: HookExecutor::new(),
            guardian: None,
            audit_sink: None,
            home_dir,
            sandbox_active: false,
            allowed_tools: None,
            default_agent_label: None,
        }
    }

    /// Configures whether a network-isolated OS sandbox is actively enforced for tool calls.
    #[must_use]
    pub const fn with_sandbox_active(mut self, sandbox_active: bool) -> Self {
        self.sandbox_active = sandbox_active;
        self
    }

    /// Attaches an AI safety classifier ([`GuardianEvaluator`]) used when `PermissionMode::Auto`
    /// flags an unmatched action with `auto_eval_required = true`.
    #[must_use]
    pub fn with_guardian(mut self, guardian: GuardianEvaluator) -> Self {
        self.guardian = Some(guardian);
        self
    }

    /// Attaches a structured [`AuditSink`] guaranteed to receive exactly one redacted
    /// [`PermissionAuditEvent`] per [`Self::authorize`] call.
    #[must_use]
    pub fn with_audit_sink(mut self, sink: Arc<dyn AuditSink>) -> Self {
        self.audit_sink = Some(sink);
        self
    }

    /// Evaluates and authorizes a single tool invocation before execution.
    ///
    /// Guarantees fail-closed semantics:
    /// - Enforces subagent `allowed_tools` allowlist when present.
    /// - Evaluates deterministic policy rules + session rules + fallback matrix (rules > classifier).
    /// - Rejects `DontAsk` immediately without touching the broker queue.
    /// - Evaluates unmatched `Auto` actions via [`GuardianEvaluator`] when attached, escalating
    ///   low-confidence, timeout, or error outcomes to [`ApprovalBroker`].
    /// - Routes `Ask` through [`ApprovalBroker::request_decision`].
    /// - Preserves user `DenyWithFeedback` in [`AuthorizeOutcome::Rejected::user_feedback`].
    /// - Emits exactly one redacted [`PermissionAuditEvent`] when an [`AuditSink`] is configured.
    pub async fn authorize(&self, ctx: &ToolCallContext) -> AuthorizeOutcome {
        let started = Instant::now();
        let mode = *self.mode.read().await;
        let sandbox_mode = self.sandbox_mode.read().await.clone();

        let (workspace_root, mcp_trust, workspace_trust) = {
            let snap = self.snapshot.read().await;
            (
                snap.workspace_root.clone(),
                snap.mcp_trust_map(),
                snap.workspace_trust,
            )
        };

        // Check subagent tool allowlist before running normalization/broker.
        if let Some(allowed) = &self.allowed_tools {
            let tool_lower = ctx.tool_name.trim().to_ascii_lowercase();
            let permitted = allowed
                .iter()
                .any(|entry| entry.eq_ignore_ascii_case(&tool_lower));
            if !permitted {
                let reason = format!(
                    "tool `{}` is not permitted by subagent allowed_tools policy",
                    ctx.tool_name
                );
                let trace = DecisionTrace {
                    mode,
                    sandbox_mode: sandbox_mode.clone(),
                    workspace_trust,
                    candidates: Vec::new(),
                    winner: None,
                    ignored_rules: Vec::new(),
                    notes: vec![reason.clone()],
                };
                let evaluation = EvaluationResult {
                    decision: PolicyDecision::Deny,
                    reason: reason.clone(),
                    risk_level: RiskLevel::High,
                    matched_rule: None,
                    suggested_rule: None,
                    auto_eval_required: false,
                    sub_results: Vec::new(),
                    trace: trace.clone(),
                };
                self.emit_audit(
                    ctx,
                    "generic_tool".to_owned(),
                    redact_secrets(&format!("{} {}", ctx.tool_name, ctx.raw_args)),
                    mode,
                    &sandbox_mode,
                    PolicyDecision::Deny,
                    DecisionSource::PolicyRule,
                    None,
                    None,
                    started,
                );
                return AuthorizeOutcome::Rejected {
                    reason,
                    user_feedback: None,
                    evaluation,
                    trace,
                };
            }
        }

        let norm_ctx = NormalizeContext {
            workspace_root: workspace_root.clone(),
            cwd: ctx.cwd.clone(),
            home_dir: self.home_dir.clone(),
            env: ctx.env.clone(),
            mcp_trust,
        };
        let action = self
            .normalizer
            .normalize(&ctx.tool_name, &ctx.raw_args, &norm_ctx);
        let (action_kind, action_summary) = summarize_action_redacted(&action);

        let mut evaluation = {
            let snap = self.snapshot.read().await;
            let session_rules = self.session_store.read().await.compiled_rules();
            self.engine.evaluate(
                &snap,
                &PolicyEvalInput {
                    action: action.clone(),
                    mode,
                    sandbox_mode: sandbox_mode.clone(),
                    sandbox_active: self.sandbox_active,
                    session_rules: &session_rules,
                },
            )
        };

        let effective_mode = evaluation.trace.mode;

        let (outcome, final_decision, decision_source, matched_rule, classifier_verdict) =
            match evaluation.decision {
                PolicyDecision::Allow => {
                    let base_source = if evaluation.matched_rule.is_some() {
                        DecisionSource::PolicyRule
                    } else {
                        DecisionSource::ModeDefault
                    };
                    let (outcome, source) = self
                        .run_pre_tool_use_phase(
                            ctx,
                            mode,
                            &sandbox_mode,
                            &workspace_root,
                            &norm_ctx,
                            action,
                            evaluation,
                            base_source,
                        )
                        .await;
                    let (final_dec, matched) = outcome_decision_and_rule(&outcome);
                    (outcome, final_dec, source, matched, None)
                }
                PolicyDecision::Deny => {
                    let source = if evaluation.matched_rule.is_some() {
                        DecisionSource::PolicyRule
                    } else {
                        DecisionSource::ModeDefault
                    };
                    let matched = evaluation.matched_rule.clone();
                    let outcome = AuthorizeOutcome::Rejected {
                        reason: evaluation.reason.clone(),
                        user_feedback: None,
                        trace: evaluation.trace.clone(),
                        evaluation,
                    };
                    (outcome, PolicyDecision::Deny, source, matched, None)
                }
                PolicyDecision::Ask => {
                    // Fail-closed guard for DontAsk (never touches broker or interactive UI).
                    if effective_mode == PermissionMode::DontAsk {
                        let source = if evaluation.matched_rule.is_some() {
                            DecisionSource::PolicyRule
                        } else {
                            DecisionSource::ModeDefault
                        };
                        let matched = evaluation.matched_rule.clone();
                        let reason = format!(
                            "approval required but mode is dont_ask (fail-closed): {}",
                            evaluation.reason
                        );
                        let outcome = AuthorizeOutcome::Rejected {
                            reason,
                            user_feedback: None,
                            trace: evaluation.trace.clone(),
                            evaluation,
                        };
                        (outcome, PolicyDecision::Deny, source, matched, None)
                    } else {
                        // Auto mode AI Safety Classifier / Guardian branch.
                        // Explicit Deny / Ask / Allow rules already ran above (rules > classifier),
                        // and Managed `disable_auto_mode = true` already clamped `Auto -> Default`.
                        let mut guardian_verdict: Option<ClassifierVerdict> = None;
                        let mut guardian_settled: Option<SettledAuthorization> = None;

                        if evaluation.auto_eval_required {
                            if let Some(guardian) = &self.guardian {
                                let classifier_input = ClassifierInput {
                                    user_original_goal: ctx.user_original_goal.clone(),
                                    recent_actions_summary: ctx.recent_actions_summary.clone(),
                                    candidate_action: action.clone(),
                                    sandbox_active: self.sandbox_active,
                                    risk_signals: compute_risk_badges(&action, &evaluation),
                                };
                                match guardian.evaluate(&classifier_input).await {
                                    GuardianOutcome::Allow(verdict) => {
                                        evaluation.trace.notes.push(format!(
                                            "auto mode guardian allowed (confidence={:.2}): {}",
                                            verdict.confidence, verdict.rationale
                                        ));
                                        let (outcome, source) = self
                                            .run_pre_tool_use_phase(
                                                ctx,
                                                mode,
                                                &sandbox_mode,
                                                &workspace_root,
                                                &norm_ctx,
                                                action.clone(),
                                                evaluation.clone(),
                                                DecisionSource::Classifier,
                                            )
                                            .await;
                                        let (final_dec, matched) =
                                            outcome_decision_and_rule(&outcome);
                                        guardian_settled = Some((
                                            outcome,
                                            final_dec,
                                            source,
                                            matched,
                                            Some(verdict),
                                        ));
                                    }
                                    GuardianOutcome::Deny {
                                        verdict,
                                        prompt_injection,
                                    } => {
                                        let reason = if prompt_injection {
                                            format!(
                                                "[Suspected Prompt Injection] blocked by safety classifier: {}",
                                                verdict.rationale
                                            )
                                        } else {
                                            format!(
                                                "blocked by safety classifier: {}",
                                                verdict.rationale
                                            )
                                        };
                                        evaluation.trace.notes.push(reason.clone());
                                        let outcome = AuthorizeOutcome::Rejected {
                                            reason,
                                            user_feedback: None,
                                            trace: evaluation.trace.clone(),
                                            evaluation: evaluation.clone(),
                                        };
                                        guardian_settled = Some((
                                            outcome,
                                            PolicyDecision::Deny,
                                            DecisionSource::Classifier,
                                            None,
                                            Some(verdict),
                                        ));
                                    }
                                    GuardianOutcome::Escalate { reason, verdict } => {
                                        evaluation.trace.notes.push(reason.clone());
                                        evaluation.reason = reason;
                                        guardian_verdict = verdict;
                                    }
                                }
                            } else {
                                evaluation.trace.notes.push(
                                    "auto mode active without safety classifier; escalating to human approval"
                                        .to_owned(),
                                );
                            }
                        }

                        if let Some(settled) = guardian_settled {
                            settled
                        } else {
                            let request = self.build_approval_request(
                                ctx,
                                &workspace_root,
                                action.clone(),
                                evaluation.clone(),
                            );

                            match self
                                .broker
                                .request_decision_with_tool(
                                    request,
                                    Some(&ctx.tool_name),
                                    Some(&ctx.raw_args),
                                    mode,
                                    sandbox_mode.clone(),
                                    ctx.cancel.clone(),
                                )
                                .await
                            {
                                Ok(decision) if decision.allowed => {
                                    let (outcome, source) = self
                                        .run_pre_tool_use_phase(
                                            ctx,
                                            mode,
                                            &sandbox_mode,
                                            &workspace_root,
                                            &norm_ctx,
                                            action,
                                            decision.evaluation,
                                            decision.decision_source,
                                        )
                                        .await;
                                    let (final_dec, matched) = outcome_decision_and_rule(&outcome);
                                    (outcome, final_dec, source, matched, guardian_verdict)
                                }
                                Ok(decision) => {
                                    let matched = decision.evaluation.matched_rule.clone();
                                    let source = decision.decision_source;
                                    let outcome = AuthorizeOutcome::Rejected {
                                        reason: decision.reason,
                                        user_feedback: decision.user_feedback,
                                        trace: decision.evaluation.trace.clone(),
                                        evaluation: decision.evaluation,
                                    };
                                    (
                                        outcome,
                                        PolicyDecision::Deny,
                                        source,
                                        matched,
                                        guardian_verdict,
                                    )
                                }
                                Err(err) => {
                                    let matched = evaluation.matched_rule.clone();
                                    let outcome = AuthorizeOutcome::Rejected {
                                        reason: err.to_string(),
                                        user_feedback: None,
                                        trace: evaluation.trace.clone(),
                                        evaluation,
                                    };
                                    (
                                        outcome,
                                        PolicyDecision::Deny,
                                        DecisionSource::User,
                                        matched,
                                        guardian_verdict,
                                    )
                                }
                            }
                        }
                    }
                }
            };

        self.emit_audit(
            ctx,
            action_kind,
            action_summary,
            effective_mode,
            &sandbox_mode,
            final_decision,
            decision_source,
            matched_rule,
            classifier_verdict,
            started,
        );

        outcome
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_audit(
        &self,
        ctx: &ToolCallContext,
        action_kind: String,
        action_summary: String,
        permission_mode: PermissionMode,
        sandbox_mode: &SandboxMode,
        final_decision: PolicyDecision,
        decision_source: DecisionSource,
        matched_rule: Option<crate::RuleRef>,
        classifier_verdict: Option<ClassifierVerdict>,
        started: Instant,
    ) {
        let Some(sink) = &self.audit_sink else {
            return;
        };
        let latency_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        sink.record(PermissionAuditEvent {
            timestamp: utc_now_rfc3339(),
            session_id: ctx.session_id.clone(),
            agent_id: ctx.agent_id.clone(),
            tool_call_id: ctx.tool_call_id.clone(),
            action_kind,
            action_summary: redact_secrets(&action_summary),
            permission_mode,
            sandbox_mode: sandbox_mode.clone(),
            final_decision,
            decision_source,
            matched_rule,
            classifier_verdict,
            latency_ms,
        });
    }

    fn build_approval_request(
        &self,
        ctx: &ToolCallContext,
        workspace_root: &std::path::Path,
        action: ToolAction,
        evaluation: EvaluationResult,
    ) -> BrokerApprovalRequest {
        let suggested =
            RuleSuggester::suggest_in_workspace(&action, &evaluation, Some(workspace_root));
        let agent_label = ctx
            .agent_label
            .clone()
            .or_else(|| self.default_agent_label.clone());
        let ui_summary =
            build_ui_summary(&action, &evaluation, agent_label, ctx.diff_preview.clone());

        BrokerApprovalRequest {
            request_id: Uuid::new_v4(),
            session_id: ctx.session_id.clone(),
            agent_id: ctx.agent_id.clone(),
            action,
            evaluation,
            kind: BrokerApprovalKind::PolicyAsk,
            ui_summary,
            allowed_options: suggested.allowed_options,
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_pre_tool_use_phase(
        &self,
        ctx: &ToolCallContext,
        mode: PermissionMode,
        sandbox_mode: &SandboxMode,
        workspace_root: &std::path::Path,
        norm_ctx: &NormalizeContext,
        mut current_action: ToolAction,
        mut current_eval: EvaluationResult,
        mut current_source: DecisionSource,
    ) -> (AuthorizeOutcome, DecisionSource) {
        let mut current_args = ctx.raw_args.clone();
        let mut modified_args: Option<Value> = None;
        let mut modify_iterations = 0usize;

        loop {
            let effective_hooks = self.snapshot.read().await.effective_hooks();
            if effective_hooks.is_empty() {
                return (
                    AuthorizeOutcome::Proceed {
                        trace: current_eval.trace.clone(),
                        evaluation: current_eval,
                        modified_args,
                    },
                    current_source,
                );
            }

            let payload = HookPayload {
                event: HookEvent::PreToolUse,
                session_id: ctx.session_id.clone(),
                agent_id: ctx.agent_id.clone(),
                tool_name: ctx.tool_name.clone(),
                raw_args: current_args.clone(),
                tool_action: current_action.clone(),
                evaluation: current_eval.clone(),
            };

            match self
                .hook_executor
                .run_pre_tool_use(&effective_hooks, &payload, ctx.cancel.as_ref())
                .await
            {
                PreToolUseOutcome::Continue => {
                    return (
                        AuthorizeOutcome::Proceed {
                            trace: current_eval.trace.clone(),
                            evaluation: current_eval,
                            modified_args,
                        },
                        current_source,
                    );
                }
                PreToolUseOutcome::Denied { hook_id, reason } => {
                    let full_reason = format!("pre_tool_use hook `{hook_id}` denied: {reason}");
                    current_eval.trace.notes.push(full_reason.clone());
                    return (
                        AuthorizeOutcome::Rejected {
                            reason: full_reason,
                            user_feedback: Some(reason),
                            trace: current_eval.trace.clone(),
                            evaluation: current_eval,
                        },
                        DecisionSource::Hook,
                    );
                }
                PreToolUseOutcome::ModifyInput {
                    hook_id,
                    updated_args,
                } => {
                    if updated_args == current_args {
                        return (
                            AuthorizeOutcome::Proceed {
                                trace: current_eval.trace.clone(),
                                evaluation: current_eval,
                                modified_args,
                            },
                            current_source,
                        );
                    }
                    modify_iterations += 1;
                    if modify_iterations > MAX_MODIFY_INPUT_ITERATIONS {
                        let reason = format!(
                            "pre_tool_use hook `{hook_id}` exceeded max modify_input iterations ({MAX_MODIFY_INPUT_ITERATIONS}); fail-closed"
                        );
                        current_eval.trace.notes.push(reason.clone());
                        return (
                            AuthorizeOutcome::Rejected {
                                reason,
                                user_feedback: None,
                                trace: current_eval.trace.clone(),
                                evaluation: current_eval,
                            },
                            DecisionSource::Hook,
                        );
                    }

                    // Mandatory re-normalization and re-evaluation of modified arguments.
                    current_args = updated_args;
                    modified_args = Some(current_args.clone());
                    current_action =
                        self.normalizer
                            .normalize(&ctx.tool_name, &current_args, norm_ctx);
                    current_eval = {
                        let snap = self.snapshot.read().await;
                        let session_rules = self.session_store.read().await.compiled_rules();
                        self.engine.evaluate(
                            &snap,
                            &PolicyEvalInput {
                                action: current_action.clone(),
                                mode,
                                sandbox_mode: sandbox_mode.clone(),
                                sandbox_active: self.sandbox_active,
                                session_rules: &session_rules,
                            },
                        )
                    };
                    current_eval.trace.notes.push(format!(
                        "re-normalized and re-evaluated after pre_tool_use hook `{hook_id}` modified input"
                    ));

                    match current_eval.decision {
                        PolicyDecision::Deny => {
                            let reason = format!(
                                "modified input from pre_tool_use hook `{hook_id}` denied by policy: {}",
                                current_eval.reason
                            );
                            return (
                                AuthorizeOutcome::Rejected {
                                    reason,
                                    user_feedback: None,
                                    trace: current_eval.trace.clone(),
                                    evaluation: current_eval,
                                },
                                DecisionSource::Hook,
                            );
                        }
                        PolicyDecision::Ask => {
                            if current_eval.trace.mode == PermissionMode::DontAsk {
                                let reason = format!(
                                    "modified input from pre_tool_use hook `{hook_id}` requires approval in dont_ask mode (fail-closed): {}",
                                    current_eval.reason
                                );
                                return (
                                    AuthorizeOutcome::Rejected {
                                        reason,
                                        user_feedback: None,
                                        trace: current_eval.trace.clone(),
                                        evaluation: current_eval,
                                    },
                                    DecisionSource::Hook,
                                );
                            }
                            let req = self.build_approval_request(
                                ctx,
                                workspace_root,
                                current_action.clone(),
                                current_eval.clone(),
                            );
                            match self
                                .broker
                                .request_decision_with_tool(
                                    req,
                                    Some(&ctx.tool_name),
                                    Some(&current_args),
                                    mode,
                                    sandbox_mode.clone(),
                                    ctx.cancel.clone(),
                                )
                                .await
                            {
                                Ok(decision) if decision.allowed => {
                                    current_eval = decision.evaluation;
                                    current_source = decision.decision_source;
                                }
                                Ok(decision) => {
                                    return (
                                        AuthorizeOutcome::Rejected {
                                            reason: decision.reason,
                                            user_feedback: decision.user_feedback,
                                            trace: decision.evaluation.trace.clone(),
                                            evaluation: decision.evaluation,
                                        },
                                        decision.decision_source,
                                    );
                                }
                                Err(err) => {
                                    return (
                                        AuthorizeOutcome::Rejected {
                                            reason: err.to_string(),
                                            user_feedback: None,
                                            trace: current_eval.trace.clone(),
                                            evaluation: current_eval,
                                        },
                                        DecisionSource::User,
                                    );
                                }
                            }
                        }
                        PolicyDecision::Allow => {
                            current_source = DecisionSource::Hook;
                        }
                    }
                }
            }
        }
    }

    /// Hot-switches the active [`PermissionMode`] at runtime, enforcing Managed governance locks.
    ///
    /// Returns [`PolicyConfigError::GovernanceLocked`] when `new_mode` is prohibited by
    /// `Managed` governance settings (`disable_bypass_mode`, `disable_auto_mode`).
    pub async fn set_mode(&self, new_mode: PermissionMode) -> Result<(), PolicyConfigError> {
        let governance = self.snapshot.read().await.governance;
        if governance.disable_bypass_mode && new_mode == PermissionMode::BypassPermissions {
            return Err(PolicyConfigError::GovernanceLocked {
                requested: new_mode.to_string(),
            });
        }
        if governance.disable_auto_mode && new_mode == PermissionMode::Auto {
            return Err(PolicyConfigError::GovernanceLocked {
                requested: new_mode.to_string(),
            });
        }
        *self.mode.write().await = new_mode;
        Ok(())
    }

    /// Returns the currently active [`PermissionMode`].
    pub async fn current_mode(&self) -> PermissionMode {
        *self.mode.read().await
    }

    /// Returns the currently active [`SandboxMode`].
    pub async fn current_sandbox(&self) -> SandboxMode {
        self.sandbox_mode.read().await.clone()
    }

    /// Returns a shared reference to the underlying [`ApprovalBroker`].
    #[must_use]
    pub fn broker(&self) -> &Arc<ApprovalBroker> {
        &self.broker
    }

    /// Returns a shared reference to the live [`SessionRuleStore`].
    #[must_use]
    pub fn session_store(&self) -> &Arc<RwLock<SessionRuleStore>> {
        &self.session_store
    }

    /// Returns a shared reference to the active [`PolicySnapshot`].
    #[must_use]
    pub fn snapshot(&self) -> &Arc<RwLock<PolicySnapshot>> {
        &self.snapshot
    }

    /// Derives a monotonically tightened child [`ToolGuard`] and [`SubagentPolicyScope`] from `self`.
    ///
    /// - Foreground subagents share the parent's [`ApprovalBroker`] and [`SessionRuleStore`],
    ///   with UI prompts prefixed by `[Subagent: <role>]`.
    /// - Background subagents are forced to [`PermissionMode::DontAsk`] and an isolated
    ///   [`HeadlessTransport`] so they never block or invoke parent interactive prompts.
    pub async fn derive_subagent(&self, profile: &SubagentProfile) -> (Self, SubagentPolicyScope) {
        let parent_mode = self.current_mode().await;
        let parent_sandbox = self.current_sandbox().await;
        let scope = derive_subagent_policy(parent_mode, &parent_sandbox, profile);

        let mut child_snapshot = self.snapshot.read().await.clone();
        child_snapshot.default_mode = scope.effective_mode;
        child_snapshot.default_sandbox = scope.effective_sandbox.clone();
        // Union parent rules with child extra denies (never removes parent denies).
        child_snapshot.rules.extend(scope.extra_denies.clone());

        let child_snapshot_arc = Arc::new(RwLock::new(child_snapshot));
        let child_mode_arc = Arc::new(RwLock::new(scope.effective_mode));
        let child_sandbox_arc = Arc::new(RwLock::new(scope.effective_sandbox.clone()));

        let (child_session_store, child_broker) = if scope.is_background {
            let isolated_store = Arc::new(RwLock::new(SessionRuleStore::new(format!(
                "{}:bg:{}",
                self.session_store.read().await.session_id(),
                scope.role
            ))));
            let headless_broker = Arc::new(ApprovalBroker::new(
                Arc::clone(&child_snapshot_arc),
                Arc::clone(&isolated_store),
                Arc::new(HeadlessTransport::new()),
                self.home_dir.clone(),
            ));
            (isolated_store, headless_broker)
        } else {
            (Arc::clone(&self.session_store), Arc::clone(&self.broker))
        };

        let mut child_guard = Self::from_parts(
            child_snapshot_arc,
            child_session_store,
            child_mode_arc,
            child_sandbox_arc,
            child_broker,
            self.home_dir.clone(),
        );
        child_guard.sandbox_active = self.sandbox_active;
        child_guard.guardian = self.guardian.clone();
        child_guard.audit_sink = self.audit_sink.clone();
        child_guard.allowed_tools = scope.allowed_tools.clone();
        child_guard.default_agent_label = Some(scope.agent_label.clone());

        (child_guard, scope)
    }
}

type SettledAuthorization = (
    AuthorizeOutcome,
    PolicyDecision,
    DecisionSource,
    Option<crate::RuleRef>,
    Option<ClassifierVerdict>,
);

fn outcome_decision_and_rule(
    outcome: &AuthorizeOutcome,
) -> (PolicyDecision, Option<crate::RuleRef>) {
    match outcome {
        AuthorizeOutcome::Proceed { evaluation, .. } => {
            (PolicyDecision::Allow, evaluation.matched_rule.clone())
        }
        AuthorizeOutcome::Rejected { evaluation, .. } => {
            (PolicyDecision::Deny, evaluation.matched_rule.clone())
        }
    }
}

fn infer_tool_identity(action: &ToolAction) -> (String, Value) {
    match action {
        ToolAction::FileRead { raw_path, .. } => {
            ("file_read".to_owned(), json!({ "path": raw_path }))
        }
        ToolAction::FileWrite { raw_path, .. } => {
            ("file_write".to_owned(), json!({ "path": raw_path }))
        }
        ToolAction::ShellExec {
            raw_command, cwd, ..
        } => (
            "shell_exec".to_owned(),
            json!({ "command": raw_command, "cwd": cwd.display().to_string() }),
        ),
        ToolAction::NetworkFetch { url, method, .. } => (
            "network_fetch".to_owned(),
            json!({ "url": url, "method": method }),
        ),
        ToolAction::McpCall {
            tool_name,
            args_json,
            ..
        } => (tool_name.clone(), args_json.clone()),
        ToolAction::GenericTool {
            tool_name,
            args_json,
        } => (tool_name.clone(), args_json.clone()),
    }
}

fn is_cancelled(rx: Option<&watch::Receiver<bool>>) -> bool {
    rx.is_some_and(|r| *r.borrow())
}

async fn wait_cancelled(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
    // Sender dropped without setting `true`: never trigger cancellation spuriously.
    std::future::pending::<()>().await;
}
