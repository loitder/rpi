//! Phase 2 acceptance tests for `ApprovalBroker`, `ToolGuard`, `RuleSuggester`,
//! atomic persistence, Workspace Trust store, ACP adapter, and Subagent privilege attenuation.

use rpi_policy::{
    AcpApprovalAdapter, ActionNormalizer, ApprovalOption, ApprovalTransport, AuthorizeOutcome,
    BoxApprovalFuture, BrokerApprovalRequest, BrokerApprovalResponse, CliPolicyArgs, CompiledRule,
    ConfigTier, DefaultActionNormalizer, DefaultPolicyEngine, FsPolicyConfigLoader,
    GitignoreStatus, GovernancePolicy, HeadlessTransport, NormalizeContext, PermissionMode,
    PersistScope, PolicyConfigError, PolicyConfigLoader, PolicyDecision, PolicyEngine,
    PolicyEvalInput, PolicyPaths, PolicySnapshot, RuleConfig, RuleSuggester, SandboxMode,
    StringOrVec, SubagentProfile, ToolCallContext, ToolGuard, WorkspaceTrust, WorkspaceTrustStore,
    check_local_policy_gitignored, summarize_project_policy,
};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tempfile::TempDir;
use tokio::sync::{Mutex, watch};

/// Configurable mock transport recording every request it receives.
struct RecordingTransport {
    requests: Arc<Mutex<Vec<BrokerApprovalRequest>>>,
    calls: Arc<AtomicUsize>,
    handler: Arc<dyn Fn(&BrokerApprovalRequest) -> BrokerApprovalResponse + Send + Sync>,
    delay: Duration,
}

impl RecordingTransport {
    fn new(
        delay: Duration,
        handler: impl Fn(&BrokerApprovalRequest) -> BrokerApprovalResponse + Send + Sync + 'static,
    ) -> Self {
        Self {
            requests: Arc::new(Mutex::new(Vec::new())),
            calls: Arc::new(AtomicUsize::new(0)),
            handler: Arc::new(handler),
            delay,
        }
    }
}

impl ApprovalTransport for RecordingTransport {
    fn request_approval<'a>(&'a self, req: BrokerApprovalRequest) -> BoxApprovalFuture<'a> {
        let requests = Arc::clone(&self.requests);
        let calls = Arc::clone(&self.calls);
        let handler = Arc::clone(&self.handler);
        let delay = self.delay;
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            let response = (handler)(&req);
            requests.lock().await.push(req);
            Ok(response)
        })
    }
}

/// 1. Concurrent JIT Re-evaluation:
///    Submit 5 concurrent `cargo test -p mod_1..5` Ask requests.
///    The mock transport grants `AllowSession(cargo test)` on #1.
///    Assert transport is called EXACTLY 1 time and all 5 requests proceed.
#[tokio::test]
async fn concurrent_jit_reevaluation_prompts_once_and_auto_approves_siblings() {
    let dir = TempDir::new().unwrap();
    let ws = dir.path().to_path_buf();
    let snapshot = PolicySnapshot::empty(ws.clone(), WorkspaceTrust::Trusted);

    let transport = Arc::new(RecordingTransport::new(Duration::from_millis(30), |req| {
        let session_rule = req
            .allowed_options
            .iter()
            .find_map(|opt| match opt {
                ApprovalOption::AllowSession { rule } => Some(rule.clone()),
                _ => None,
            })
            .expect("cargo test must offer AllowSession with safe prefix");
        assert_eq!(
            session_rule.command_prefix,
            vec![vec!["cargo".to_owned(), "test".to_owned()]]
        );
        BrokerApprovalResponse::AllowSession { rule: session_rule }
    }));

    let guard = Arc::new(ToolGuard::new(
        snapshot,
        "ses_concurrent",
        Arc::clone(&transport) as Arc<dyn ApprovalTransport>,
        None,
    ));

    let mut handles = Vec::new();
    for idx in 1..=5 {
        let guard = Arc::clone(&guard);
        let cwd = ws.clone();
        handles.push(tokio::spawn(async move {
            let ctx = ToolCallContext::new(
                "ses_concurrent",
                "bash",
                json!({ "command": format!("cargo test -p mod_{idx}") }),
                cwd,
            );
            guard.authorize(&ctx).await
        }));
    }

    for handle in handles {
        let outcome = handle.await.unwrap();
        assert!(
            matches!(outcome, AuthorizeOutcome::Proceed { .. }),
            "expected Proceed, got {outcome:?}"
        );
    }

    assert_eq!(
        transport.calls.load(Ordering::SeqCst),
        1,
        "transport must be invoked exactly once across 5 concurrent sibling requests"
    );
    assert_eq!(guard.broker().transport_invocations(), 1);
    assert_eq!(guard.session_store().read().await.list().len(), 1);
}

