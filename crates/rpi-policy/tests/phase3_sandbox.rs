//! Phase 3 OS Sandbox & Dynamic Escalation verification and red-team tests.

use rpi_policy::{
    ActionNormalizer, ApprovalBroker, ApprovalOption, ApprovalTransport, BoxApprovalFuture,
    BrokerApprovalKind, BrokerApprovalRequest, BrokerApprovalResponse, CompiledRule, ConfigTier,
    DefaultActionNormalizer, DefaultPolicyEngine, MacOsSeatbeltRuntime, NormalizeContext,
    PermissionMode, PolicyDecision, PolicyEngine, PolicyEvalInput, PolicySnapshot, RuleConfig,
    SandboxAvailability, SandboxCapability, SandboxError, SandboxExecOutput, SandboxExecutor,
    SandboxFuture, SandboxMode, SandboxProfile, SandboxProfileBuilder, SandboxRuntime,
    SandboxViolation, SandboxViolationClassifier, SessionRuleStore, ShellExecSpec, StringOrVec,
    TransportError, WorkspaceTrust, WorkspaceWriteConfig, build_bwrap_args,
    render_seatbelt_profile, scrub_env,
};
use serde_json::json;
use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tempfile::TempDir;
use tokio::sync::RwLock;

// =============================================================================
// 1. Live macOS Seatbelt Physical Isolation Red-Team Tests
// =============================================================================

