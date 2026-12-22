//! Route 1 HTTP REST + SSE + OpenAPI 3.1 transport adapter powered by `axum`.

pub mod extract;
pub mod middleware;
pub mod openapi;
pub mod routes;

use crate::{
    config::ListenAddr,
    core::ServerCore,
    error::{ServerError, StartupError},
};
use axum::{
    Router,
    http::Uri,
    middleware as axum_mw,
    routing::{delete, get, post},
};
use std::{
    future::Future,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::net::TcpListener;

/// Builds the complete `axum::Router` for Route 1 HTTP REST, SSE, and OpenAPI 3.1 endpoints.
///
/// Middleware order (outermost to innermost):
/// 1. `X-Request-Id` generation/propagation + JSON error `requestId` stamping;
/// 2. Strict browser `Origin` validation and CORS headers;
/// 3. Bearer token authentication on `/v1/*` and `/openapi.json` (probes `/healthz`, `/readyz` exempt).
pub fn build_router(core: Arc<ServerCore>) -> Router {
    Router::new()
        // System, config & model discovery
        .route("/healthz", get(routes::system::healthz))
        .route("/readyz", get(routes::system::readyz))
        .route("/openapi.json", get(routes::system::openapi_json))
        .route("/v1/info", get(routes::system::server_info))
        .route("/v1/config", get(routes::system::public_config))
        .route("/v1/models", get(routes::system::list_models))
        // Sessions
        .route(
            "/v1/sessions",
            get(routes::sessions::list_sessions).post(routes::sessions::create_session),
        )
        .route(
            "/v1/sessions/resolve",
            get(routes::sessions::resolve_session_prefix),
        )
        .route("/v1/sessions/gc", post(routes::sessions::gc_sessions))
        .route(
            "/v1/sessions/repair",
            post(routes::sessions::repair_sessions),
        )
        .route(
            "/v1/sessions/{sessionId}",
            get(routes::sessions::get_session)
                .patch(routes::sessions::update_session)
                .delete(routes::sessions::delete_session),
        )
        .route(
            "/v1/sessions/{sessionId}/open",
            post(routes::sessions::open_session),
        )
        .route(
            "/v1/sessions/{sessionId}/close",
            post(routes::sessions::close_session),
        )
        .route(
            "/v1/sessions/{sessionId}/fork",
            post(routes::sessions::fork_session),
        )
        .route(
            "/v1/sessions/{sessionId}/export",
            get(routes::sessions::export_session),
        )
        .route(
            "/v1/sessions/{sessionId}/artifacts/{artifactId}",
            get(routes::sessions::get_artifact_raw),
        )
        .route(
            "/v1/sessions/{sessionId}/artifacts/{artifactId}/lines",
            get(routes::sessions::get_artifact_lines),
        )
        .route(
            "/v1/sessions/{sessionId}/resources",
            get(routes::sessions::session_resources),
        )
        .route(
            "/v1/sessions/{sessionId}/skills/{name}/expand",
            post(routes::sessions::expand_skill),
        )
        .route(
            "/v1/sessions/{sessionId}/permissions",
            get(routes::sessions::get_session_permissions)
                .patch(routes::sessions::update_session_permissions),
        )
        .route(
            "/v1/sessions/{sessionId}/permissions/grants",
            delete(routes::sessions::clear_session_grants),
        )
        .route(
            "/v1/sessions/{sessionId}/permissions/grants/{grantId}",
            delete(routes::sessions::revoke_session_grant),
        )
        // Items, context, pruning, compaction & tree
        .route(
            "/v1/sessions/{sessionId}/items",
            get(routes::sessions::list_items),
        )
        .route(
            "/v1/sessions/{sessionId}/context",
            get(routes::sessions::get_session_context),
        )
        .route(
            "/v1/sessions/{sessionId}/prune",
            post(routes::sessions::prune_session),
        )
        .route(
            "/v1/sessions/{sessionId}/compact",
            post(routes::sessions::compact_session),
        )
        .route(
            "/v1/sessions/{sessionId}/tree",
            get(routes::sessions::session_tree),
        )
        .route(
            "/v1/sessions/{sessionId}/nodes/{nodeId}",
            get(routes::sessions::session_node),
        )
        .route(
            "/v1/sessions/{sessionId}/checkout",
            post(routes::sessions::checkout_session),
        )
        // Runs & multi-step control
        .route(
            "/v1/sessions/{sessionId}/runs",
            get(routes::runs::list_runs).post(routes::runs::start_run),
        )
        .route(
            "/v1/sessions/{sessionId}/steps",
            get(routes::runs::list_steps),
        )
        .route(
            "/v1/sessions/{sessionId}/runs/{runId}",
            get(routes::runs::get_run),
        )
        .route(
            "/v1/sessions/{sessionId}/runs/{runId}/wait",
            get(routes::runs::wait_run),
        )
        .route(
            "/v1/sessions/{sessionId}/runs/{runId}/inputs",
            post(routes::runs::enqueue_input).delete(routes::runs::clear_inputs),
        )
        .route(
            "/v1/sessions/{sessionId}/runs/{runId}/cancel",
            post(routes::runs::cancel_run),
        )
        // Approvals
        .route("/v1/approvals", get(routes::approvals::list_approvals))
        .route(
            "/v1/approvals/{approvalId}",
            get(routes::approvals::get_approval),
        )
        .route(
            "/v1/approvals/{approvalId}/reply",
            post(routes::approvals::reply_approval),
        )
        // SSE real-time streams
        .route(
            "/v1/sessions/{sessionId}/events",
            get(routes::events::session_events),
        )
        .route("/v1/events", get(routes::events::global_events))
        .fallback(fallback_not_found)
        .layer(axum_mw::from_fn_with_state(
            Arc::clone(&core),
            middleware::auth_middleware,
        ))
        .layer(axum_mw::from_fn_with_state(
            Arc::clone(&core),
            middleware::origin_middleware,
        ))
        .layer(axum_mw::from_fn(middleware::request_id_middleware))
        .with_state(core)
}

async fn fallback_not_found(uri: Uri) -> ServerError {
    ServerError::RouteNotFound(format!("unknown endpoint: {}", uri.path()))
}

/// Resolved concrete address a bound [`HttpServer`] is actively listening on.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum BoundAddr {
    /// Bound TCP socket address (with ephemeral port resolved if `0` was configured).
    Tcp(SocketAddr),
    /// Bound Unix domain socket path.
    Unix(PathBuf),
}