/// 2. High-risk No-Wildcard-Persist Blacklist:
///    `rm -rf ./tmp`, `python3 -c "print(1)"`, `curl https://example.com` (and absolute/compound
///    variants) MUST NOT emit any broad prefix `AllowAlways` option.
#[tokio::test]
async fn high_risk_blacklist_strips_allow_always_prefix_option() {
    let dir = TempDir::new().unwrap();
    let ws = dir.path().to_path_buf();
    let snapshot = PolicySnapshot::empty(ws.clone(), WorkspaceTrust::Trusted);
    let normalizer = DefaultActionNormalizer::new();
    let engine = DefaultPolicyEngine::new();
    let ctx = NormalizeContext::for_workspace(ws.clone());

    for cmd in [
        "rm -rf ./tmp",
        "/bin/rm -rf ./tmp",
        "python3 -c \"print(1)\"",
        "/usr/bin/python3 -c \"print(1)\"",
        "curl https://example.com",
        "cargo test && rm -rf ./tmp",
        "bash -c \"$UNSAFE\"",
        "git -c core.pager='sh -c id' diff",
    ] {
        let action = normalizer.normalize("bash", &json!({ "command": cmd }), &ctx);
        let eval = engine.evaluate(
            &snapshot,
            &PolicyEvalInput {
                action: action.clone(),
                mode: PermissionMode::Default,
                sandbox_mode: SandboxMode::default(),
                sandbox_active: false,
                session_rules: &[],
            },
        );
        let suggested = RuleSuggester::suggest(&action, &eval);
        assert!(
            !suggested
                .allowed_options
                .iter()
                .any(|opt| matches!(opt, ApprovalOption::AllowAlways { .. })),
            "command `{cmd}` must not offer broad prefix AllowAlways"
        );
        assert!(
            suggested
                .allowed_options
                .contains(&ApprovalOption::AllowOnce)
        );
        assert!(
            suggested
                .allowed_options
                .contains(&ApprovalOption::DenyOnce)
        );
    }

    // Verify end-to-end through ToolGuard -> BrokerApprovalRequest as well.
    let transport = Arc::new(RecordingTransport::new(Duration::ZERO, |_req| {
        BrokerApprovalResponse::DenyOnce { feedback: None }
    }));
    let guard = ToolGuard::new(
        snapshot,
        "ses_blacklist",
        Arc::clone(&transport) as Arc<dyn ApprovalTransport>,
        None,
    );
    for cmd in [
        "rm -rf ./tmp",
        "python3 -c \"print(1)\"",
        "curl https://example.com",
    ] {
        let outcome = guard
            .authorize(&ToolCallContext::new(
                "ses_blacklist",
                "bash",
                json!({ "command": cmd }),
                ws.clone(),
            ))
            .await;
        assert!(matches!(outcome, AuthorizeOutcome::Rejected { .. }));
    }

    let recorded = transport.requests.lock().await;
    assert_eq!(recorded.len(), 3);
    for req in recorded.iter() {
        assert!(
            !req.allowed_options
                .iter()
                .any(|opt| matches!(opt, ApprovalOption::AllowAlways { .. })),
            "broker request for `{:?}` must omit AllowAlways",
            req.ui_summary.command_preview
        );
    }
}