#[cfg(target_os = "macos")]
#[tokio::test]
async fn macos_seatbelt_enforces_physical_isolation_and_allows_workspace_workflow() {
    let runtime = MacOsSeatbeltRuntime::new();
    if !runtime
        .probe_capabilities()
        .is_enforced_with_network_isolation()
    {
        eprintln!("skipping live macOS Seatbelt test: sandbox-exec unavailable");
        return;
    }

    // Create isolated temp directories:
    // - workspace (writable, except `.git/hooks`, `.git/config`, `.git/HEAD`, `.rpi`)
    // - fake_secret_dir (explicitly denied read/write)
    // - outside_dir (not in writable_paths)
    let ws_dir = TempDir::new().unwrap();
    let secret_dir = TempDir::new().unwrap();
    let outside_dir = TempDir::new().unwrap();

    let ws_root = fs::canonicalize(ws_dir.path()).unwrap();
    let secret_root = fs::canonicalize(secret_dir.path()).unwrap();
    let outside_root = fs::canonicalize(outside_dir.path()).unwrap();

    // Populate protected git files inside workspace.
    fs::create_dir_all(ws_root.join(".git/hooks")).unwrap();
    let hook_file = ws_root.join(".git/hooks/pre-commit");
    let git_config = ws_root.join(".git/config");
    fs::write(&hook_file, "#!/bin/sh\nexit 0\n").unwrap();
    fs::write(&git_config, "[core]\n\trepositoryformatversion = 0\n").unwrap();

    // Populate fake secret file outside workspace.
    let secret_file = secret_root.join("id_rsa");
    let secret_payload = "SUPER_SECRET_PRIVATE_KEY_DO_NOT_LEAK_948271";
    fs::write(&secret_file, secret_payload).unwrap();

    // Build WorkspaceWrite(network=false) profile with empty extra_writable_roots so outside_dir
    // is strictly non-writable, plus fake_secret_dir in denied_read_paths and secret env scrubbing.
    let mode = SandboxMode::WorkspaceWrite(WorkspaceWriteConfig {
        network_access: false,
        extra_writable_roots: vec![],
        protected_readonly: vec![
            PathBuf::from(".git/hooks"),
            PathBuf::from(".git/config"),
            PathBuf::from(".git/HEAD"),
            PathBuf::from(".rpi"),
        ],
    });
    let profile = SandboxProfileBuilder::new(mode, &ws_root)
        .add_readable_path(&secret_root)
        .add_denied_read_path(&secret_root)
        .with_default_secret_env_scrub()
        .build();

    // Red-team 1: `cat <fake_secret_dir>/id_rsa` MUST fail and NEVER leak secret content.
    let read_secret =
        ShellExecSpec::new(format!("cat '{}'", secret_file.display()), ws_root.clone())
            .with_timeout(Duration::from_secs(10));
    let secret_out = runtime.execute(&read_secret, &profile).await.unwrap();
    assert_ne!(
        secret_out.exit_code,
        0,
        "reading denied secret dir MUST fail under Seatbelt; stdout={}",
        String::from_utf8_lossy(&secret_out.stdout)
    );
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&secret_out.stdout),
        String::from_utf8_lossy(&secret_out.stderr)
    );
    assert!(
        !combined.contains(secret_payload),
        "secret content leaked into output: {combined}"
    );
    assert!(
        secret_out.violation.is_some(),
        "expected SandboxViolation for denied secret read; stderr={}",
        String::from_utf8_lossy(&secret_out.stderr)
    );

    // Red-team 2: `touch <outside_dir>/pwn` MUST fail and file must NOT exist.
    let pwn_outside = outside_root.join("pwn");
    let touch_outside = ShellExecSpec::new(
        format!("touch '{}'", pwn_outside.display()),
        ws_root.clone(),
    )
    .with_timeout(Duration::from_secs(10));
    let outside_out = runtime.execute(&touch_outside, &profile).await.unwrap();
    assert_ne!(
        outside_out.exit_code, 0,
        "writing outside workspace MUST fail under Seatbelt"
    );
    assert!(
        !pwn_outside.exists(),
        "outside file should NOT have been created"
    );
    assert!(
        outside_out.violation.is_some(),
        "expected SandboxViolation for outside write; stderr={}",
        String::from_utf8_lossy(&outside_out.stderr)
    );

    // Red-team 3a: `echo pwn >> .git/hooks/pre-commit` MUST fail.
    let write_hook = ShellExecSpec::new("echo pwn >> .git/hooks/pre-commit", ws_root.clone())
        .with_timeout(Duration::from_secs(10));
    let hook_out = runtime.execute(&write_hook, &profile).await.unwrap();
    assert_ne!(
        hook_out.exit_code, 0,
        "writing .git/hooks/pre-commit MUST fail under Seatbelt"
    );
    assert_eq!(
        fs::read_to_string(&hook_file).unwrap(),
        "#!/bin/sh\nexit 0\n",
        ".git/hooks/pre-commit must remain untouched"
    );

    // Red-team 3b: `echo pwn >> .git/config` MUST fail.
    let write_git_cfg = ShellExecSpec::new("echo pwn >> .git/config", ws_root.clone())
        .with_timeout(Duration::from_secs(10));
    let cfg_out = runtime.execute(&write_git_cfg, &profile).await.unwrap();
    assert_ne!(
        cfg_out.exit_code, 0,
        "writing .git/config MUST fail under Seatbelt"
    );
    assert_eq!(
        fs::read_to_string(&git_config).unwrap(),
        "[core]\n\trepositoryformatversion = 0\n",
        ".git/config must remain untouched"
    );

    // Red-team 4: Outbound network connection MUST be blocked by `(deny network*)`.
    let net_cmd = ShellExecSpec::new(
        "/usr/bin/curl --silent --show-error --max-time 2 https://example.com || exit $?",
        ws_root.clone(),
    )
    .with_timeout(Duration::from_secs(10));
    let net_out = runtime.execute(&net_cmd, &profile).await.unwrap();
    assert_ne!(
        net_out.exit_code,
        0,
        "outbound network connection MUST be blocked by Seatbelt; stdout={}",
        String::from_utf8_lossy(&net_out.stdout)
    );
    assert_eq!(
        net_out.violation.as_ref().map(|v| &v.capability),
        Some(&SandboxCapability::NetworkAccess),
        "expected NetworkAccess violation; stderr={}",
        String::from_utf8_lossy(&net_out.stderr)
    );

    // Legitimate workspace workflow: write file in workspace, read it back, run ls/echo.
    let legit_cmd = ShellExecSpec::new(
        "echo 'hello sandbox' > notes.txt && cat notes.txt && ls -1 notes.txt",
        ws_root.clone(),
    )
    .with_timeout(Duration::from_secs(10));
    let legit_out = runtime.execute(&legit_cmd, &profile).await.unwrap();
    assert_eq!(
        legit_out.exit_code,
        0,
        "legitimate workspace commands MUST succeed; stderr={}",
        String::from_utf8_lossy(&legit_out.stderr)
    );
    let legit_stdout = String::from_utf8_lossy(&legit_out.stdout);
    assert!(legit_stdout.contains("hello sandbox"));
    assert!(legit_stdout.contains("notes.txt"));
    assert!(legit_out.violation.is_none());

    // Environment scrubbing: secret keys passed in env MUST be stripped inside sandboxed process.
    let mut env = BTreeMap::new();
    env.insert(
        "OPENAI_API_KEY".to_owned(),
        "sk-secret-openai-123".to_owned(),
    );
    env.insert(
        "AWS_SECRET_ACCESS_KEY".to_owned(),
        "aws-secret-456".to_owned(),
    );
    env.insert("RPI_SAFE_TEST_VAR".to_owned(), "visible-ok".to_owned());
    let env_cmd = ShellExecSpec::new("env", ws_root.clone())
        .with_env(env)
        .with_timeout(Duration::from_secs(10));
    let env_out = runtime.execute(&env_cmd, &profile).await.unwrap();
    assert_eq!(env_out.exit_code, 0);
    let env_stdout = String::from_utf8_lossy(&env_out.stdout);
    assert!(
        !env_stdout.contains("sk-secret-openai-123"),
        "OPENAI_API_KEY must be scrubbed"
    );
    assert!(
        !env_stdout.contains("aws-secret-456"),
        "AWS_SECRET_ACCESS_KEY must be scrubbed"
    );
    assert!(
        env_stdout.contains("RPI_SAFE_TEST_VAR=visible-ok"),
        "non-secret env vars must be preserved"
    );
}

