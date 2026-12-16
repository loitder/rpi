//! Dedicated `rpi serve` daemon and offline OpenAPI 3.1 exporter.

use crate::{
    args::{ServeArgs, ServeCommand},
    connect::resolve_cwd,
};
use anyhow::Context;
use rpi_server::{
    AuthToken, BootstrapOverrides, HttpServer, ServerHost, discover_config_path, openapi_doc,
};
use std::{fs, path::Path, process::ExitCode, sync::Arc};

pub(crate) async fn run(args: ServeArgs) -> anyhow::Result<ExitCode> {
    if let Some(ServeCommand::Openapi { out }) = args.command {
        export_openapi(out.as_deref())?;
        return Ok(ExitCode::SUCCESS);
    }

    let cwd = resolve_cwd(args.cwd.as_deref())?;
    let config_path = discover_config_path(args.config.as_deref(), &cwd).ok_or_else(|| {
        anyhow::anyhow!(
            "no rpi.json configuration found (checked --config, RPI_CONFIG, {}/rpi.json, and ~/.config/rpi/config.json)",
            cwd.display()
        )
    })?;

    let overrides = BootstrapOverrides {
        cwd: Some(cwd),
        session_dir: args.session_dir,
        listen: args.listen,
        token: args
            .token
            .filter(|t| !t.trim().is_empty())
            .map(AuthToken::new),
        allowed_roots: (!args.allowed_roots.is_empty()).then_some(args.allowed_roots),
        allowed_origins: (!args.allowed_origins.is_empty()).then_some(args.allowed_origins),
        idle_unload_seconds: args.idle_unload_seconds,
        allow_auto_approve: args.allow_auto_approve.then_some(true),
    };

    let host = ServerHost::from_config_file(&config_path, overrides)
        .await
        .with_context(|| {
            format!(
                "loading server configuration from {}",
                config_path.display()
            )
        })?;
    let server = HttpServer::bind(Arc::clone(host.core())).await?;
    eprintln!("rpi-server listening on {}", server.local_addr());

    let serve_result = server.serve_with_shutdown(shutdown_signal()).await;
    let shutdown_result = host.shutdown().await;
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