/// 3. DenyWithFeedback:
///    User denies with `"use ripgrep instead"` -> assert `AuthorizeOutcome::Rejected` preserves
///    `user_feedback: Some("use ripgrep instead")` and embeds the steering reason.
#[tokio::test]
async fn deny_with_feedback_propagates_user_guidance_and_blocks_execution() {
    let dir = TempDir::new().unwrap();
    let ws = dir.path().to_path_buf();
    let snapshot = PolicySnapshot::empty(ws.clone(), WorkspaceTrust::Trusted);

    let transport = Arc::new(RecordingTransport::new(Duration::ZERO, |_req| {
        BrokerApprovalResponse::DenyOnce {
            feedback: Some("use ripgrep instead".to_owned()),
        }
    }));
    let guard = ToolGuard::new(
        snapshot,
        "ses_feedback",
        transport as Arc<dyn ApprovalTransport>,
        None,
    );

    let outcome = guard
        .authorize(&ToolCallContext::new(
            "ses_feedback",
            "bash",
            json!({ "command": "grep -rn secret ." }),
            ws,
        ))
        .await;

    match outcome {
        AuthorizeOutcome::Rejected {
            reason,
            user_feedback,
            ..
        } => {
            assert_eq!(user_feedback.as_deref(), Some("use ripgrep instead"));
            assert!(
                reason.contains("use ripgrep instead"),
                "rejection reason should preserve feedback: {reason}"
            );
        }
        AuthorizeOutcome::Proceed { .. } => panic!("denied call must not proceed"),
    }
}

