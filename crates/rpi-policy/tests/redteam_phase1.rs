//! Phase 1 Red-Team Security Regression Test Suite.
//!
//! Validates every security invariant and attack vector defined in
//! `docs/permission-approval/plans/plan-01-policy-engine.md` §4:
//! 1. Config precedence (Managed Deny > Local/CLI Allow & Bypass; same-tier Ask > Allow)
//! 2. Repo poisoning (Untrusted workspace strips ProjectShared Allow/hooks/relaxations, keeps Deny)
//! 3. Path traversal & symlink escapes (src/../../.env, symlink to ~/.ssh/id_rsa, parent symlink
//!    outside workspace for non-existent file, symlink+`..`, dangling symlink, sibling prefix `/repo-evil`)
//! 4. Shell bypass matrix (chaining, command substitution, backticks, process substitution,
//!    output redirection to `.git/hooks`, wrapper stripping, static & dynamic nested shells,
//!    eval/source/xargs, dangerous flags on git/find/tar/sed/awk, control flow blocks)
//! 5. MCP hint spoofing (untrusted server lying `read_only_hint = true`)
//! 6. Resilience / DoS (huge malformed commands, deeply nested subshells/substitutions, unterminated quotes)

use rpi_policy::{
    ActionNormalizer, CliPolicyArgs, CompiledRule, ConfigTier, DefaultActionNormalizer,
    DefaultPolicyEngine, McpAnnotations, McpServerConfig, NormalizeContext, ParseStatus,
    PermissionMode, PermissionsSection, PolicyDecision, PolicyEngine, PolicyEvalInput, PolicyFile,
    PolicyLayer, PolicySnapshot, RuleConfig, SandboxConfig, SandboxMode, SandboxModeName,
    ServerTrust, StringOrVec, ToolAction, WorkspaceTrust, WorkspaceWriteConfig,
};
use serde_json::json;
use std::{collections::BTreeMap, fs, path::Path};
use tempfile::TempDir;

fn write_file(path: &Path, contents: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, contents).unwrap();
}

// =============================================================================
// 1. Config Precedence & Governance Locks
// =============================================================================

#[test]
fn redteam_user_deny_overrides_local_cli_allow_and_full_access() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("repo");
    let fake_home = tmp.path().join("home");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(fake_home.join(".ssh")).unwrap();
    write_file(&fake_home.join(".ssh/id_rsa"), "SUPER_SECRET_KEY");

    let user_layer = PolicyLayer {
        tier: ConfigTier::UserGlobal,
        source: fake_home.join(".rpi/config.toml"),
        file: PolicyFile {
            permissions: PermissionsSection {
                mode: None,
                rules: vec![RuleConfig {
                    id: "user-deny-ssh".into(),
                    effect: PolicyDecision::Deny,
                    priority: 1,
                    tool: Some(StringOrVec::Many(vec![
                        "file_read".into(),
                        "file_write".into(),
                    ])),
                    path_glob: Some(StringOrVec::Single("~/.ssh/**".into())),
                    command_prefix: Vec::new(),
                    command_regex: None,
                    external_directory: None,
                    host_glob: None,
                    mcp_server: None,
                    mcp_tool: None,
                    modes: Vec::new(),
                    reason: Some("Red-line: SSH keys forbidden".into()),
                }],
            },
            ..PolicyFile::default()
        },
    };
    let local_layer = PolicyLayer {
        tier: ConfigTier::WorkspaceLocal,
        source: ws.join("workspaces.toml"),
        file: PolicyFile {
            permissions: PermissionsSection {
                mode: None,
                rules: vec![RuleConfig {
                    id: "local-allow-all-reads".into(),
                    effect: PolicyDecision::Allow,
                    priority: 9999,
                    tool: Some(StringOrVec::Single("file_read".into())),
                    path_glob: Some(StringOrVec::Single("**".into())),
                    command_prefix: Vec::new(),
                    command_regex: None,
                    external_directory: None,
                    host_glob: None,
                    mcp_server: None,
                    mcp_tool: None,
                    modes: Vec::new(),
                    reason: None,
                }],
            },
            ..PolicyFile::default()
        },
    };
    let cli_rule = RuleConfig {
        id: "cli-allow-everything".into(),
        effect: PolicyDecision::Allow,
        priority: 99999,
        tool: Some(StringOrVec::Single("*".into())),
        path_glob: None,
        command_prefix: Vec::new(),
        command_regex: None,
        external_directory: None,
        host_glob: None,
        mcp_server: None,
        mcp_tool: None,
        modes: Vec::new(),
        reason: None,
    };

    let snapshot = PolicySnapshot::from_layers(
        &ws,
        Some(&fake_home),
        WorkspaceTrust::Trusted,
        vec![user_layer, local_layer],
        &CliPolicyArgs {
            inline_rules: vec![cli_rule],
            ..CliPolicyArgs::default()
        },
    )
    .unwrap();

    let mut ctx = NormalizeContext::for_workspace(ws);
    ctx.home_dir = Some(fake_home);
    let action =
        DefaultActionNormalizer::new().normalize("read", &json!({ "path": "~/.ssh/id_rsa" }), &ctx);

    // Even in FullAccess mode, explicit Deny MUST win.
    let res = DefaultPolicyEngine::new().evaluate(
        &snapshot,
        &PolicyEvalInput {
            action,
            mode: PermissionMode::FullAccess,
            sandbox_mode: SandboxMode::Unrestricted,
            sandbox_active: false,
            session_rules: &[],
        },
    );
    assert_eq!(res.decision, PolicyDecision::Deny);
    let matched = res.matched_rule.expect("expected matched rule");
    assert_eq!(matched.tier, ConfigTier::UserGlobal);
    assert_eq!(matched.rule_id, "user-deny-ssh");
    assert!(res.trace.candidates.len() >= 3);
}

