//! Unified offline diagnostics (`rpi doctor` and `rpi doctor check`).

use crate::{
    args::{DoctorArgs, DoctorCheckArgs, DoctorCommand},
    error::CliError,
};
use rpi_config::{HostConfig, RedactedConfigView, WorkspaceStore};
use rpi_policy::{
    ActionNormalizer, CliPolicyArgs, DefaultActionNormalizer, DefaultPolicyEngine,
    EvaluationResult, NormalizeContext, PermissionMode, PermissionsDiagnosticView, PolicyEngine,
    PolicyEvalInput, SandboxMode, ToolAction, WorkspaceTrust, inspect_policy_snapshot,
};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::{env, io::Write, process::ExitCode};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct DoctorReport {
    config: RedactedConfigView,
    policy: PermissionsDiagnosticView,
}

pub(crate) fn run(args: DoctorArgs) -> anyhow::Result<ExitCode> {
    if let Some(DoctorCommand::Check(check_args)) = args.command {
        return run_check(check_args);
    }

    let cwd = match args.cwd {
        Some(dir) => dir,
        None => env::current_dir()?,
    };
    let trust = resolve_trust(&cwd, args.trust, args.untrusted);
    let cli_overrides = CliPolicyArgs {
        permission_mode: args.mode.map(Into::into),
        sandbox_mode: args.sandbox.map(Into::into),
        inline_rules: Vec::new(),
    };
    let host = HostConfig::discover_and_load(args.config.as_deref())?;
    let resolved = host.resolve_workspace(&cwd, trust, &cli_overrides)?;
    let config_view = host.redacted_view(&resolved);

    let snapshot = &resolved.snapshot;
    let effective_mode = args.mode.map(Into::into).unwrap_or(snapshot.default_mode);
    let effective_sandbox = effective_sandbox(
        effective_mode,
        args.sandbox.map(Into::into),
        &snapshot.default_sandbox,
    );
    let policy_view = inspect_policy_snapshot(snapshot, effective_mode, effective_sandbox, &[]);

    let mut stdout = std::io::stdout().lock();
    if args.json {
        let report = DoctorReport {
            config: config_view,
            policy: policy_view,
        };
        serde_json::to_writer_pretty(&mut stdout, &report)?;
        writeln!(stdout)?;
    } else {
        write_doctor_report(&mut stdout, &config_view, &policy_view)?;
    }

    Ok(ExitCode::SUCCESS)
}

pub(crate) fn load_host_config(explicit: Option<&std::path::Path>) -> anyhow::Result<HostConfig> {
    let host = HostConfig::discover_and_load(explicit)?;
    if host.loaded_files.is_empty() {
        anyhow::bail!(
            "no host `config.toml` found (checked ~/.rpi/config.toml and -c/--config or RPI_CONFIG)"
        );
    }
    Ok(host)
}

pub(crate) fn resolve_trust(cwd: &std::path::Path, trust: bool, untrusted: bool) -> WorkspaceTrust {
    if trust {
        return WorkspaceTrust::Trusted;
    }
    if untrusted {
        return WorkspaceTrust::Untrusted;
    }
    WorkspaceStore::discover()
        .ok()
        .map_or(WorkspaceTrust::Untrusted, |store| store.trust_for(cwd))
}

fn effective_sandbox(
    mode: PermissionMode,
    explicit_sandbox: Option<SandboxMode>,
    snapshot_sandbox: &SandboxMode,
) -> SandboxMode {
    if let Some(sandbox) = explicit_sandbox {
        return sandbox;
    }
    match mode {
        PermissionMode::ReadOnly => SandboxMode::ReadOnly,
        PermissionMode::FullAccess => SandboxMode::Unrestricted,
        PermissionMode::Auto => snapshot_sandbox.clone(),
    }
}

