//! Offline configuration inspection (`rpi config`).

use crate::args::ConfigArgs;
use rpi_config::{LoadedConfig, RedactedConfigView, WorkspaceTrustStore};
use rpi_policy::{CliPolicyArgs, WorkspaceTrust};
use std::{env, io::Write, process::ExitCode};

pub(crate) fn run(args: ConfigArgs) -> anyhow::Result<ExitCode> {
    let cwd = match args.cwd {
        Some(dir) => dir,
        None => env::current_dir()?,
    };
    let trust = resolve_trust(&cwd, args.trust, args.untrusted);
    let loaded = LoadedConfig::discover_and_load(
        args.config.as_deref(),
        &cwd,
        trust,
        &CliPolicyArgs::default(),
    )?;
    let view = loaded.redacted_view();

    let mut stdout = std::io::stdout().lock();
    if args.json {
        serde_json::to_writer_pretty(&mut stdout, &view)?;
        writeln!(stdout)?;
    } else {
        write_report(&mut stdout, &view)?;
    }
    Ok(ExitCode::SUCCESS)
}

pub(crate) fn load_host_config(
    explicit: Option<&std::path::Path>,
    cwd: &std::path::Path,
) -> anyhow::Result<LoadedConfig> {
    let trust = resolve_trust(cwd, false, false);
    let loaded = LoadedConfig::discover_and_load(explicit, cwd, trust, &CliPolicyArgs::default())?;
    if loaded.loaded_files.is_empty() {
        anyhow::bail!(
            "no `config.toml` found (checked ~/.rpi/config.toml, --config/RPI_CONFIG, {}/.rpi/config.toml, and {}/.rpi/config.local.toml)",
            cwd.display(),
            cwd.display()
        );
    }
    Ok(loaded)
}

pub(crate) fn resolve_trust(cwd: &std::path::Path, trust: bool, untrusted: bool) -> WorkspaceTrust {
    if trust {
        return WorkspaceTrust::Trusted;
    }
    if untrusted {
        return WorkspaceTrust::Untrusted;
    }
    WorkspaceTrustStore::new()
        .ok()
        .map_or(WorkspaceTrust::Untrusted, |store| store.trust_for(cwd))
}

fn write_report(out: &mut impl Write, view: &RedactedConfigView) -> std::io::Result<()> {
    writeln!(out, "Workspace Trust:  {}", view.workspace_trust)?;
    if view.loaded_files.is_empty() {
        writeln!(out, "Loaded Files:     <none>")?;
    } else {
        writeln!(out, "Loaded Files:")?;
        for path in &view.loaded_files {
            writeln!(out, "  - {path}")?;
        }
    }
    if !view.skipped_untrusted.is_empty() {
        writeln!(out, "Skipped Untrusted:")?;
        for path in &view.skipped_untrusted {
            writeln!(out, "  ! {path}")?;
        }
    }

    writeln!(out)?;
    writeln!(
        out,
        "Default Model:    {}",
        view.default_model.as_deref().unwrap_or("<auto>")
    )?;
    if let Some(reasoning) = view.reasoning {
        writeln!(out, "Reasoning:        {reasoning:?}")?;
    }
    writeln!(out, "Permission Mode:  {}", view.permission_mode)?;
    writeln!(out, "Sandbox Mode:     {}", view.sandbox_mode)?;
    writeln!(out, "Policy Rules:     {}", view.rule_count)?;

    if !view.providers.is_empty() {
        writeln!(out)?;
        writeln!(out, "Providers ({}):", view.providers.len())?;
        for (name, p) in &view.providers {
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

    if !view.mcp_servers.is_empty() {
        writeln!(out)?;
        writeln!(out, "MCP Servers ({}):", view.mcp_servers.len())?;
        for (name, m) in &view.mcp_servers {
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
    writeln!(out, "Server Listen:    {}", view.server_listen)?;
    writeln!(
        out,
        "Server Token:     {}",
        if view.server_token_configured {
            "[configured]"
        } else {
            "<none>"
        }
    )?;
    writeln!(out, "Allow FullAccess: {}", view.allow_full_access)?;
    Ok(())
}
