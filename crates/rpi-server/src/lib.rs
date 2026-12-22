//! Unified control-plane server for `rpi`.
//!
//! `rpi-server` cleanly separates its transport-independent [`ServerCore`] from the Route 1
//! HTTP REST + SSE + OpenAPI 3.1 adapter in [`http`]. Future Route 2 transports (JSON-RPC 2.0 /
//! ACP over `stdio://` or `ws://`) can invoke every operation on [`ServerCore`] directly without
//! touching `rpi-harness`, `rpi-agent`, or `rpi-ai`.
//!
//! All configuration discovery and TOML parsing live exclusively in `rpi-config`; [`bootstrap`]
//! only assembles an already-loaded [`rpi_config::HostConfig`] into runtime objects.

pub mod bootstrap;
pub mod config;
pub mod core;
pub mod error;
pub mod http;

pub use bootstrap::{BootstrapOverrides, ServerHost, assemble_from_host_config};
pub use config::{
    AuthConfig, AuthToken, DEFAULT_EVENT_CHANNEL_CAPACITY, DEFAULT_EVENT_REPLAY_CAPACITY,
    DEFAULT_IDLE_SWEEP_INTERVAL, DEFAULT_LISTEN_PORT, DEFAULT_MAX_STEPS, IdleUnloadConfig,
    ListenAddr, PolicyCeiling, ServerConfig, SessionsLifecycleConfig,
};
pub use core::{
    ListSessionsFilter, ServerCore,
    approvals::ApprovalIndex,
    events::{EventHub, EventStream},
    idempotency::IdempotencyStore,
    models::{ModelProfile, ModelRegistry},
};
pub use error::{ParseListenAddrError, ServerError, StartupError};
pub use http::{BoundAddr, HttpServer, build_router, openapi::openapi_doc};
pub use rpi_harness::{ArtifactBlob, ItemQuery, RunQuery, StepQuery};