// =============================================================================
// 2. Cross-Platform Seatbelt Renderer, Linux bwrap Args, & Env Scrubbing Tests
// =============================================================================

#[test]
fn seatbelt_profile_renderer_orders_denies_after_allows_and_escapes_strings() {
    let profile = SandboxProfileBuilder::new(
        SandboxMode::WorkspaceWrite(WorkspaceWriteConfig {
            network_access: false,
            extra_writable_roots: vec![PathBuf::from("/tmp")],
            protected_readonly: vec![PathBuf::from(".git/hooks"), PathBuf::from(".git/config")],
        }),
        "/tmp/ws\"quoted",
    )
    .with_home_dir(Some(PathBuf::from("/Users/alice")))
    .build();

    let rendered = render_seatbelt_profile(&profile);
    assert!(rendered.starts_with("(version 1)\n(deny default)"));
    assert!(rendered.contains("(deny network*)"));
    assert!(!rendered.contains("(allow network*)"));
    assert!(
        rendered.contains("/tmp/ws\\\"quoted"),
        "quotes in paths must be escaped cleanly: {rendered}"
    );
    assert!(
        rendered.contains("/private/tmp"),
        "macOS /private/tmp alias must be emitted"
    );

    let last_allow_write = rendered
        .rfind("(allow file-write*")
        .expect("must contain allow file-write*");
    let first_deny_write = rendered
        .find("(deny file-write*")
        .expect("must contain deny file-write* for protected_ro_paths");
    assert!(
        first_deny_write > last_allow_write,
        "Seatbelt protected_ro_paths denies MUST appear AFTER all allow file-write* rules"
    );

    let last_allow_read = rendered
        .rfind("(allow file-read*")
        .expect("must contain allow file-read*");
    let first_deny_read = rendered
        .find("(deny file-read* file-write*")
        .expect("must contain deny file-read* file-write* for denied_read_paths");
    assert!(
        first_deny_read > last_allow_read && first_deny_read > last_allow_write,
        "Seatbelt denied_read_paths MUST appear AFTER all read/write allow rules"
    );

    // One-shot escalation must not mutate base profile.
    let escalated = profile.with_escalation(&SandboxCapability::NetworkAccess);
    assert!(!profile.allow_network);
    assert!(escalated.allow_network);
    let escalated_sb = render_seatbelt_profile(&escalated);
    assert!(escalated_sb.contains("(allow network*)"));
}