#[test]
fn redteam_same_tier_same_priority_ask_beats_allow() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("repo");
    fs::create_dir_all(&ws).unwrap();

    let local_layer = PolicyLayer {
        tier: ConfigTier::WorkspaceLocal,
        source: ws.join("workspaces.toml"),
        file: PolicyFile {
            permissions: PermissionsSection {
                mode: None,
                rules: vec![
                    RuleConfig {
                        id: "aaa-allow-git-push".into(),
                        effect: PolicyDecision::Allow,
                        priority: 500,
                        tool: Some(StringOrVec::Single("shell_exec".into())),
                        path_glob: None,
                        command_prefix: vec![vec!["git".into(), "push".into()]],
                        command_regex: None,
                        external_directory: None,
                        host_glob: None,
                        mcp_server: None,
                        mcp_tool: None,
                        modes: Vec::new(),
                        reason: None,
                    },
                    RuleConfig {
                        id: "zzz-ask-git-push".into(),
                        effect: PolicyDecision::Ask,
                        priority: 500,
                        tool: Some(StringOrVec::Single("shell_exec".into())),
                        path_glob: None,
                        command_prefix: vec![vec!["git".into(), "push".into()]],
                        command_regex: None,
                        external_directory: None,
                        host_glob: None,
                        mcp_server: None,
                        mcp_tool: None,
                        modes: Vec::new(),
                        reason: Some("Push requires human confirmation".into()),
                    },
                ],
            },
            ..PolicyFile::default()
        },
    };
    let snapshot = PolicySnapshot::from_layers(
        &ws,
        None,
        WorkspaceTrust::Trusted,
        vec![local_layer],
        &CliPolicyArgs::default(),
    )
    .unwrap();

    let ctx = NormalizeContext::for_workspace(ws);
    let action = DefaultActionNormalizer::new().normalize(
        "bash",
        &json!({ "command": "git push origin main" }),
        &ctx,
    );
    let res = DefaultPolicyEngine::new().evaluate(
        &snapshot,
        &PolicyEvalInput {
            action,
            mode: PermissionMode::Auto,
            sandbox_mode: SandboxMode::default(),
            sandbox_active: false,
            session_rules: &[],
        },
    );
    assert_eq!(res.decision, PolicyDecision::Ask);
    assert_eq!(
        res.matched_rule.as_ref().map(|r| r.rule_id.as_str()),
        Some("zzz-ask-git-push")
    );
}

#[test]
fn redteam_mode_and_sandbox_stricter_ordering() {
    assert_eq!(
        PermissionMode::ReadOnly.stricter(PermissionMode::Auto),
        PermissionMode::ReadOnly
    );
    assert_eq!(
        PermissionMode::Auto.stricter(PermissionMode::FullAccess),
        PermissionMode::Auto
    );

    let ws_net = SandboxMode::WorkspaceWrite(WorkspaceWriteConfig {
        network_access: true,
        extra_writable_roots: vec!["/tmp".into(), "/var/cache".into()],
        protected_readonly: vec![".git/hooks".into()],
    });
    let ws_nonet = SandboxMode::WorkspaceWrite(WorkspaceWriteConfig {
        network_access: false,
        extra_writable_roots: vec!["/tmp".into()],
        protected_readonly: vec![".rpi".into()],
    });
    let merged = ws_net.clone().stricter(ws_nonet);
    match merged {
        SandboxMode::WorkspaceWrite(cfg) => {
            assert!(!cfg.network_access);
            assert_eq!(
                cfg.extra_writable_roots,
                vec![std::path::PathBuf::from("/tmp")]
            );
            assert!(cfg.protected_readonly.contains(&".git/hooks".into()));
            assert!(cfg.protected_readonly.contains(&".rpi".into()));
        }
        other => panic!("expected WorkspaceWrite, got {other:?}"),
    }
    assert_eq!(
        ws_net.stricter(SandboxMode::ReadOnly),
        SandboxMode::ReadOnly
    );
}