fn write_doctor_report(
    out: &mut impl Write,
    config: &RedactedConfigView,
    policy: &PermissionsDiagnosticView,
) -> std::io::Result<()> {
    writeln!(out, "Workspace Trust:  {}", config.workspace_trust)?;
    if config.loaded_files.is_empty() {
        writeln!(out, "Loaded Files:     <none>")?;
    } else {
        writeln!(out, "Loaded Files:")?;
        for path in &config.loaded_files {
            writeln!(out, "  - {path}")?;
        }
    }
    if !config.skipped_untrusted.is_empty() {
        writeln!(out, "Skipped Untrusted:")?;
        for path in &config.skipped_untrusted {
            writeln!(out, "  ! {path}")?;
        }
    }
    if !config.warnings.is_empty() {
        writeln!(out, "Config Warnings:")?;
        for warn in &config.warnings {
            writeln!(out, "  ! {warn}")?;
        }
    }

    writeln!(out)?;
    writeln!(
        out,
        "Default Model:    {}",
        config.default_model.as_deref().unwrap_or("<auto>")
    )?;
    if let Some(reasoning) = config.reasoning {
        writeln!(out, "Reasoning:        {reasoning:?}")?;
    }
    writeln!(out, "Permission Mode:  {}", policy.permission_mode)?;
    writeln!(out, "Sandbox Mode:     {}", policy.sandbox_mode)?;
    writeln!(out, "Sandbox Host:     {:?}", policy.sandbox_availability)?;
    writeln!(
        out,
        "Context:          caching={}, tool_max={}B/{}L, step_tool_max={}B, auto_prune={} ({:.0}%), auto_compact={} ({:.0}%)",
        config.context.prompt_caching,
        config.context.tool_output_max_bytes,
        config.context.tool_output_max_lines,
        config.context.step_tool_output_max_bytes,
        config.context.auto_prune,
        config.context.prune_trigger_ratio * 100.0,
        config.context.auto_compact,
        config.context.compact_trigger_ratio * 100.0,
    )?;

    if !config.providers.is_empty() {
        writeln!(out)?;
        writeln!(out, "Providers ({}):", config.providers.len())?;
        for (name, p) in &config.providers {
            let api = p
                .api
                .map(|a| format!("{a:?}"))
                .unwrap_or_else(|| "<unset>".into());
            let base_url = p.base_url.as_deref().unwrap_or("<unset>");
            let auth = if p.has_api_key { "key" } else { "none" };
            writeln!(
                out,
                "  - {name} ({api}, {base_url}, auth={auth}): [{}]",
                p.models.join(", ")
            )?;
        }
    }

    if !config.mcp_servers.is_empty() {
        writeln!(out)?;
        writeln!(out, "MCP Servers ({}):", config.mcp_servers.len())?;
        for (name, m) in &config.mcp_servers {
            let status = if m.enabled { "enabled" } else { "disabled" };
            let cmd = m.command.as_deref().unwrap_or("<unset>");
            writeln!(
                out,
                "  - {name} [{status}, trust={:?}]: {cmd} ({} args)",
                m.trust, m.args_count
            )?;
        }
    }

    writeln!(out)?;
    writeln!(out, "Server Listen:    {}", config.server_listen)?;
    writeln!(
        out,
        "Session Dir:      {}",
        config.session_dir.as_deref().unwrap_or("<unresolved>")
    )?;
    writeln!(
        out,
        "Server Token:     {}",
        if config.server_token_configured {
            "[configured]"
        } else {
            "<none>"
        }
    )?;
    writeln!(out, "Allow FullAccess: {}", config.allow_full_access)?;

    writeln!(out)?;
    if policy.effective_rules.is_empty() {
        writeln!(out, "Effective Rules:  <none>")?;
    } else {
        writeln!(
            out,
            "Effective Rules ({}, ordered by precedence):",
            policy.effective_rules.len()
        )?;
        for (idx, rule) in policy.effective_rules.iter().enumerate() {
            let shadow_tag = match &rule.shadowed_by {
                Some(by) => format!(" [SHADOWED BY {}:{}]", by.tier, by.rule_id),
                None => String::new(),
            };
            writeln!(
                out,
                "  {}. [{}] ({}, priority={}) {} — {}{shadow_tag}",
                idx + 1,
                rule.effect,
                rule.tier,
                rule.priority,
                rule.rule_id,
                rule.summary
            )?;
        }
    }

    if !policy.shadowed_warnings.is_empty() {
        writeln!(out)?;
        writeln!(
            out,
            "Shadowed Rule Warnings ({}):",
            policy.shadowed_warnings.len()
        )?;
        for warn in &policy.shadowed_warnings {
            writeln!(out, "  ! {}", warn.reason)?;
        }
    }

    if !policy.ignored_untrusted.is_empty() {
        writeln!(out)?;
        writeln!(
            out,
            "Ignored Untrusted/Governance Entries ({}):",
            policy.ignored_untrusted.len()
        )?;
        for ignored in &policy.ignored_untrusted {
            writeln!(
                out,
                "  - ({}, {}): {}",
                ignored.tier, ignored.rule_id, ignored.reason
            )?;
        }
    }

    Ok(())
}