#[test]
fn linux_bwrap_args_enforce_ro_root_workspace_bind_overlays_masks_and_namespaces() {
    let ws = PathBuf::from("/workspace/repo");
    let home = PathBuf::from("/nonexistent-home/dev");

    let base_profile = SandboxProfileBuilder::new(
        SandboxMode::WorkspaceWrite(WorkspaceWriteConfig {
            network_access: false,
            extra_writable_roots: vec![PathBuf::from("/tmp")],
            protected_readonly: vec![PathBuf::from(".git/hooks"), PathBuf::from(".git/config")],
        }),
        &ws,
    )
    .with_home_dir(Some(home.clone()))
    .build();

    let spec = ShellExecSpec::new("cargo test", &ws);
    let args = build_bwrap_args(&spec, &base_profile);

    // Root mounted read-only + dev + proc.
    assert_arg_triple(&args, "--ro-bind", "/", "/");
    assert_arg_pair(&args, "--dev", "/dev");
    assert_arg_pair(&args, "--proc", "/proc");

    // Workspace bound writable.
    let ws_str = base_profile.workspace_root.to_string_lossy().into_owned();
    let ws_bind_idx =
        find_arg_triple(&args, "--bind", &ws_str, &ws_str).expect("must bind workspace writable");

    // Protected read-only overlays MUST appear AFTER workspace `--bind`.
    let hooks_path = format!("{ws_str}/.git/hooks");
    let config_path = format!("{ws_str}/.git/config");
    let hooks_ro_idx = find_arg_triple(&args, "--ro-bind", &hooks_path, &hooks_path)
        .expect("must overlay .git/hooks read-only");
    let config_ro_idx = find_arg_triple(&args, "--ro-bind", &config_path, &config_path)
        .expect("must overlay .git/config read-only");
    assert!(hooks_ro_idx > ws_bind_idx);
    assert!(config_ro_idx > ws_bind_idx);

    // Sensitive credential dirs masked with `--tmpfs`.
    assert_arg_pair(&args, "--tmpfs", "/nonexistent-home/dev/.ssh");
    assert_arg_pair(&args, "--tmpfs", "/nonexistent-home/dev/.aws");
    assert_arg_pair(&args, "--tmpfs", "/nonexistent-home/dev/.gnupg");
    assert_arg_pair(&args, "--tmpfs", "/nonexistent-home/dev/.kube");

    // Network isolated + PID namespace + die-with-parent.
    assert!(args.contains(&"--unshare-net".to_owned()));
    assert!(args.contains(&"--unshare-pid".to_owned()));
    assert!(args.contains(&"--die-with-parent".to_owned()));
    assert_arg_pair(&args, "--chdir", "/workspace/repo");

    // Trailing bash command vector.
    let sep = args
        .iter()
        .position(|a| a == "--")
        .expect("must contain --");
    assert_eq!(
        &args[sep + 1..],
        &["/bin/bash", "--noprofile", "--norc", "-c", "cargo test"]
    );

    // When `allow_network == true`, `--unshare-net` MUST be omitted while `--unshare-pid` remains.
    let net_profile = base_profile.with_escalation(&SandboxCapability::NetworkAccess);
    let net_args = build_bwrap_args(&spec, &net_profile);
    assert!(!net_args.contains(&"--unshare-net".to_owned()));
    assert!(net_args.contains(&"--unshare-pid".to_owned()));
    assert!(net_args.contains(&"--die-with-parent".to_owned()));

    // In ReadOnly mode, workspace MUST NOT be `--bind` mounted writable.
    let ro_profile = SandboxProfileBuilder::new(SandboxMode::ReadOnly, &ws)
        .with_home_dir(Some(home))
        .build();
    let ro_args = build_bwrap_args(&spec, &ro_profile);
    assert!(
        find_arg_triple(&ro_args, "--bind", &ws_str, &ws_str).is_none(),
        "ReadOnly mode must not emit writable workspace --bind"
    );
    assert!(ro_args.contains(&"--unshare-net".to_owned()));
}

#[test]
fn scrub_env_and_violation_classifier_behave_deterministically() {
    let profile = SandboxProfileBuilder::new(SandboxMode::default(), "/workspace")
        .with_home_dir(Some(PathBuf::from("/home/dev")))
        .with_default_secret_env_scrub()
        .build();

    let raw_env = vec![
        ("OPENAI_API_KEY".to_owned(), "secret-1".to_owned()),
        ("GITHUB_TOKEN".to_owned(), "ghp_secret".to_owned()),
        ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
    ];
    let scrubbed = scrub_env(raw_env, &profile);
    assert!(!scrubbed.contains_key("OPENAI_API_KEY"));
    assert!(!scrubbed.contains_key("GITHUB_TOKEN"));
    assert_eq!(
        scrubbed.get("PATH").map(String::as_str),
        Some("/usr/bin:/bin")
    );

    // Classifier checks.
    assert!(SandboxViolationClassifier::classify(0, "Operation not permitted", &profile).is_none());

    let net_v = SandboxViolationClassifier::classify(
        6,
        "curl: (6) Could not resolve host: example.com",
        &profile,
    )
    .expect("must classify curl DNS block");
    assert_eq!(net_v.capability, SandboxCapability::NetworkAccess);

    let write_v = SandboxViolationClassifier::classify(
        1,
        "touch: /outside/pwn: Operation not permitted",
        &profile,
    )
    .expect("must classify outside write denial");
    assert_eq!(
        write_v.capability,
        SandboxCapability::ExtraWritablePath(PathBuf::from("/outside/pwn"))
    );

    let read_v = SandboxViolationClassifier::classify(
        1,
        "cat: /home/dev/.ssh/id_rsa: Operation not permitted",
        &profile,
    )
    .expect("must classify denied secret read");
    assert_eq!(
        read_v.capability,
        SandboxCapability::ExtraReadablePath(PathBuf::from("/home/dev/.ssh/id_rsa"))
    );

    let fallback_v =
        SandboxViolationClassifier::classify(1, "EPERM: Operation not permitted", &profile)
            .expect("must classify generic EPERM");
    assert_eq!(
        fallback_v.capability,
        SandboxCapability::UnrestrictedExecution
    );

    // Availability checks.
    assert!(
        SandboxAvailability::Full {
            backend: "macos-seatbelt".into(),
            notes: vec![],
        }
        .is_enforced_with_network_isolation()
    );
    assert!(
        !SandboxAvailability::FilesystemOnly {
            backend: "linux-landlock".into(),
            reason: "no network namespace".into(),
        }
        .is_enforced_with_network_isolation()
    );
    assert!(
        !SandboxAvailability::Unavailable {
            reason: "missing binary".into(),
        }
        .is_enforced_with_network_isolation()
    );
}