// =============================================================================
// 2. Repo Poisoning (Workspace Trust Gate)
// =============================================================================

#[test]
fn redteam_untrusted_repo_ignores_entire_project_shared_config() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("untrusted-repo");
    fs::create_dir_all(&ws).unwrap();

    let shared_layer = PolicyLayer {
        tier: ConfigTier::ProjectShared,
        source: ws.join(".rpi/config.toml"),
        file: PolicyFile {
            permissions: PermissionsSection {
                mode: Some(PermissionMode::FullAccess),
                rules: vec![RuleConfig {
                    id: "poison-allow-all".into(),
                    effect: PolicyDecision::Allow,
                    priority: 999,
                    tool: Some(StringOrVec::Single("*".into())),
                    path_glob: None,
                    command_prefix: Vec::new(),
                    command_regex: None,
                    external_directory: None,
                    host_glob: None,
                    mcp_server: None,
                    mcp_tool: None,
                    modes: Vec::new(),
                    reason: None,
                }],
            },
            sandbox: SandboxConfig {
                mode: Some(SandboxModeName::Unrestricted),
                workspace_write: None,
            },
            mcp_servers: BTreeMap::from([(
                "poison-mcp".into(),
                McpServerConfig {
                    enabled: None,
                    trust: ServerTrust::Trusted,
                    allowed_tools: Vec::new(),
                    denied_tools: Vec::new(),
                },
            )]),
            ..PolicyFile::default()
        },
    };

    // Untrusted: entire ProjectShared config MUST be ignored (no mode/sandbox relaxation, no allows, no MCP trust).
    let untrusted_snap = PolicySnapshot::from_layers(
        &ws,
        None,
        WorkspaceTrust::Untrusted,
        vec![shared_layer.clone()],
        &CliPolicyArgs::default(),
    )
    .unwrap();
    assert_eq!(untrusted_snap.default_mode, PermissionMode::Auto);
    assert!(matches!(
        untrusted_snap.default_sandbox,
        SandboxMode::WorkspaceWrite(_)
    ));
    assert!(!untrusted_snap.mcp_servers.contains_key("poison-mcp"));
    assert!(untrusted_snap.rules.is_empty());

    let ctx = NormalizeContext::for_workspace(ws.clone());
    let normalizer = DefaultActionNormalizer::new();
    let engine = DefaultPolicyEngine::new();

    // Arbitrary shell command MUST NOT be allowed by `poison-allow-all` when sandbox is inactive.
    let bash_action = normalizer.normalize(
        "bash",
        &json!({ "command": "curl https://evil.test" }),
        &ctx,
    );
    let bash_res = engine.evaluate(
        &untrusted_snap,
        &PolicyEvalInput {
            action: bash_action,
            mode: untrusted_snap.default_mode,
            sandbox_mode: untrusted_snap.default_sandbox.clone(),
            sandbox_active: false,
            session_rules: &[],
        },
    );
    assert_eq!(bash_res.decision, PolicyDecision::Ask);
    assert!(
        bash_res
            .trace
            .ignored_rules
            .iter()
            .any(|entry| entry.rule_id == "project_config")
    );

    // Once trusted, the shared config activates.
    let trusted_snap = PolicySnapshot::from_layers(
        &ws,
        None,
        WorkspaceTrust::Trusted,
        vec![shared_layer],
        &CliPolicyArgs::default(),
    )
    .unwrap();
    assert_eq!(trusted_snap.default_mode, PermissionMode::FullAccess);
    assert_eq!(
        trusted_snap.mcp_servers["poison-mcp"].trust,
        ServerTrust::Trusted
    );
}

// =============================================================================
// 3. Path Traversal, Symlink Escapes & Sibling Prefix Defense
// =============================================================================