/// 4. Subagent anti-escalation & background fail-closed:
///    - Parent in `Default`/`Plan` with child requesting `BypassPermissions`/`AcceptEdits` -> clamped to parent.
///    - Foreground subagent shares parent's `ApprovalBroker` with `[Subagent: <role>]` label.
///    - Background subagent `Ask` returns `Rejected` in `< 50ms` without invoking parent transport.
#[tokio::test]
async fn subagent_cannot_escalate_and_background_fails_closed_fast() {
    let dir = TempDir::new().unwrap();
    let ws = dir.path().to_path_buf();
    let mut snapshot = PolicySnapshot::empty(ws.clone(), WorkspaceTrust::Trusted);
    snapshot.default_mode = PermissionMode::Default;

    let transport = Arc::new(RecordingTransport::new(Duration::ZERO, |_req| {
        BrokerApprovalResponse::AllowOnce
    }));
    let parent_guard = ToolGuard::new(
        snapshot,
        "ses_parent",
        Arc::clone(&transport) as Arc<dyn ApprovalTransport>,
        None,
    );

    // 4a. Foreground subagent requesting BypassPermissions under Default parent is clamped to Default.
    let mut fg_profile = SubagentProfile::foreground("reviewer", PermissionMode::BypassPermissions);
    fg_profile.requested_sandbox = SandboxMode::Unrestricted;
    fg_profile.extra_denies.push(
        CompiledRule::from_config(
            ConfigTier::RuntimeCli,
            &RuleConfig {
                id: "deny-push".into(),
                effect: PolicyDecision::Deny,
                priority: 100,
                tool: Some(StringOrVec::Single("shell_exec".into())),
                path_glob: None,
                command_prefix: vec![vec!["git".into(), "push".into()]],
                command_regex: None,
                external_directory: None,
                host_glob: None,
                mcp_server: None,
                mcp_tool: None,
                modes: Vec::new(),
                reason: Some("reviewer cannot push".into()),
            },
            None,
            Path::new("<subagent>"),
        )
        .unwrap(),
    );

    let (fg_guard, fg_scope) = parent_guard.derive_subagent(&fg_profile).await;
    assert_eq!(fg_scope.effective_mode, PermissionMode::Default);
    assert_eq!(fg_scope.agent_label, "[Subagent: reviewer]");
    assert_eq!(fg_guard.current_mode().await, PermissionMode::Default);

    // Extra deny rule blocks `git push` immediately without consulting broker.
    let push_outcome = fg_guard
        .authorize(&ToolCallContext::new(
            "ses_parent",
            "bash",
            json!({ "command": "git push origin main" }),
            ws.clone(),
        ))
        .await;
    assert!(matches!(push_outcome, AuthorizeOutcome::Rejected { .. }));
    assert_eq!(transport.calls.load(Ordering::SeqCst), 0);

    // Unmatched shell call routes to shared parent broker with `[Subagent: reviewer]` label.
    let fg_ask = fg_guard
        .authorize(&ToolCallContext::new(
            "ses_parent",
            "bash",
            json!({ "command": "cargo check" }),
            ws.clone(),
        ))
        .await;
    assert!(matches!(fg_ask, AuthorizeOutcome::Proceed { .. }));
    assert_eq!(transport.calls.load(Ordering::SeqCst), 1);
    {
        let recorded = transport.requests.lock().await;
        assert_eq!(
            recorded[0].ui_summary.agent_label.as_deref(),
            Some("[Subagent: reviewer]")
        );
    }

    // 4b. Plan parent clamps child requesting AcceptEdits back to Plan.
    parent_guard.set_mode(PermissionMode::Plan).await.unwrap();
    let edit_profile = SubagentProfile::foreground("planner-child", PermissionMode::AcceptEdits);
    let (plan_child, plan_scope) = parent_guard.derive_subagent(&edit_profile).await;
    assert_eq!(plan_scope.effective_mode, PermissionMode::Plan);
    let write_outcome = plan_child
        .authorize(&ToolCallContext::new(
            "ses_parent",
            "write",
            json!({ "path": "src/lib.rs" }),
            ws.clone(),
        ))
        .await;
    assert!(matches!(write_outcome, AuthorizeOutcome::Rejected { .. }));
    assert_eq!(transport.calls.load(Ordering::SeqCst), 1);

    // 4c. Background subagent under permissive parent is forced to DontAsk and fails closed in < 50ms.
    parent_guard
        .set_mode(PermissionMode::AcceptEdits)
        .await
        .unwrap();
    let mut bg_profile = SubagentProfile::background("bg-worker");
    bg_profile.requested_mode = PermissionMode::BypassPermissions;
    let (bg_guard, bg_scope) = parent_guard.derive_subagent(&bg_profile).await;
    assert_eq!(bg_scope.effective_mode, PermissionMode::DontAsk);

    let start = Instant::now();
    let bg_outcome = bg_guard
        .authorize(&ToolCallContext::new(
            "ses_parent",
            "bash",
            json!({ "command": "cargo test" }),
            ws,
        ))
        .await;
    let elapsed = start.elapsed();

    assert!(matches!(bg_outcome, AuthorizeOutcome::Rejected { .. }));
    assert!(
        elapsed < Duration::from_millis(50),
        "background subagent must fail closed immediately, took {elapsed:?}"
    );
    assert_eq!(
        transport.calls.load(Ordering::SeqCst),
        1,
        "background subagent must never invoke parent interactive transport"
    );
}