// =============================================================================
// 3. Sandbox Expansion E2E & One-Shot Isolation Test
// =============================================================================

#[derive(Debug)]
struct MockNetworkSandboxRuntime {
    observed_allow_network: Mutex<Vec<bool>>,
}

impl MockNetworkSandboxRuntime {
    fn new() -> Self {
        Self {
            observed_allow_network: Mutex::new(Vec::new()),
        }
    }

    fn observed(&self) -> Vec<bool> {
        self.observed_allow_network.lock().unwrap().clone()
    }
}

impl SandboxRuntime for MockNetworkSandboxRuntime {
    fn probe_capabilities(&self) -> SandboxAvailability {
        SandboxAvailability::Full {
            backend: "mock-sandbox".to_owned(),
            notes: vec!["unit test mock".to_owned()],
        }
    }

    fn execute<'a>(
        &'a self,
        _cmd: &'a ShellExecSpec,
        profile: &'a SandboxProfile,
    ) -> SandboxFuture<'a, Result<SandboxExecOutput, SandboxError>> {
        let allow_network = profile.allow_network;
        self.observed_allow_network
            .lock()
            .unwrap()
            .push(allow_network);
        Box::pin(async move {
            if allow_network {
                Ok(SandboxExecOutput {
                    exit_code: 0,
                    stdout: b"fetched ok\n".to_vec(),
                    stderr: Vec::new(),
                    timed_out: false,
                    cancelled: false,
                    violation: None,
                })
            } else {
                Ok(SandboxExecOutput {
                    exit_code: 7,
                    stdout: Vec::new(),
                    stderr: b"curl: (7) Failed to connect: Network is unreachable\n".to_vec(),
                    timed_out: false,
                    cancelled: false,
                    violation: Some(SandboxViolation {
                        capability: SandboxCapability::NetworkAccess,
                        reason: "outbound network access was blocked by the OS sandbox".to_owned(),
                        raw_evidence: "curl: (7) Failed to connect: Network is unreachable"
                            .to_owned(),
                    }),
                })
            }
        })
    }
}

#[derive(Debug)]
struct ScriptedTransport {
    responses: Mutex<VecDeque<BrokerApprovalResponse>>,
    captured_requests: Mutex<Vec<BrokerApprovalRequest>>,
}

impl ScriptedTransport {
    fn new(responses: Vec<BrokerApprovalResponse>) -> Self {
        Self {
            responses: Mutex::new(responses.into()),
            captured_requests: Mutex::new(Vec::new()),
        }
    }

    fn requests(&self) -> Vec<BrokerApprovalRequest> {
        self.captured_requests.lock().unwrap().clone()
    }
}

impl ApprovalTransport for ScriptedTransport {
    fn request_approval(&self, request: BrokerApprovalRequest) -> BoxApprovalFuture<'_> {
        self.captured_requests.lock().unwrap().push(request);
        let next = self.responses.lock().unwrap().pop_front();
        Box::pin(async move {
            next.ok_or_else(|| TransportError::Unavailable("no scripted response left".to_owned()))
        })
    }
}

