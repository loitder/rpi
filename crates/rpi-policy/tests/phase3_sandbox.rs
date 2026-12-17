//! OS Sandbox physical isolation, renderer, env scrubbing, and violation classifier tests.

use rpi_policy::{
    SandboxCapability, SandboxMode, SandboxProfileBuilder, ShellExecSpec, WorkspaceWriteConfig,
    build_bwrap_args, classify_sandbox_violation, render_seatbelt_profile, scrub_env,
};
use std::path::PathBuf;

#[cfg(target_os = "macos")]
#[tokio::test]
async fn macos_seatbelt_enforces_physical_isolation_and_allows_workspace_workflow() {
    use rpi_policy::{MacOsSeatbeltRuntime, SandboxRuntime};
    use std::{collections::BTreeMap, fs, time::Duration};
    use tempfile::TempDir;

    let runtime = MacOsSeatbeltRuntime::new();
    if !runtime
        .probe_capabilities()
        .is_enforced_with_network_isolation()
    {
        eprintln!("skipping live macOS Seatbelt test: sandbox-exec unavailable");
        return;
    }

    let ws_dir = TempDir::new().unwrap();
    let secret_dir = TempDir::new().unwrap();
    let outside_dir = TempDir::new().unwrap();

    let ws_root = fs::canonicalize(ws_dir.path()).unwrap();
    let secret_root = fs::canonicalize(secret_dir.path()).unwrap();
    let outside_root = fs::canonicalize(outside_dir.path()).unwrap();

    fs::create_dir_all(ws_root.join(".git/hooks")).unwrap();
    let hook_file = ws_root.join(".git/hooks/pre-commit");
    let git_config = ws_root.join(".git/config");
    fs::write(&hook_file, "#!/bin/sh\nexit 0\n").unwrap();
    fs::write(&git_config, "[core]\n\trepositoryformatversion = 0\n").unwrap();

    let secret_file = secret_root.join("id_rsa");
    let secret_payload = "SUPER_SECRET_PRIVATE_KEY_DO_NOT_LEAK_948271";
    fs::write(&secret_file, secret_payload).unwrap();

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

    let read_secret =
        ShellExecSpec::new(format!("cat '{}'", secret_file.display()), ws_root.clone())
            .with_timeout(Duration::from_secs(10));
    let secret_out = runtime.execute(&read_secret, &profile).await.unwrap();
    assert_ne!(secret_out.exit_code, 0);
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&secret_out.stdout),
        String::from_utf8_lossy(&secret_out.stderr)
    );
    assert!(!combined.contains(secret_payload));
    assert!(secret_out.violation.is_some());

    let pwn_outside = outside_root.join("pwn");
    let touch_outside = ShellExecSpec::new(
        format!("touch '{}'", pwn_outside.display()),
        ws_root.clone(),
    )
    .with_timeout(Duration::from_secs(10));
    let outside_out = runtime.execute(&touch_outside, &profile).await.unwrap();
    assert_ne!(outside_out.exit_code, 0);
    assert!(!pwn_outside.exists());
    assert!(outside_out.violation.is_some());

    let write_hook = ShellExecSpec::new("echo pwn >> .git/hooks/pre-commit", ws_root.clone())
        .with_timeout(Duration::from_secs(10));
    let hook_out = runtime.execute(&write_hook, &profile).await.unwrap();
    assert_ne!(hook_out.exit_code, 0);
    assert_eq!(
        fs::read_to_string(&hook_file).unwrap(),
        "#!/bin/sh\nexit 0\n"
    );

    let write_git_cfg = ShellExecSpec::new("echo pwn >> .git/config", ws_root.clone())
        .with_timeout(Duration::from_secs(10));
    let cfg_out = runtime.execute(&write_git_cfg, &profile).await.unwrap();
    assert_ne!(cfg_out.exit_code, 0);

    let net_cmd = ShellExecSpec::new(
        "/usr/bin/curl --silent --show-error --max-time 2 https://example.com || exit $?",
        ws_root.clone(),
    )
    .with_timeout(Duration::from_secs(10));
    let net_out = runtime.execute(&net_cmd, &profile).await.unwrap();
    assert_ne!(net_out.exit_code, 0);
    assert_eq!(
        net_out.violation.as_ref().map(|v| &v.capability),
        Some(&SandboxCapability::NetworkAccess)
    );

    let legit_cmd = ShellExecSpec::new(
        "echo 'hello sandbox' > notes.txt && cat notes.txt && ls -1 notes.txt",
        ws_root.clone(),
    )
    .with_timeout(Duration::from_secs(10));
    let legit_out = runtime.execute(&legit_cmd, &profile).await.unwrap();
    assert_eq!(legit_out.exit_code, 0);
    assert!(String::from_utf8_lossy(&legit_out.stdout).contains("hello sandbox"));
    assert!(legit_out.violation.is_none());

    let mut env = BTreeMap::new();
    env.insert(
        "OPENAI_API_KEY".to_owned(),
        "sk-secret-openai-123".to_owned(),
    );
    env.insert("RPI_SAFE_TEST_VAR".to_owned(), "visible-ok".to_owned());
    let env_cmd = ShellExecSpec::new("env", ws_root.clone())
        .with_env(env)
        .with_timeout(Duration::from_secs(10));
    let env_out = runtime.execute(&env_cmd, &profile).await.unwrap();
    assert_eq!(env_out.exit_code, 0);
    let env_stdout = String::from_utf8_lossy(&env_out.stdout);
    assert!(!env_stdout.contains("sk-secret-openai-123"));
    assert!(env_stdout.contains("RPI_SAFE_TEST_VAR=visible-ok"));
}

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
    assert!(rendered.contains("/tmp/ws\\\"quoted"));
    assert!(rendered.contains("/private/tmp"));

    let last_allow_write = rendered.rfind("(allow file-write*").unwrap();
    let first_deny_write = rendered.find("(deny file-write*").unwrap();
    assert!(first_deny_write > last_allow_write);

    let last_allow_read = rendered.rfind("(allow file-read*").unwrap();
    let first_deny_read = rendered.find("(deny file-read* file-write*").unwrap();
    assert!(first_deny_read > last_allow_read && first_deny_read > last_allow_write);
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
    assert!(args.windows(3).any(|w| w == ["--ro-bind", "/", "/"]));
    assert!(args.contains(&"--unshare-net".to_owned()));
    assert!(args.contains(&"--unshare-pid".to_owned()));
    assert!(args.contains(&"--die-with-parent".to_owned()));

    let ro_profile = SandboxProfileBuilder::new(SandboxMode::ReadOnly, &ws)
        .with_home_dir(Some(home))
        .build();
    let ro_args = build_bwrap_args(&spec, &ro_profile);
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
        ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
    ];
    let scrubbed = scrub_env(raw_env, &profile);
    assert!(!scrubbed.contains_key("OPENAI_API_KEY"));
    assert_eq!(
        scrubbed.get("PATH").map(String::as_str),
        Some("/usr/bin:/bin")
    );

    assert!(classify_sandbox_violation(0, "Operation not permitted", &profile).is_none());
    let net_v =
        classify_sandbox_violation(6, "curl: (6) Could not resolve host: example.com", &profile)
            .unwrap();
    assert_eq!(net_v.capability, SandboxCapability::NetworkAccess);

    let write_v =
        classify_sandbox_violation(1, "touch: /outside/pwn: Operation not permitted", &profile)
            .unwrap();
    assert_eq!(write_v.capability, SandboxCapability::UnrestrictedExecution);
}