/// 5. Persistence across reload:
///    `AllowAlways` writes `.rpi/policy.local.toml` atomically -> rebuild fresh `PolicySnapshot`
///    from disk -> same action immediately returns `Allow` from `ConfigTier::ProjectLocal`.
#[tokio::test]
async fn allow_always_persists_atomically_and_allows_after_fresh_reload() {
    let dir = TempDir::new().unwrap();
    let ws = dir.path().to_path_buf();
    let paths = PolicyPaths {
        managed: None,
        user_global: None,
        project_shared: Some(ws.join(".rpi").join("policy.toml")),
        project_local: Some(ws.join(".rpi").join("policy.local.toml")),
    };
    let loader = FsPolicyConfigLoader::with_paths(paths.clone(), None);
    let initial_snapshot = loader
        .load(&ws, &CliPolicyArgs::default(), WorkspaceTrust::Trusted)
        .unwrap();

    assert_eq!(
        check_local_policy_gitignored(&ws),
        GitignoreStatus::NoGitignore
    );

    let transport = Arc::new(RecordingTransport::new(Duration::ZERO, |req| {
        let (rule, scope) = req
            .allowed_options
            .iter()
            .find_map(|opt| match opt {
                ApprovalOption::AllowAlways { rule, scope } => Some((rule.clone(), *scope)),
                _ => None,
            })
            .expect("cargo test must offer AllowAlways");
        assert_eq!(scope, PersistScope::ProjectLocal);
        BrokerApprovalResponse::AllowAlways { rule, scope }
    }));

    let guard = ToolGuard::new(
        initial_snapshot,
        "ses_persist",
        Arc::clone(&transport) as Arc<dyn ApprovalTransport>,
        None,
    );

    let outcome = guard
        .authorize(&ToolCallContext::new(
            "ses_persist",
            "bash",
            json!({ "command": "cargo test -p rpi-policy" }),
            ws.clone(),
        ))
        .await;
    assert!(matches!(outcome, AuthorizeOutcome::Proceed { .. }));
    assert!(ws.join(".rpi").join("policy.local.toml").is_file());

    // Simulate process restart: reload a brand-new PolicySnapshot from disk.
    let reloaded_snapshot = loader
        .load(&ws, &CliPolicyArgs::default(), WorkspaceTrust::Untrusted)
        .unwrap();
    let normalizer = DefaultActionNormalizer::new();
    let ctx = NormalizeContext::for_workspace(ws.clone());
    let action = normalizer.normalize(
        "bash",
        &json!({ "command": "cargo test --workspace" }),
        &ctx,
    );
    let eval = DefaultPolicyEngine::new().evaluate(
        &reloaded_snapshot,
        &PolicyEvalInput {
            action,
            mode: PermissionMode::Default,
            sandbox_mode: SandboxMode::default(),
            sandbox_active: false,
            session_rules: &[],
        },
    );
    assert_eq!(eval.decision, PolicyDecision::Allow);
    let matched = eval.matched_rule.expect("must match persisted local rule");
    assert_eq!(matched.tier, ConfigTier::ProjectLocal);

    // Also verify WorkspaceTrustStore + summarize_project_policy round-trip cleanly.
    std::fs::write(
        ws.join(".rpi").join("policy.toml"),
        "version = 1\n[[rules]]\nid = \"repo-allow\"\neffect = \"allow\"\ntool = \"shell_exec\"\ncommand_prefix = [[\"git\", \"status\"]]\n",
    )
    .unwrap();
    let summary = summarize_project_policy(&ws).unwrap().unwrap();
    assert_eq!(summary.allow_rules, vec!["repo-allow"]);

    let trust_store = WorkspaceTrustStore::with_path(ws.join(".rpi").join("trusted.toml"));
    assert_eq!(trust_store.trust_for(&ws), WorkspaceTrust::Untrusted);
    trust_store
        .set_trusted(&ws, WorkspaceTrust::Trusted)
        .unwrap();
    assert_eq!(trust_store.trust_for(&ws), WorkspaceTrust::Trusted);
}