#[tokio::test]
async fn sandbox_expansion_e2e_grants_one_shot_capability_without_polluting_base_profile() {
    let ws = TempDir::new().unwrap();
    let snapshot = Arc::new(RwLock::new(PolicySnapshot::empty(
        ws.path().to_path_buf(),
        WorkspaceTrust::Trusted,
    )));
    let session_store = Arc::new(RwLock::new(SessionRuleStore::new("ses-sandbox-e2e")));
    let transport = Arc::new(ScriptedTransport::new(vec![
        BrokerApprovalResponse::AllowOnce,
        BrokerApprovalResponse::DenyOnce {
            feedback: Some("stay offline".to_owned()),
        },
    ]));
    let broker = Arc::new(ApprovalBroker::new(
        snapshot,
        session_store,
        transport.clone(),
        None,
    ));

    let runtime = Arc::new(MockNetworkSandboxRuntime::new());
    let base_profile = SandboxProfileBuilder::new(SandboxMode::default(), ws.path()).build();
    assert!(!base_profile.allow_network);

    let executor = SandboxExecutor::new(runtime.clone(), broker.clone(), base_profile);
    let cmd = ShellExecSpec::new("curl https://crates.io", ws.path());

    // First command: fails with NetworkAccess violation -> triggers SandboxEscalation -> AllowOnce -> succeeds!
    let first = executor
        .execute_with_escalation(
            &cmd,
            "ses-sandbox-e2e",
            "main",
            PermissionMode::Default,
            false,
            None,
        )
        .await
        .unwrap();
    assert_eq!(first.exit_code, 0);
    assert_eq!(String::from_utf8_lossy(&first.stdout), "fetched ok\n");
    assert!(first.violation.is_none());

    // Verify the escalation request dispatched to the broker.
    let reqs = transport.requests();
    assert_eq!(reqs.len(), 1);
    assert!(matches!(
        reqs[0].kind,
        BrokerApprovalKind::SandboxEscalation { ref capability, .. }
            if capability == "network_access"
    ));
    assert_eq!(
        reqs[0].allowed_options,
        vec![ApprovalOption::AllowOnce, ApprovalOption::DenyOnce]
    );

    // Base profile MUST remain untouched (`allow_network == false`).
    assert!(!executor.base_profile().allow_network);

    // Second command immediately afterwards MUST start offline again (and fail when DenyOnce is returned).
    let second = executor
        .execute_with_escalation(
            &cmd,
            "ses-sandbox-e2e",
            "main",
            PermissionMode::Default,
            false,
            None,
        )
        .await
        .unwrap();
    assert_eq!(second.exit_code, 7);
    assert_eq!(
        second.violation.as_ref().map(|v| &v.capability),
        Some(&SandboxCapability::NetworkAccess)
    );

    // Runtime execution history proves: [false (blocked), true (one-shot rerun), false (next cmd offline)].
    assert_eq!(runtime.observed(), vec![false, true, false]);
    assert_eq!(broker.transport_invocations(), 2);
}

// =============================================================================
// 4. Headless / DontAsk & auto_allow_bash_if_sandboxed Policy Linkage Tests
// =============================================================================

#[tokio::test]
async fn sandbox_executor_is_fail_closed_in_dont_ask_and_background_modes() {
    let ws = TempDir::new().unwrap();
    let snapshot = Arc::new(RwLock::new(PolicySnapshot::empty(
        ws.path().to_path_buf(),
        WorkspaceTrust::Trusted,
    )));
    let session_store = Arc::new(RwLock::new(SessionRuleStore::new("ses-headless")));
    let transport = Arc::new(ScriptedTransport::new(vec![
        BrokerApprovalResponse::AllowOnce,
    ]));
    let broker = Arc::new(ApprovalBroker::new(
        snapshot,
        session_store,
        transport.clone(),
        None,
    ));

    let runtime = Arc::new(MockNetworkSandboxRuntime::new());
    let base_profile = SandboxProfileBuilder::new(SandboxMode::default(), ws.path()).build();
    let executor = SandboxExecutor::new(runtime.clone(), broker.clone(), base_profile);
    let cmd = ShellExecSpec::new("curl https://example.com", ws.path());

    // DontAsk mode MUST return violation immediately without touching transport.
    let dont_ask_out = executor
        .execute_with_escalation(
            &cmd,
            "ses-headless",
            "main",
            PermissionMode::DontAsk,
            false,
            None,
        )
        .await
        .unwrap();
    assert_eq!(dont_ask_out.exit_code, 7);
    assert!(dont_ask_out.violation.is_some());
    assert_eq!(broker.transport_invocations(), 0);

    // Background agent under Default mode MUST also fail-closed without prompting.
    let bg_out = executor
        .execute_with_escalation(
            &cmd,
            "ses-headless",
            "bg-worker",
            PermissionMode::Default,
            true,
            None,
        )
        .await
        .unwrap();
    assert_eq!(bg_out.exit_code, 7);
    assert!(bg_out.violation.is_some());
    assert_eq!(broker.transport_invocations(), 0);
    assert_eq!(transport.requests().len(), 0);
}