fn run_check(args: DoctorCheckArgs) -> anyhow::Result<ExitCode> {
    let (tool_name, raw_args) = resolve_tool_and_args(&args)?;
    let cwd = match args.cwd {
        Some(dir) => dir,
        None => env::current_dir()?,
    };
    let trust_state = resolve_trust(&cwd, args.trust, args.untrusted);

    let cli_overrides = CliPolicyArgs {
        permission_mode: args.mode.map(Into::into),
        sandbox_mode: args.sandbox.map(Into::into),
        inline_rules: Vec::new(),
    };

    let host = HostConfig::discover_and_load(args.config.as_deref())?;
    let resolved = host.resolve_workspace(&cwd, trust_state, &cli_overrides)?;
    let snapshot = resolved.snapshot;

    let effective_mode = args.mode.map(Into::into).unwrap_or(snapshot.default_mode);
    let effective_sandbox = effective_sandbox(
        effective_mode,
        args.sandbox.map(Into::into),
        &snapshot.default_sandbox,
    );

    let mut norm_ctx = NormalizeContext::for_workspace(cwd);
    norm_ctx.mcp_trust = snapshot.mcp_trust_map();

    let normalizer = DefaultActionNormalizer::new();
    let action = normalizer.normalize(&tool_name, &raw_args, &norm_ctx);

    let engine = DefaultPolicyEngine::new();
    let result = engine.evaluate(
        &snapshot,
        &PolicyEvalInput {
            action: action.clone(),
            mode: effective_mode,
            sandbox_mode: effective_sandbox,
            sandbox_active: args.sandbox_active,
            session_rules: &[],
        },
    );

    let mut stdout = std::io::stdout().lock();
    if args.json {
        serde_json::to_writer_pretty(&mut stdout, &result)?;
        writeln!(stdout)?;
    } else {
        write_check_report(
            &mut stdout,
            &tool_name,
            &action,
            &result,
            args.sandbox_active,
        )?;
    }

    Ok(ExitCode::SUCCESS)
}

fn resolve_tool_and_args(args: &DoctorCheckArgs) -> anyhow::Result<(String, Value)> {
    let mut parsed_args: Value = match &args.args {
        Some(raw) => serde_json::from_str(raw)
            .map_err(|err| CliError::invalid_arg(format!("invalid JSON for `--args`: {err}")))?,
        None => Value::Object(Map::new()),
    };

    if let Some(cmd) = &args.cmd {
        if let Some(tool) = &args.tool {
            let lower = tool.to_ascii_lowercase();
            if !matches!(lower.as_str(), "bash" | "shell" | "shell_exec") {
                return Err(CliError::invalid_arg(format!(
                    "`--cmd` cannot be combined with non-shell `--tool {tool}`"
                ))
                .into());
            }
        }
        let obj = parsed_args.as_object_mut().ok_or_else(|| {
            CliError::invalid_arg("`--args` must be a JSON object when combined with `--cmd`")
        })?;
        obj.insert("command".to_owned(), json!(cmd));
        return Ok(("bash".to_owned(), parsed_args));
    }

    let Some(tool) = args.tool.clone() else {
        return Err(CliError::invalid_arg(
            "specify `--cmd <shell command>` or `--tool <name>` (with optional `--path` / `--args`)",
        )
        .into());
    };

    if let Some(path) = &args.path {
        let obj = parsed_args.as_object_mut().ok_or_else(|| {
            CliError::invalid_arg("`--args` must be a JSON object when combined with `--path`")
        })?;
        obj.insert("path".to_owned(), json!(path));
    }

    Ok((tool, parsed_args))
}