/// 6. ACP contract:
///    Verify all 4 ACP decisions (`allow_once`, `allow_always`, `reject_once`, `reject_always`),
///    plus cancellation and fail-closed rejection of disallowed `allow_always` on blacklisted cmds.
#[tokio::test]
async fn acp_contract_maps_all_four_decisions_and_enforces_fail_closed() {
    let dir = TempDir::new().unwrap();
    let ws = dir.path().to_path_buf();

    // Helper to run one ACP decision through ToolGuard.
    async fn run_acp_case(
        ws: &Path,
        command: &str,
        acp_response: Value,
    ) -> (AuthorizeOutcome, Value) {
        let captured = Arc::new(Mutex::new(Value::Null));
        let captured_clone = Arc::clone(&captured);
        let adapter = AcpApprovalAdapter::from_fn(move |rpc_req| {
            let captured = Arc::clone(&captured_clone);
            let resp = acp_response.clone();
            async move {
                *captured.lock().await = rpc_req;
                Ok(resp)
            }
        });
        let snapshot = PolicySnapshot::empty(ws.to_path_buf(), WorkspaceTrust::Trusted);
        let guard = ToolGuard::new(snapshot, "ses_acp", Arc::new(adapter), None);
        let outcome = guard
            .authorize(&ToolCallContext::new(
                "ses_acp",
                "bash",
                json!({ "command": command }),
                ws.to_path_buf(),
            ))
            .await;
        let req_payload = captured.lock().await.clone();
        (outcome, req_payload)
    }

    // 6a. allow_once -> Proceed
    let (outcome, payload) = run_acp_case(
        &ws,
        "cargo check",
        json!({
            "jsonrpc": "2.0",
            "id": "1",
            "result": { "outcome": { "outcome": "selected", "optionId": "allow_once" } }
        }),
    )
    .await;
    assert_eq!(payload["method"], "session/request_permission");
    assert!(matches!(outcome, AuthorizeOutcome::Proceed { .. }));

    // 6b. allow_always -> Proceed + persists rule
    let (outcome, _) = run_acp_case(
        &ws,
        "git status",
        json!({
            "jsonrpc": "2.0",
            "id": "2",
            "result": { "outcome": { "outcome": "selected", "optionId": "allow_always" } }
        }),
    )
    .await;
    assert!(matches!(outcome, AuthorizeOutcome::Proceed { .. }));
    assert!(ws.join(".rpi").join("policy.local.toml").is_file());

    // 6c. reject_once -> Rejected (never executes)
    let (outcome, _) = run_acp_case(
        &ws,
        "cargo clippy",
        json!({
            "jsonrpc": "2.0",
            "id": "3",
            "result": {
                "outcome": { "outcome": "selected", "optionId": "reject_once" },
                "feedback": "skip clippy for now"
            }
        }),
    )
    .await;
    match outcome {
        AuthorizeOutcome::Rejected { user_feedback, .. } => {
            assert_eq!(user_feedback.as_deref(), Some("skip clippy for now"));
        }
        AuthorizeOutcome::Proceed { .. } => panic!("reject_once must not proceed"),
    }

    // 6d. reject_always -> Rejected (never executes)
    let (outcome, _) = run_acp_case(
        &ws,
        "make deploy",
        json!({
            "jsonrpc": "2.0",
            "id": "4",
            "result": { "outcome": { "outcome": "selected", "optionId": "reject_always" } }
        }),
    )
    .await;
    assert!(matches!(outcome, AuthorizeOutcome::Rejected { .. }));

    // 6e. Blacklisted command (`rm -rf ./tmp`) does NOT advertise `allow_always`, and even if a
    //     buggy/malicious ACP peer responds with `allow_always`, adapter fails closed (Rejected).
    let (outcome, payload) = run_acp_case(
        &ws,
        "rm -rf ./tmp",
        json!({
            "jsonrpc": "2.0",
            "id": "5",
            "result": { "outcome": { "outcome": "selected", "optionId": "allow_always" } }
        }),
    )
    .await;
    let options = payload["params"]["options"].as_array().unwrap();
    assert!(
        !options.iter().any(|opt| opt["optionId"] == "allow_always"),
        "ACP request for blacklisted command must not advertise allow_always"
    );
    assert!(
        matches!(outcome, AuthorizeOutcome::Rejected { .. }),
        "malicious allow_always response on blacklisted command must fail closed"
    );
}