impl std::fmt::Display for BoundAddr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Tcp(addr) => write!(f, "http://{addr}"),
            Self::Unix(path) => write!(f, "unix://{}", path.display()),
        }
    }
}

#[cfg(unix)]
struct UnixSocketGuard {
    path: PathBuf,
}

#[cfg(unix)]
impl Drop for UnixSocketGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

enum BoundListener {
    Tcp(TcpListener),
    #[cfg(unix)]
    Unix {
        listener: tokio::net::UnixListener,
        _guard: UnixSocketGuard,
    },
}

/// Bound HTTP/SSE server ready to serve traffic over TCP or a `0600` Unix domain socket.
pub struct HttpServer {
    core: Arc<ServerCore>,
    listener: BoundListener,
    bound_addr: BoundAddr,
}

impl std::fmt::Debug for HttpServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpServer")
            .field("bound_addr", &self.bound_addr)
            .finish_non_exhaustive()
    }
}

impl HttpServer {
    /// Validates configuration and binds the configured TCP or Unix domain socket listener.
    ///
    /// On Unix domain sockets:
    /// - Rejects startup with [`StartupError::UnixSocketInUse`] if an active listener responds;
    /// - Removes stale unreferenced socket files before binding;
    /// - Sets socket permissions to `0600` immediately after bind and removes the file on drop.
    ///
    /// # Errors
    /// Returns [`StartupError`] on invalid config, missing auth token for non-loopback TCP,
    /// active Unix socket conflict, or OS bind/chmod failure.
    pub async fn bind(core: Arc<ServerCore>) -> Result<Self, StartupError> {
        core.config().validate()?;
        let listen = core.config().listen.clone();
        match listen {
            ListenAddr::Tcp(addr) => {
                let listener =
                    TcpListener::bind(addr)
                        .await
                        .map_err(|source| StartupError::Bind {
                            target: addr.to_string(),
                            source,
                        })?;
                let local = listener.local_addr().map_err(|source| StartupError::Bind {
                    target: addr.to_string(),
                    source,
                })?;
                Ok(Self {
                    core,
                    listener: BoundListener::Tcp(listener),
                    bound_addr: BoundAddr::Tcp(local),
                })
            }
            ListenAddr::Unix(path) => bind_unix(core, &path).await,
        }
    }

