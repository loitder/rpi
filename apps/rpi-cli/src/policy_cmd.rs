//! Offline policy diagnostics (`rpi policy check` and `rpi policy inspect`).

use crate::{
    args::{PolicyAction, PolicyCheckArgs, PolicyInspectArgs, PolicySubcommand},
    config_cmd,
    error::CliError,
};
use rpi_config::LoadedConfig;
use rpi_policy::{
    ActionNormalizer, CliPolicyArgs, DefaultActionNormalizer, DefaultPolicyEngine,
    EvaluationResult, NormalizeContext, PermissionMode, PermissionsDiagnosticView, PolicyEngine,
    PolicyEvalInput, SandboxMode, ToolAction, inspect_policy_snapshot,
};
use serde_json::{Map, Value, json};
use std::{env, io::Write, process::ExitCode};

pub(crate) fn run(subcommand: PolicySubcommand) -> anyhow::Result<ExitCode> {
    match subcommand.action {
        PolicyAction::Check(args) => run_check(args),
        PolicyAction::Inspect(args) => run_inspect(args),
    }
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

fn run_inspect(args: PolicyInspectArgs) -> anyhow::Result<ExitCode> {
    let cwd = match args.cwd {
        Some(dir) => dir,
        None => env::current_dir()?,
    };
    let trust_state = config_cmd::resolve_trust(&cwd, args.trust, args.untrusted);

    let cli_overrides = CliPolicyArgs {
        permission_mode: args.mode.map(Into::into),
        sandbox_mode: args.sandbox.map(Into::into),
        inline_rules: Vec::new(),
    };

    let loaded =
        LoadedConfig::discover_and_load(args.config.as_deref(), &cwd, trust_state, &cli_overrides)?;
    let snapshot = loaded.policy_snapshot;

    let effective_mode = args.mode.map(Into::into).unwrap_or(snapshot.default_mode);
    let effective_sandbox = effective_sandbox(
        effective_mode,
        args.sandbox.map(Into::into),
        &snapshot.default_sandbox,
    );

    let view = inspect_policy_snapshot(&snapshot, effective_mode, effective_sandbox, &[]);

    let mut stdout = std::io::stdout().lock();
    if args.json {
        serde_json::to_writer_pretty(&mut stdout, &view)?;
        writeln!(stdout)?;
    } else {
        write_inspect_report(&mut stdout, &view)?;
    }

    Ok(ExitCode::SUCCESS)
}

fn write_inspect_report(
    out: &mut impl Write,
    view: &PermissionsDiagnosticView,
) -> std::io::Result<()> {
    writeln!(out, "Permission Mode:  {}", view.permission_mode)?;
    writeln!(out, "Sandbox Mode:     {}", view.sandbox_mode)?;
    writeln!(out, "Sandbox Host:     {:?}", view.sandbox_availability)?;
    writeln!(out, "Workspace Trust:  {:?}", view.workspace_trust)?;

    writeln!(out)?;
    if view.effective_rules.is_empty() {
        writeln!(out, "Effective Rules:  <none>")?;
    } else {
        writeln!(
            out,
            "Effective Rules ({}, ordered by precedence):",
            view.effective_rules.len()
        )?;
        for (idx, rule) in view.effective_rules.iter().enumerate() {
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

    if !view.shadowed_warnings.is_empty() {
        writeln!(out)?;
        writeln!(
            out,
            "Shadowed Rule Warnings ({}):",
            view.shadowed_warnings.len()
        )?;
        for warn in &view.shadowed_warnings {
            writeln!(out, "  ! {}", warn.reason)?;
        }
    }

    if !view.ignored_untrusted.is_empty() {
        writeln!(out)?;
        writeln!(
            out,
            "Ignored Untrusted/Governance Entries ({}):",
            view.ignored_untrusted.len()
        )?;
        for ignored in &view.ignored_untrusted {
            writeln!(
                out,
                "  - ({}, {}): {}",
                ignored.tier, ignored.rule_id, ignored.reason
            )?;
        }
    }

    Ok(())
}

fn run_check(args: PolicyCheckArgs) -> anyhow::Result<ExitCode> {
    let (tool_name, raw_args) = resolve_tool_and_args(&args)?;
    let cwd = match args.cwd {
        Some(dir) => dir,
        None => env::current_dir()?,
    };
    let trust_state = config_cmd::resolve_trust(&cwd, args.trust, args.untrusted);

    let cli_overrides = CliPolicyArgs {
        permission_mode: args.mode.map(Into::into),
        sandbox_mode: args.sandbox.map(Into::into),
        inline_rules: Vec::new(),
    };

    let loaded =
        LoadedConfig::discover_and_load(args.config.as_deref(), &cwd, trust_state, &cli_overrides)?;
    let snapshot = loaded.policy_snapshot;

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
        write_human_report(
            &mut stdout,
            &tool_name,
            &action,
            &result,
            args.sandbox_active,
        )?;
    }

    Ok(ExitCode::SUCCESS)
}

fn resolve_tool_and_args(args: &PolicyCheckArgs) -> anyhow::Result<(String, Value)> {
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

fn write_human_report(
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