fn write_check_report(
    out: &mut impl Write,
    tool_name: &str,
    action: &ToolAction,
    result: &EvaluationResult,
    sandbox_active: bool,
) -> std::io::Result<()> {
    writeln!(out, "Decision:       {}", result.decision)?;
    writeln!(out, "Risk Level:     {}", result.risk_level)?;
    writeln!(out, "Mode:           {}", result.trace.mode)?;
    writeln!(out, "Sandbox:        {}", result.trace.sandbox_mode)?;
    writeln!(out, "Sandbox Active: {sandbox_active}")?;
    writeln!(out, "WorkspaceTrust: {:?}", result.trace.workspace_trust)?;
    writeln!(out, "Tool:           {tool_name}")?;
    match &result.matched_rule {
        Some(rule) => writeln!(out, "Matched Rule:   ({}, {})", rule.tier, rule.rule_id)?,
        None => writeln!(out, "Matched Rule:   <fallback>")?,
    }
    writeln!(out, "Reason:         {}", result.reason)?;

    if let ToolAction::ShellExec {
        subcommands,
        synthetic_writes,
        parse_status,
        ..
    } = action
    {
        writeln!(out)?;
        writeln!(out, "Shell Analysis:")?;
        writeln!(out, "  Parse Status: {parse_status:?}")?;
        if !subcommands.is_empty() {
            writeln!(out, "  Subcommands ({}):", subcommands.len())?;
            for (idx, sub) in subcommands.iter().enumerate() {
                let verdict = result
                    .sub_results
                    .get(idx)
                    .map(|r| r.decision.as_str())
                    .unwrap_or("?");
                let flags = if sub.dangerous_flags.is_empty() {
                    String::new()
                } else {
                    format!(" [dangerous: {}]", sub.dangerous_flags.join(", "))
                };
                let wrapped = if sub.wrapper_stripped {
                    " [wrapper_stripped]"
                } else {
                    ""
                };
                writeln!(
                    out,
                    "    {}. [{verdict}] argv={:?}{wrapped}{flags}",
                    idx + 1,
                    sub.argv
                )?;
            }
        }
        if !synthetic_writes.is_empty() {
            writeln!(out, "  Synthetic Writes ({}):", synthetic_writes.len())?;
            let offset = subcommands.len();
            for (i, sw) in synthetic_writes.iter().enumerate() {
                let verdict = result
                    .sub_results
                    .get(offset + i)
                    .map(|r| r.decision.as_str())
                    .unwrap_or("?");
                if let ToolAction::FileWrite {
                    canonical_path,
                    in_workspace,
                    is_sensitive,
                    ..
                } = sw
                {
                    writeln!(
                        out,
                        "    {}. [{verdict}] {} (in_workspace={in_workspace}, sensitive={is_sensitive})",
                        i + 1,
                        canonical_path.display()
                    )?;
                }
            }
        }
    }

    writeln!(out)?;
    writeln!(out, "Decision Trace:")?;
    if result.trace.candidates.is_empty() {
        writeln!(out, "  Candidates:    <none>")?;
    } else {
        writeln!(out, "  Candidates ({}):", result.trace.candidates.len())?;
        for cand in &result.trace.candidates {
            writeln!(
                out,
                "    - ({}, {}, effect={}, priority={})",
                cand.tier, cand.rule_id, cand.effect, cand.priority
            )?;
        }
    }
    if !result.trace.ignored_rules.is_empty() {
        writeln!(
            out,
            "  Ignored Rules ({}):",
            result.trace.ignored_rules.len()
        )?;
        for ignored in &result.trace.ignored_rules {
            writeln!(
                out,
                "    - ({}, {}): {}",
                ignored.tier, ignored.rule_id, ignored.reason
            )?;
        }
    }
    if !result.trace.notes.is_empty() {
        writeln!(out, "  Notes:")?;
        for note in &result.trace.notes {
            writeln!(out, "    - {note}")?;
        }
    }
    Ok(())
}
