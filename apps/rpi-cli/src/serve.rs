//! Dedicated `rpi serve` daemon and offline OpenAPI 3.1 exporter.

use crate::{
    args::{ServeArgs, ServeCommand},
    connect::resolve_cwd,
    doctor_cmd,
};
use anyhow::Context;
use rpi_client::daemon::{DaemonPidFile, EXPECTED_PROTOCOL_VERSION};
use rpi_server::{AuthToken, BootstrapOverrides, HttpServer, ServerHost, openapi_doc};
use std::{
    fs,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
};

struct PidFileGuard {
    path: PathBuf,
}

impl Drop for PidFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn write_pid_file(path: &Path, listen: &str) -> anyhow::Result<PidFileGuard> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("creating pid directory {}", parent.display()))?;
    }
    let meta = DaemonPidFile {
        pid: std::process::id(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        protocol_version: EXPECTED_PROTOCOL_VERSION.to_owned(),
        listen: Some(listen.to_owned()),
    };
    let encoded = serde_json::to_string_pretty(&meta).context("serializing daemon pid metadata")?;
    fs::write(path, format!("{encoded}\n"))
        .with_context(|| format!("writing pid file {}", path.display()))?;
    Ok(PidFileGuard {
        path: path.to_path_buf(),
    })
}

pub(crate) async fn run(args: ServeArgs) -> anyhow::Result<ExitCode> {
    if let Some(ServeCommand::Openapi { out }) = args.command {
        export_openapi(out.as_deref())?;
        return Ok(ExitCode::SUCCESS);
    }

    let cwd = resolve_cwd(args.cwd.as_deref())?;
    let overrides = BootstrapOverrides {
        cwd: Some(cwd.clone()),
        session_dir: args.session_dir,
        listen: args.listen,
        token: args
            .token
            .filter(|t| !t.trim().is_empty())
            .map(AuthToken::new),
        allowed_roots: (!args.allowed_roots.is_empty()).then_some(args.allowed_roots),
        allowed_origins: (!args.allowed_origins.is_empty()).then_some(args.allowed_origins),
        idle_unload_seconds: args.idle_unload_seconds,
        allow_full_access: args.allow_full_access.then_some(true),
        workspace_store_path: None,
    };

    let host_cfg = doctor_cmd::load_host_config(args.config.as_deref())
        .context("loading host server configuration")?;
    let host = ServerHost::from_host_config(host_cfg, overrides)
        .await
        .with_context(|| format!("starting server host in {}", cwd.display()))?;
    let server = HttpServer::bind(Arc::clone(host.core())).await?;
    let local_addr = server.local_addr().to_string();
    let _pid_guard = match args.pid_file.as_deref() {
        Some(path) => Some(write_pid_file(path, &local_addr)?),
        None => None,
    };

    // Ignore SIGHUP so a backgrounded daemon survives parent terminal disconnects cleanly.
    #[cfg(unix)]
    let _sighup_guard = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()).ok();

    eprintln!("rpi-server listening on {local_addr}");

    let serve_result = server.serve_with_shutdown(shutdown_signal()).await;
    let shutdown_result = host.shutdown().await;
    drop(_pid_guard);
    serve_result?;
    shutdown_result?;
    Ok(ExitCode::SUCCESS)
}

pub(crate) fn export_openapi(out: Option<&Path>) -> anyhow::Result<()> {
    let doc = openapi_doc();
    let json = serde_json::to_string_pretty(&doc).context("serializing OpenAPI 3.1 document")?;
    if let Some(path) = out {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        fs::write(path, format!("{json}\n"))
            .with_context(|| format!("writing {}", path.display()))?;
    } else {
        println!("{json}");
    }
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sigterm) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            let _ = sigterm.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::{Args, SubCommand};
    use clap::Parser;

    #[test]
    fn serve_openapi_exports_valid_openapi_3_1_file_without_model_config() {
        let dir = tempfile::tempdir().unwrap();
        let out_path = dir.path().join("openapi.json");
        let parsed = Args::try_parse_from([
            "rpi",
            "serve",
            "openapi",
            "--out",
            out_path.to_str().unwrap(),
        ])
        .unwrap();
        let Some(SubCommand::Serve(serve_args)) = parsed.command else {
            panic!("expected serve subcommand");
        };
        let Some(ServeCommand::Openapi { out }) = serve_args.command else {
            panic!("expected openapi subcommand");
        };
        export_openapi(out.as_deref()).unwrap();

        let text = fs::read_to_string(&out_path).unwrap();
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(json["openapi"], "3.1.0");
        assert!(json["paths"]["/v1/sessions"].is_object());
        assert!(json["paths"]["/v1/sessions/{sessionId}/runs"].is_object());
        assert!(json["paths"]["/v1/sessions/{sessionId}/skills/{name}/expand"].is_object());
        assert!(json["paths"]["/v1/approvals/{approvalId}/reply"].is_object());
        assert!(json["paths"]["/v1/events"].is_object());
    }
}