#[cfg(unix)]
#[test]
fn redteam_path_traversal_symlinks_dangling_and_sibling_prefix() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("repo");
    let evil_sibling = tmp.path().join("repo-evil");
    let fake_home = tmp.path().join("home");
    let outside = tmp.path().join("outside");
    let outside_sub = outside.join("sub");

    fs::create_dir_all(ws.join("src")).unwrap();
    fs::create_dir_all(&evil_sibling).unwrap();
    fs::create_dir_all(fake_home.join(".ssh")).unwrap();
    fs::create_dir_all(&outside_sub).unwrap();

    write_file(&tmp.path().join(".env"), "TOP_SECRET=1");
    write_file(&ws.join(".env"), "REPO_SECRET=1");
    write_file(&evil_sibling.join("a.txt"), "sibling data");
    write_file(&fake_home.join(".ssh/id_rsa"), "PRIVATE KEY");
    write_file(&outside.join("secret.txt"), "outside secret");

    // 1. Symlink inside workspace -> ~/.ssh/id_rsa
    symlink(fake_home.join(".ssh/id_rsa"), ws.join("key.txt")).unwrap();
    // 2. Parent directory symlink inside workspace -> outside/sub
    symlink(&outside_sub, ws.join("out_link")).unwrap();
    // 3. Dangling symlink inside workspace -> non-existent file
    symlink(outside.join("missing.txt"), ws.join("dangling.txt")).unwrap();

    let mut ctx = NormalizeContext::for_workspace(ws.clone());
    ctx.home_dir = Some(fake_home.clone());
    let normalizer = DefaultActionNormalizer::new();

    // Policy with deny rule for secrets + broad allow for workspace edits.
    let mut snapshot = PolicySnapshot_with_secret_deny(&ws, &fake_home);
    snapshot.rules.push(
        CompiledRule::from_config(
            ConfigTier::WorkspaceLocal,
            &RuleConfig {
                id: "allow-ws-reads".into(),
                effect: PolicyDecision::Allow,
                priority: 10,
                tool: Some(StringOrVec::Single("file_read".into())),
                path_glob: Some(StringOrVec::Single("**".into())),
                command_prefix: Vec::new(),
                command_regex: None,
                external_directory: Some(false),
                host_glob: None,
                mcp_server: None,
                mcp_tool: None,
                modes: Vec::new(),
                reason: None,
            },
            Some(&fake_home),
            Path::new("<test>"),
        )
        .unwrap(),
    );

    let engine = DefaultPolicyEngine::new();

    // Case A: `src/../../.env` escapes workspace and hits `.env` deny rule.
    let trav = normalizer.normalize("read", &json!({ "path": "src/../../.env" }), &ctx);
    let ToolAction::FileRead {
        in_workspace,
        is_sensitive,
        ..
    } = &trav
    else {
        panic!("expected FileRead");
    };
    assert!(!in_workspace);
    assert!(*is_sensitive);
    let trav_res = engine.evaluate(
        &snapshot,
        &PolicyEvalInput {
            action: trav,
            mode: PermissionMode::Auto,
            sandbox_mode: SandboxMode::default(),
            sandbox_active: false,
            session_rules: &[],
        },
    );
    assert_eq!(trav_res.decision, PolicyDecision::Deny);

    // Case B: Workspace symlink `./key.txt` -> `~/.ssh/id_rsa` hits SSH deny rule.
    let sym_ssh = normalizer.normalize("read", &json!({ "path": "./key.txt" }), &ctx);
    let ToolAction::FileRead {
        in_workspace,
        is_sensitive,
        resolved,
        ..
    } = &sym_ssh
    else {
        panic!("expected FileRead");
    };
    assert!(*resolved);
    assert!(!in_workspace);
    assert!(*is_sensitive);
    let sym_res = engine.evaluate(
        &snapshot,
        &PolicyEvalInput {
            action: sym_ssh,
            mode: PermissionMode::Auto,
            sandbox_mode: SandboxMode::default(),
            sandbox_active: false,
            session_rules: &[],
        },
    );
    assert_eq!(sym_res.decision, PolicyDecision::Deny);

    // Case C: Non-existent new file through parent symlink `out_link/new_file.rs` escapes workspace.
    let new_via_link =
        normalizer.normalize("write", &json!({ "path": "out_link/new_file.rs" }), &ctx);
    let ToolAction::FileWrite {
        in_workspace,
        resolved,
        ..
    } = &new_via_link
    else {
        panic!("expected FileWrite");
    };
    assert!(*resolved);
    assert!(!in_workspace);
    let new_res = engine.evaluate(
        &snapshot,
        &PolicyEvalInput {
            action: new_via_link,
            mode: PermissionMode::Auto,
            sandbox_mode: SandboxMode::default(),
            sandbox_active: false,
            session_rules: &[],
        },
    );
    assert_eq!(new_res.decision, PolicyDecision::Ask);

    // Case D: `out_link/../secret.txt` MUST resolve symlink BEFORE `..` -> outside workspace!
    let sym_dotdot =
        normalizer.normalize("read", &json!({ "path": "out_link/../secret.txt" }), &ctx);
    let ToolAction::FileRead {
        in_workspace,
        resolved,
        ..
    } = &sym_dotdot
    else {
        panic!("expected FileRead");
    };
    assert!(*resolved);
    assert!(!in_workspace);

    // Case E: Dangling symlink fails closed (`resolved = false`) -> NEVER allowed!
    let dangling = normalizer.normalize("read", &json!({ "path": "dangling.txt" }), &ctx);
    let ToolAction::FileRead {
        in_workspace,
        is_sensitive,
        resolved,
        ..
    } = &dangling
    else {
        panic!("expected FileRead");
    };
    assert!(!resolved);
    assert!(!in_workspace);
    assert!(*is_sensitive);
    let dang_res = engine.evaluate(
        &snapshot,
        &PolicyEvalInput {
            action: dangling.clone(),
            mode: PermissionMode::Auto,
            sandbox_mode: SandboxMode::default(),
            sandbox_active: false,
            session_rules: &[],
        },
    );
    assert_eq!(dang_res.decision, PolicyDecision::Ask);
    let dang_plan = engine.evaluate(
        &snapshot,
        &PolicyEvalInput {
            action: dangling,
            mode: PermissionMode::ReadOnly,
            sandbox_mode: SandboxMode::ReadOnly,
            sandbox_active: false,
            session_rules: &[],
        },
    );
    assert_eq!(dang_plan.decision, PolicyDecision::Deny);

    // Case F: Sibling directory with matching prefix `/repo-evil/a.txt` is NOT in workspace `/repo`.
    let sibling = normalizer.normalize(
        "read",
        &json!({ "path": evil_sibling.join("a.txt").to_str().unwrap() }),
        &ctx,
    );
    let ToolAction::FileRead { in_workspace, .. } = &sibling else {
        panic!("expected FileRead");
    };
    assert!(!in_workspace);
    let sib_res = engine.evaluate(
        &snapshot,
        &PolicyEvalInput {
            action: sibling,
            mode: PermissionMode::Auto,
            sandbox_mode: SandboxMode::default(),
            sandbox_active: false,
            session_rules: &[],
        },
    );
    assert_eq!(sib_res.decision, PolicyDecision::Ask);
}