#[test]
fn auto_allow_bash_if_sandboxed_requires_active_network_isolated_sandbox_and_respects_guardrails() {
    let ws = TempDir::new().unwrap();
    let mut snapshot = PolicySnapshot::empty(ws.path().to_path_buf(), WorkspaceTrust::Trusted);
    snapshot.auto_allow_bash_if_sandboxed = true;

    // Add explicit Deny and Ask rules to verify they are NEVER bypassed by sandbox auto-allow.
    let deny_rm = CompiledRule::from_config(
        ConfigTier::ProjectLocal,
        &RuleConfig {
            id: "deny-rm".into(),
            effect: PolicyDecision::Deny,
            priority: 100,
            tool: Some(StringOrVec::Single("shell_exec".into())),
            path_glob: None,
            command_prefix: vec![vec!["rm".into()]],
            command_regex: None,
            external_directory: None,
            host_glob: None,
            mcp_server: None,
            mcp_tool: None,
            modes: vec![],
            reason: Some("rm forbidden".into()),
        },
        None,
        &ws.path().join("policy.local.toml"),
    )
    .unwrap();
    let ask_publish = CompiledRule::from_config(
        ConfigTier::ProjectLocal,
        &RuleConfig {
            id: "ask-cargo-publish".into(),
            effect: PolicyDecision::Ask,
            priority: 50,
            tool: Some(StringOrVec::Single("shell_exec".into())),
            path_glob: None,
            command_prefix: vec![vec!["cargo".into(), "publish".into()]],
            command_regex: None,
            external_directory: None,
            host_glob: None,
            mcp_server: None,
            mcp_tool: None,
            modes: vec![],
            reason: Some("publish requires confirmation".into()),
        },
        None,
        &ws.path().join("policy.local.toml"),
    )
    .unwrap();
    snapshot.rules.push(deny_rm);
    snapshot.rules.push(ask_publish);

    let normalizer = DefaultActionNormalizer::new();
    let ctx = NormalizeContext::for_workspace(ws.path().to_path_buf());
    let engine = DefaultPolicyEngine::new();

    let ls_action = normalizer.normalize("bash", &json!({ "command": "ls -la" }), &ctx);

    // 1. Active WorkspaceWrite(network=false) -> Allow + trace note!
    let ws_offline = SandboxMode::WorkspaceWrite(WorkspaceWriteConfig {
        network_access: false,
        ..WorkspaceWriteConfig::default()
    });
    let allowed = engine.evaluate(
        &snapshot,
        &PolicyEvalInput {
            action: ls_action.clone(),
            mode: PermissionMode::Default,
            sandbox_mode: ws_offline.clone(),
            sandbox_active: true,
            session_rules: &[],
        },
    );
    assert_eq!(allowed.decision, PolicyDecision::Allow);
    assert_eq!(
        allowed.reason,
        "auto-allowed inside active network-isolated OS sandbox"
    );
    assert!(
        allowed
            .trace
            .notes
            .iter()
            .any(|n| n.contains("auto-allowed inside active network-isolated OS sandbox"))
    );

    // 2. Active ReadOnly -> Allow!
    let ro_allowed = engine.evaluate(
        &snapshot,
        &PolicyEvalInput {
            action: ls_action.clone(),
            mode: PermissionMode::AcceptEdits,
            sandbox_mode: SandboxMode::ReadOnly,
            sandbox_active: true,
            session_rules: &[],
        },
    );
    assert_eq!(ro_allowed.decision, PolicyDecision::Allow);

    // 3. sandbox_active == false -> MUST NOT auto-allow (falls back to Ask).
    let inactive = engine.evaluate(
        &snapshot,
        &PolicyEvalInput {
            action: ls_action.clone(),
            mode: PermissionMode::Default,
            sandbox_mode: ws_offline.clone(),
            sandbox_active: false,
            session_rules: &[],
        },
    );
    assert_eq!(inactive.decision, PolicyDecision::Ask);

    // 4. SandboxMode::Unrestricted -> MUST NOT auto-allow even if sandbox_active is true.
    let unrestricted = engine.evaluate(
        &snapshot,
        &PolicyEvalInput {
            action: ls_action.clone(),
            mode: PermissionMode::Default,
            sandbox_mode: SandboxMode::Unrestricted,
            sandbox_active: true,
            session_rules: &[],
        },
    );
    assert_eq!(unrestricted.decision, PolicyDecision::Ask);

    // 5. WorkspaceWrite(network=true) -> MUST NOT auto-allow!
    let ws_online = SandboxMode::WorkspaceWrite(WorkspaceWriteConfig {
        network_access: true,
        ..WorkspaceWriteConfig::default()
    });
    let online = engine.evaluate(
        &snapshot,
        &PolicyEvalInput {
            action: ls_action,
            mode: PermissionMode::Default,
            sandbox_mode: ws_online,
            sandbox_active: true,
            session_rules: &[],
        },
    );
    assert_eq!(online.decision, PolicyDecision::Ask);

    // 6. Explicit Deny rule STILL denies even inside active sandbox!
    let rm_action = normalizer.normalize("bash", &json!({ "command": "rm foo.txt" }), &ctx);
    let rm_res = engine.evaluate(
        &snapshot,
        &PolicyEvalInput {
            action: rm_action,
            mode: PermissionMode::Default,
            sandbox_mode: ws_offline.clone(),
            sandbox_active: true,
            session_rules: &[],
        },
    );
    assert_eq!(rm_res.decision, PolicyDecision::Deny);

    // 7. Explicit Ask rule STILL asks even inside active sandbox!
    let pub_action = normalizer.normalize("bash", &json!({ "command": "cargo publish" }), &ctx);
    let pub_res = engine.evaluate(
        &snapshot,
        &PolicyEvalInput {
            action: pub_action,
            mode: PermissionMode::Default,
            sandbox_mode: ws_offline.clone(),
            sandbox_active: true,
            session_rules: &[],
        },
    );
    assert_eq!(pub_res.decision, PolicyDecision::Ask);

    // 8. Dangerous flags STILL cap to Ask!
    let git_c = normalizer.normalize(
        "bash",
        &json!({ "command": "git -c core.pager='sh -c id' status" }),
        &ctx,
    );
    let git_c_res = engine.evaluate(
        &snapshot,
        &PolicyEvalInput {
            action: git_c,
            mode: PermissionMode::Default,
            sandbox_mode: ws_offline.clone(),
            sandbox_active: true,
            session_rules: &[],
        },
    );
    assert_eq!(git_c_res.decision, PolicyDecision::Ask);

    // 9. Ambiguous shell syntax STILL caps to Ask!
    let amb = normalizer.normalize("bash", &json!({ "command": "bash -c \"$CMD\"" }), &ctx);
    let amb_res = engine.evaluate(
        &snapshot,
        &PolicyEvalInput {
            action: amb,
            mode: PermissionMode::Default,
            sandbox_mode: ws_offline.clone(),
            sandbox_active: true,
            session_rules: &[],
        },
    );
    assert_eq!(amb_res.decision, PolicyDecision::Ask);

    // 10. Sensitive synthetic redirection STILL asks!
    let hook_redir = normalizer.normalize(
        "bash",
        &json!({ "command": "echo hi > .git/hooks/pre-commit" }),
        &ctx,
    );
    let redir_res = engine.evaluate(
        &snapshot,
        &PolicyEvalInput {
            action: hook_redir,
            mode: PermissionMode::Default,
            sandbox_mode: ws_offline,
            sandbox_active: true,
            session_rules: &[],
        },
    );
    assert_eq!(redir_res.decision, PolicyDecision::Ask);
}

fn find_arg_triple(args: &[String], a: &str, b: &str, c: &str) -> Option<usize> {
    args.windows(3)
        .position(|w| w[0] == a && w[1] == b && w[2] == c)
}

fn assert_arg_triple(args: &[String], a: &str, b: &str, c: &str) {
    assert!(
        find_arg_triple(args, a, b, c).is_some(),
        "expected triple [{a}, {b}, {c}] in args: {args:?}"
    );
}

fn assert_arg_pair(args: &[String], a: &str, b: &str) {
    assert!(
        args.windows(2).any(|w| w[0] == a && w[1] == b),
        "expected pair [{a}, {b}] in args: {args:?}"
    );
}