    /// Returns the concrete bound address (resolving ephemeral TCP port `0`).
    #[must_use]
    pub fn local_addr(&self) -> &BoundAddr {
        &self.bound_addr
    }

    /// Returns the shared [`ServerCore`] backing this server.
    #[must_use]
    pub fn core(&self) -> &Arc<ServerCore> {
        &self.core
    }

    /// Serves requests until `shutdown_signal` resolves, then gracefully drains sessions and tasks.
    ///
    /// # Errors
    /// Returns [`ServerError::Internal`] if the underlying listener encounters a fatal I/O error
    /// or session shutdown reports a task fault.
    pub async fn serve_with_shutdown<F>(self, shutdown_signal: F) -> Result<(), ServerError>
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let core = Arc::clone(&self.core);
        let unloader = core.start_idle_unloader();
        let router = build_router(Arc::clone(&core));

        let shutdown_core = Arc::clone(&core);
        let graceful = async move {
            shutdown_signal.await;
            let _ = shutdown_core.shutdown().await;
        };

        let serve_result = match self.listener {
            BoundListener::Tcp(listener) => axum::serve(listener, router)
                .with_graceful_shutdown(graceful)
                .await
                .map_err(|err| ServerError::Internal(format!("HTTP server failed: {err}"))),
            #[cfg(unix)]
            BoundListener::Unix { listener, _guard } => {
                let res = axum::serve(listener, router)
                    .with_graceful_shutdown(graceful)
                    .await
                    .map_err(|err| {
                        ServerError::Internal(format!("Unix HTTP server failed: {err}"))
                    });
                drop(_guard);
                res
            }
        };

        let core_shutdown = core.shutdown().await;
        if let Some(task) = unloader {
            let _ = task.await;
        }
        serve_result?;
        core_shutdown
    }
}

#[cfg(unix)]
async fn bind_unix(core: Arc<ServerCore>, path: &Path) -> Result<HttpServer, StartupError> {
    use std::os::unix::fs::PermissionsExt;

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|source| StartupError::Bind {
                target: parent.display().to_string(),
                source,
            })?;
    }

    if path.exists() {
        // Probe whether another live listener owns this socket before unlinking.
        match tokio::net::UnixStream::connect(path).await {
            Ok(_) => return Err(StartupError::UnixSocketInUse(path.to_path_buf())),
            Err(_) => {
                tokio::fs::remove_file(path)
                    .await
                    .map_err(|source| StartupError::Bind {
                        target: path.display().to_string(),
                        source,
                    })?;
            }
        }
    }

    let listener = tokio::net::UnixListener::bind(path).map_err(|source| StartupError::Bind {
        target: path.display().to_string(),
        source,
    })?;
    let guard = UnixSocketGuard {
        path: path.to_path_buf(),
    };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(|source| {
        StartupError::Bind {
            target: path.display().to_string(),
            source,
        }
    })?;

    Ok(HttpServer {
        core,
        listener: BoundListener::Unix {
            listener,
            _guard: guard,
        },
        bound_addr: BoundAddr::Unix(path.to_path_buf()),
    })
}

#[cfg(not(unix))]
async fn bind_unix(_core: Arc<ServerCore>, path: &Path) -> Result<HttpServer, StartupError> {
    Err(StartupError::InvalidConfig(format!(
        "unix domain sockets (`{}`) are not supported on this platform",
        path.display()
    )))
}