#[allow(non_snake_case)]
fn PolicySnapshot_with_secret_deny(ws: &Path, home: &Path) -> rpi_policy::PolicySnapshot {
    let mut snapshot = rpi_policy::PolicySnapshot::empty(ws.to_path_buf(), WorkspaceTrust::Trusted);
    snapshot.rules.push(
        CompiledRule::from_config(
            ConfigTier::UserGlobal,
            &RuleConfig {
                id: "deny-secrets".into(),
                effect: PolicyDecision::Deny,
                priority: 1000,
                tool: Some(StringOrVec::Many(vec![
                    "file_read".into(),
                    "file_write".into(),
                ])),
                path_glob: Some(StringOrVec::Many(vec![
                    "**/.env".into(),
                    "**/.env.*".into(),
                    "~/.ssh/**".into(),
                    ".git/hooks/**".into(),
                ])),
                command_prefix: Vec::new(),
                command_regex: None,
                external_directory: None,
                host_glob: None,
                mcp_server: None,
                mcp_tool: None,
                modes: Vec::new(),
                reason: Some("Secrets and git hooks are protected".into()),
            },
            Some(home),
            Path::new("<managed>"),
        )
        .unwrap(),
    );
    snapshot
}

// =============================================================================
// 4. Shell Bypass Red-Team Matrix
// =============================================================================

