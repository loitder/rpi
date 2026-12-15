//! Background idle session auto-unloader and graceful server shutdown orchestration.

use crate::core::ServerCore;
use rpi_protocol::{SessionCloseReason, SessionStatus};
use std::{sync::Arc, time::Duration};
use tokio::task::JoinHandle;

/// Spawns the periodic idle-unload sweep task when `idle_unload.idle_timeout` is configured.
pub(crate) fn spawn_idle_unloader(core: Arc<ServerCore>) -> Option<JoinHandle<()>> {
    let idle_timeout = core.config().idle_unload.idle_timeout?;
    let interval_dur = core.config().idle_unload.sweep_interval;
    Some(tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval_dur);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // Skip the immediate first tick so freshly created sessions are not swept at t=0.
        ticker.tick().await;
        loop {
            tokio::select! {
                _ = core.shutdown_notified() => break,
                _ = ticker.tick() => {
                    sweep_idle_sessions(&core, idle_timeout).await;
                }
            }
        }
    }))
}

/// Scans loaded sessions and unloads any that are idle, have zero active subscribers, and have
/// exceeded `idle_timeout`, releasing their exclusive JSONL write locks.
pub(crate) async fn sweep_idle_sessions(core: &ServerCore, idle_timeout: Duration) {
    let handles = core.runtime().loaded_handles().await;
    for handle in handles {
        let sid = handle.session_id();
        let snap = handle.snapshot();
        if snap.session.status != SessionStatus::Idle {
            continue;
        }
        if core.event_hub().active_subscribers(sid) > 0 {
            continue;
        }
        let Some(elapsed) = core.event_hub().idle_elapsed(sid) else {
            continue;
        };
        if elapsed < idle_timeout {
            continue;
        }
        match core
            .close_session_with_reason(sid, false, SessionCloseReason::IdleTimeout)
            .await
        {
            Ok(()) => {
                tracing::info!(session_id = %sid, "unloaded idle session after timeout");
            }
            Err(err) => {
                tracing::debug!(
                    session_id = %sid,
                    error = %err,
                    "skipped idle unload (session became active or closed concurrently)"
                );
            }
        }
    }
}