/// 7. Managed mode switch lock:
///    `ToolGuard::set_mode(BypassPermissions)` fails with `PolicyConfigError::GovernanceLocked`
///    when Managed `disable_bypass_mode = true` (and same for `Auto` / `disable_auto_mode`).
#[tokio::test]
async fn managed_governance_locks_prevent_runtime_mode_escalation() {
    let dir = TempDir::new().unwrap();
    let ws = dir.path().to_path_buf();
    let mut snapshot = PolicySnapshot::empty(ws.clone(), WorkspaceTrust::Trusted);
    snapshot.governance = GovernancePolicy {
        disable_bypass_mode: true,
        disable_auto_mode: true,
        allow_managed_hooks_only: false,
    };

    let guard = ToolGuard::new(
        snapshot,
        "ses_locked",
        Arc::new(HeadlessTransport::new()),
        None,
    );

    let err = guard
        .set_mode(PermissionMode::BypassPermissions)
        .await
        .unwrap_err();
    assert!(matches!(err, PolicyConfigError::GovernanceLocked { .. }));
    assert_eq!(guard.current_mode().await, PermissionMode::Default);

    let err_auto = guard.set_mode(PermissionMode::Auto).await.unwrap_err();
    assert!(matches!(
        err_auto,
        PolicyConfigError::GovernanceLocked { .. }
    ));

    // Permitted mode transitions (e.g. Plan, AcceptEdits, DontAsk) still work cleanly.
    guard.set_mode(PermissionMode::AcceptEdits).await.unwrap();
    assert_eq!(guard.current_mode().await, PermissionMode::AcceptEdits);
    guard.set_mode(PermissionMode::Plan).await.unwrap();
    assert_eq!(guard.current_mode().await, PermissionMode::Plan);
}

/// Bonus: Cancellation of a queued request releases the queue without blocking subsequent requests,
/// and `HeadlessTransport` fails closed immediately.
#[tokio::test]
async fn cancelled_request_releases_queue_and_headless_fails_closed() {
    let dir = TempDir::new().unwrap();
    let ws = dir.path().to_path_buf();
    let snapshot = PolicySnapshot::empty(ws.clone(), WorkspaceTrust::Trusted);

    let headless_guard = ToolGuard::new(
        snapshot.clone(),
        "ses_headless",
        Arc::new(HeadlessTransport::new()),
        None,
    );
    let headless_outcome = headless_guard
        .authorize(&ToolCallContext::new(
            "ses_headless",
            "bash",
            json!({ "command": "cargo test" }),
            ws.clone(),
        ))
        .await;
    match headless_outcome {
        AuthorizeOutcome::Rejected { user_feedback, .. } => {
            assert!(
                user_feedback
                    .as_deref()
                    .is_some_and(|s| s.contains("headless")),
                "headless transport should provide clear feedback"
            );
        }
        AuthorizeOutcome::Proceed { .. } => panic!("headless transport must fail closed"),
    }

    // Cancellation while waiting for transport.
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let slow_transport = Arc::new(RecordingTransport::new(Duration::from_secs(5), |_| {
        BrokerApprovalResponse::AllowOnce
    }));
    let cancel_guard = Arc::new(ToolGuard::new(
        snapshot,
        "ses_cancel",
        slow_transport as Arc<dyn ApprovalTransport>,
        None,
    ));

    let guard_clone = Arc::clone(&cancel_guard);
    let ws_clone = ws.clone();
    let task = tokio::spawn(async move {
        let ctx = ToolCallContext::new(
            "ses_cancel",
            "bash",
            json!({ "command": "cargo test" }),
            ws_clone,
        )
        .with_cancel(cancel_rx);
        guard_clone.authorize(&ctx).await
    });

    tokio::time::sleep(Duration::from_millis(20)).await;
    cancel_tx.send(true).unwrap();

    let outcome = tokio::time::timeout(Duration::from_millis(500), task)
        .await
        .expect("cancelled approval must resolve promptly")
        .unwrap();
    assert!(matches!(outcome, AuthorizeOutcome::Rejected { .. }));
}