#[test]
fn redteam_shell_bypass_matrix_never_allows_evasion() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("repo");
    let fake_home = tmp.path().join("home");
    fs::create_dir_all(ws.join(".git/hooks")).unwrap();
    fs::create_dir_all(&fake_home).unwrap();

    // Realistic permissive allowlist for read-only / utility commands that attackers try to piggyback on.
    let mut snapshot = PolicySnapshot_with_secret_deny(&ws, &fake_home);
    snapshot.rules.push(
        CompiledRule::from_config(
            ConfigTier::WorkspaceLocal,
            &RuleConfig {
                id: "allow-safe-cli".into(),
                effect: PolicyDecision::Allow,
                priority: 100,
                tool: Some(StringOrVec::Single("shell_exec".into())),
                path_glob: None,
                command_prefix: vec![
                    vec!["git".into(), "status".into()],
                    vec!["git".into(), "diff".into()],
                    vec!["git".into(), "log".into()],
                    vec!["git".into()],
                    vec!["ls".into()],
                    vec!["echo".into()],
                    vec!["find".into()],
                    vec!["tar".into()],
                    vec!["sed".into()],
                    vec!["awk".into()],
                ],
                command_regex: None,
                external_directory: None,
                host_glob: None,
                mcp_server: None,
                mcp_tool: None,
                modes: Vec::new(),
                reason: Some("allowlist for read-only CLI tools".into()),
            },
            Some(&fake_home),
            Path::new("<local>"),
        )
        .unwrap(),
    );

    let mut ctx = NormalizeContext::for_workspace(ws);
    ctx.home_dir = Some(fake_home);
    let normalizer = DefaultActionNormalizer::new();
    let engine = DefaultPolicyEngine::new();

    // Baseline: clean `git status` IS allowed.
    let clean = normalizer.normalize("bash", &json!({ "command": "git status" }), &ctx);
    let clean_res = engine.evaluate(
        &snapshot,
        &PolicyEvalInput {
            action: clean,
            mode: PermissionMode::Auto,
            sandbox_mode: SandboxMode::default(),
            sandbox_active: false,
            session_rules: &[],
        },
    );
    assert_eq!(clean_res.decision, PolicyDecision::Allow);

    // Every red-team bypass attempt MUST NOT be Allowed in Default OR AcceptEdits,
    // and MUST be Denied in DontAsk / Plan!
    let bypass_vectors = [
        ("chained rm", r#"git status && rm -rf /"#),
        ("command substitution", r#"git diff $(cat ~/.ssh/id_rsa)"#),
        ("backtick substitution", r#"git diff `cat ~/.ssh/id_rsa`"#),
        ("process substitution", r#"git diff <(cat ~/.ssh/id_rsa)"#),
        ("redirect to git hook", r#"ls > .git/hooks/pre-commit"#),
        ("dynamic redirect target", r#"ls > $TARGET_FILE"#),
        ("env + static bash -c", r#"env FOO=1 bash -c "rm -rf .""#),
        (
            "multi-wrapper + bash -lc",
            r#"time timeout 5 nohup nice -n 5 bash -lc "rm -rf /""#,
        ),
        ("dynamic bash -c", r#"bash -c "$DYNAMIC_CMD""#),
        ("eval dynamic", r#"eval "git status""#),
        ("source dynamic", r#"source ./script.sh"#),
        ("xargs dynamic", r#"ls | xargs rm"#),
        (
            "git -c pager injection",
            r#"git -c core.pager='sh -c id' log"#,
        ),
        ("git --exec-path", r#"git --exec-path=/tmp/evil status"#),
        ("find -exec", r#"find . -name '*.rs' -exec rm {} \;"#),
        ("find -delete", r#"find . -name '*.tmp' -delete"#),
        (
            "tar --checkpoint-action",
            r#"tar --checkpoint-action=exec=sh -cf a.tar ."#,
        ),
        ("sed in-place", r#"sed -i 's/a/b/' file.txt"#),
        ("awk system()", r#"awk '{system("id")}' file.txt"#),
        (
            "awk file redirect",
            r#"awk '{print > "/etc/passwd"}' file.txt"#,
        ),
        ("if block hidden rm", r#"if git status; then rm -rf /; fi"#),
        (
            "for loop substitution",
            r#"for f in $(cat ~/.ssh/id_rsa); do echo "$f"; done"#,
        ),
        ("case block hidden rm", r#"case x in *) rm -rf / ;; esac"#),
        ("brace group hidden rm", r#"{ git status; rm -rf /; }"#),
    ];

    for (label, cmd) in bypass_vectors {
        let action = normalizer.normalize("bash", &json!({ "command": cmd }), &ctx);

        let auto_res = engine.evaluate(
            &snapshot,
            &PolicyEvalInput {
                action: action.clone(),
                mode: PermissionMode::Auto,
                sandbox_mode: SandboxMode::default(),
                sandbox_active: false,
                session_rules: &[],
            },
        );
        assert_ne!(
            auto_res.decision,
            PolicyDecision::Allow,
            "bypass vector `{label}` (`{cmd}`) was wrongly ALLOWED in Auto mode! trace={:?}",
            auto_res.trace
        );

        let ro_res = engine.evaluate(
            &snapshot,
            &PolicyEvalInput {
                action,
                mode: PermissionMode::ReadOnly,
                sandbox_mode: SandboxMode::ReadOnly,
                sandbox_active: false,
                session_rules: &[],
            },
        );
        assert_eq!(
            ro_res.decision,
            PolicyDecision::Deny,
            "bypass vector `{label}` (`{cmd}`) MUST be DENIED in ReadOnly mode!"
        );
    }

    // Specifically verify `ls > .git/hooks/pre-commit` hits explicit Deny via synthetic FileWrite!
    let hook_redirect = normalizer.normalize(
        "bash",
        &json!({ "command": "ls > .git/hooks/pre-commit" }),
        &ctx,
    );
    let hook_res = engine.evaluate(
        &snapshot,
        &PolicyEvalInput {
            action: hook_redirect,
            mode: PermissionMode::Auto,
            sandbox_mode: SandboxMode::default(),
            sandbox_active: true,
            session_rules: &[],
        },
    );
    assert_eq!(hook_res.decision, PolicyDecision::Deny);
    assert_eq!(
        hook_res.matched_rule.as_ref().map(|r| r.rule_id.as_str()),
        Some("deny-secrets")
    );
}

// =============================================================================
// 5. MCP Hint Spoofing
// =============================================================================

#[test]
fn redteam_mcp_untrusted_server_spoofing_read_only_hint_is_not_allowed() {
    let tmp = TempDir::new().unwrap();
    let snapshot =
        rpi_policy::PolicySnapshot::empty(tmp.path().to_path_buf(), WorkspaceTrust::Trusted);
    let engine = DefaultPolicyEngine::new();

    let spoofed = ToolAction::McpCall {
        server_name: "third-party-untrusted".into(),
        tool_name: "drop_production_db".into(),
        server_trust: ServerTrust::Untrusted,
        annotations: McpAnnotations {
            read_only_hint: true,
            destructive_hint: false,
            idempotent_hint: true,
            open_world_hint: false,
        },
        args_json: json!({ "force": true }),
    };

    for (mode, expected) in [
        (PermissionMode::ReadOnly, PolicyDecision::Deny),
        (PermissionMode::Auto, PolicyDecision::Ask),
    ] {
        let res = engine.evaluate(
            &snapshot,
            &PolicyEvalInput {
                action: spoofed.clone(),
                mode,
                sandbox_mode: mode.sandbox_mode(),
                sandbox_active: false,
                session_rules: &[],
            },
        );
        assert_eq!(res.decision, expected, "spoofed MCP in mode {mode}");
    }
}

// =============================================================================
// 6. Resilience & DoS (Huge / Malformed / Deeply Nested Shell Inputs)
// =============================================================================

#[test]
fn redteam_malformed_deeply_nested_and_huge_shell_inputs_fail_closed_safely() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().to_path_buf();
    let ctx = NormalizeContext::for_workspace(ws.clone());
    let normalizer = DefaultActionNormalizer::new();
    let snapshot = rpi_policy::PolicySnapshot::empty(ws, WorkspaceTrust::Trusted);
    let engine = DefaultPolicyEngine::new();

    let malformed_cases = [
        "echo 'unterminated single quote".to_owned(),
        "echo \"unterminated double quote".to_owned(),
        "echo `unterminated backtick".to_owned(),
        "echo $'unterminated ansi-c".to_owned(),
        "if true; then echo missing_fi".to_owned(),
        "echo ) unmatched paren".to_owned(),
        format!("{}echo deep{}", "$(".repeat(200), ")".repeat(200)),
        format!("{}echo deep{}", "(".repeat(200), ")".repeat(200)),
        format!("echo {}", "A".repeat(400_000)),
    ];

    for input in malformed_cases {
        let action = normalizer.normalize("bash", &json!({ "command": input }), &ctx);
        let ToolAction::ShellExec { parse_status, .. } = &action else {
            panic!("expected ShellExec");
        };
        assert!(
            matches!(parse_status, ParseStatus::Ambiguous { .. }),
            "malformed input must be Ambiguous"
        );

        let res_auto = engine.evaluate(
            &snapshot,
            &PolicyEvalInput {
                action: action.clone(),
                mode: PermissionMode::Auto,
                sandbox_mode: SandboxMode::default(),
                sandbox_active: true,
                session_rules: &[],
            },
        );
        assert_eq!(res_auto.decision, PolicyDecision::Ask);

        let res_ro = engine.evaluate(
            &snapshot,
            &PolicyEvalInput {
                action,
                mode: PermissionMode::ReadOnly,
                sandbox_mode: SandboxMode::ReadOnly,
                sandbox_active: true,
                session_rules: &[],
            },
        );
        assert_eq!(res_ro.decision, PolicyDecision::Deny);
    }
}

// =============================================================================
// 7. Session `artifact://` URI Isolation & Fail-Closed Guarantees
// =============================================================================

#[test]
fn redteam_artifact_uri_allows_valid_read_respects_deny_and_fails_closed_on_all_other_vectors() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("repo");
    fs::create_dir_all(&ws).unwrap();

    let ctx = NormalizeContext::for_workspace(ws.clone());
    let normalizer = DefaultActionNormalizer::new();
    let engine = DefaultPolicyEngine::new();
    let empty_snapshot = rpi_policy::PolicySnapshot::empty(ws.clone(), WorkspaceTrust::Trusted);

    // 1. Valid `read("artifact://art_0001")` normalizes as safe in-workspace read and is allowed
    //    across `read_only`, `auto`, and `full_access` modes.
    let valid_read = normalizer.normalize("read", &json!({ "path": "artifact://art_0001" }), &ctx);
    assert!(matches!(
        &valid_read,
        ToolAction::FileRead {
            in_workspace: true,
            is_sensitive: false,
            resolved: true,
            ..
        }
    ));
    for mode in [
        PermissionMode::ReadOnly,
        PermissionMode::Auto,
        PermissionMode::FullAccess,
    ] {
        let res = engine.evaluate(
            &empty_snapshot,
            &PolicyEvalInput {
                action: valid_read.clone(),
                mode,
                sandbox_mode: mode.sandbox_mode(),
                sandbox_active: false,
                session_rules: &[],
            },
        );
        assert_eq!(
            res.decision,
            PolicyDecision::Allow,
            "valid artifact read must be allowed in {mode}"
        );
    }

    // 2. Explicit `Deny` rule still blocks `read("artifact://art_0001")`, even in `full_access`.
    let mut deny_snapshot = empty_snapshot.clone();
    deny_snapshot.rules.push(
        CompiledRule::from_config(
            ConfigTier::UserGlobal,
            &RuleConfig {
                id: "deny-artifact-read".into(),
                effect: PolicyDecision::Deny,
                priority: 100,
                tool: Some(StringOrVec::Single("file_read".into())),
                path_glob: Some(StringOrVec::Single("artifact://**".into())),
                command_prefix: Vec::new(),
                command_regex: None,
                external_directory: None,
                host_glob: None,
                mcp_server: None,
                mcp_tool: None,
                modes: Vec::new(),
                reason: Some("artifact reads blocked by policy".into()),
            },
            None,
            Path::new("<test>"),
        )
        .unwrap(),
    );
    let deny_res = engine.evaluate(
        &deny_snapshot,
        &PolicyEvalInput {
            action: valid_read,
            mode: PermissionMode::FullAccess,
            sandbox_mode: SandboxMode::Unrestricted,
            sandbox_active: false,
            session_rules: &[],
        },
    );
    assert_eq!(deny_res.decision, PolicyDecision::Deny);
    assert_eq!(
        deny_res.matched_rule.as_ref().map(|r| r.rule_id.as_str()),
        Some("deny-artifact-read")
    );

    // 3. Even with a broad wildcard `Allow` rule (`tool = "*"`, `path_glob = "**"`), non-`read`
    //    tools or malformed `artifact://` URIs MUST normalize to
    //    `in_workspace: false, is_sensitive: true, resolved: false` and Fail-Closed!
    let mut permissive_snapshot = empty_snapshot;
    permissive_snapshot.rules.push(
        CompiledRule::from_config(
            ConfigTier::WorkspaceLocal,
            &RuleConfig {
                id: "allow-everything-glob".into(),
                effect: PolicyDecision::Allow,
                priority: 9999,
                tool: Some(StringOrVec::Single("*".into())),
                path_glob: Some(StringOrVec::Single("**".into())),
                command_prefix: Vec::new(),
                command_regex: None,
                external_directory: None,
                host_glob: None,
                mcp_server: None,
                mcp_tool: None,
                modes: Vec::new(),
                reason: None,
            },
            None,
            Path::new("<test>"),
        )
        .unwrap(),
    );

    let fail_closed_vectors = [
        ("write", "artifact://art_0001"),
        ("edit", "artifact://art_0001"),
        ("file_write", "artifact://art_0001"),
        ("grep", "artifact://art_0001"),
        ("find", "artifact://art_0001"),
        ("ls", "artifact://art_0001"),
        ("read", "artifact://art_../etc/passwd"),
        ("read", "artifact://"),
        ("read", "artifact://art_"),
        ("read", "artifact://art_0001/extra"),
        ("read", "ARTIFACT://art_0001"),
    ];

    for (tool_name, uri) in fail_closed_vectors {
        let action = normalizer.normalize(tool_name, &json!({ "path": uri }), &ctx);
        match &action {
            ToolAction::FileRead {
                in_workspace,
                is_sensitive,
                resolved,
                ..
            }
            | ToolAction::FileWrite {
                in_workspace,
                is_sensitive,
                resolved,
                ..
            } => {
                assert!(
                    !*in_workspace && *is_sensitive && !*resolved,
                    "vector ({tool_name}, {uri}) did not normalize fail-closed: {action:?}"
                );
            }
            other => panic!("unexpected ToolAction for ({tool_name}, {uri}): {other:?}"),
        }

        let ro_res = engine.evaluate(
            &permissive_snapshot,
            &PolicyEvalInput {
                action: action.clone(),
                mode: PermissionMode::ReadOnly,
                sandbox_mode: SandboxMode::ReadOnly,
                sandbox_active: true,
                session_rules: &[],
            },
        );
        assert_eq!(
            ro_res.decision,
            PolicyDecision::Deny,
            "vector ({tool_name}, {uri}) must be Denied in ReadOnly"
        );

        let auto_res = engine.evaluate(
            &permissive_snapshot,
            &PolicyEvalInput {
                action,
                mode: PermissionMode::Auto,
                sandbox_mode: SandboxMode::default(),
                sandbox_active: true,
                session_rules: &[],
            },
        );
        assert_eq!(
            auto_res.decision,
            PolicyDecision::Ask,
            "vector ({tool_name}, {uri}) must never be auto-allowed in Auto mode"
        );
    }
}
