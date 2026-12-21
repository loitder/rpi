//! Background idle/draft session sweeping and LRU eviction orchestration.

use crate::core::ServerCore;
use rpi_protocol::{SessionCloseReason, SessionStatus, SessionStorage};
use std::{sync::Arc, time::Duration};
use tokio::task::JoinHandle;

/// Spawns the periodic idle/draft sweep task when either `idle_unload.idle_timeout` or
/// `sessions.draft_ttl` is configured.
pub(crate) fn spawn_idle_unloader(core: Arc<ServerCore>) -> Option<JoinHandle<()>> {
    let idle_timeout = core.config().idle_unload.idle_timeout;
    let draft_ttl = core.config().sessions.draft_ttl;
    if idle_timeout.is_none() && draft_ttl.is_none() {
        return None;
    }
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
                    sweep_sessions(&core, idle_timeout, draft_ttl).await;
                }
            }
        }
    }))
}

/// Scans loaded sessions and unloads any unsubscribed idle sessions exceeding either `draft_ttl`
/// (for unmaterialized `Draft` sessions) or `idle_timeout` (for all idle sessions).
pub(crate) async fn sweep_sessions(
    core: &ServerCore,
    idle_timeout: Option<Duration>,
    draft_ttl: Option<Duration>,
) {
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
        let effective_timeout = match (snap.session.storage, draft_ttl, idle_timeout) {
            (SessionStorage::Draft, Some(d), Some(i)) => Some(d.min(i)),
            (SessionStorage::Draft, Some(d), None) => Some(d),
            (_, _, i) => i,
        };
        let Some(timeout) = effective_timeout else {
            continue;
        };
        if elapsed < timeout {
            continue;
        }
        match core
            .close_session_with_reason(sid, false, SessionCloseReason::IdleTimeout)
            .await
        {
            Ok(()) => {
                tracing::info!(
                    session_id = %sid,
                    storage = ?snap.session.storage,
                    "unloaded idle session after timeout"
                );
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

/// If the number of loaded sessions has reached `max_loaded_sessions`, evicts the least-recently-used
/// unsubscribed idle session(s) with `SessionCloseReason::Evicted` until room is available.
///
/// Active runs and sessions with live subscribers are never forcibly interrupted.
pub(crate) async fn evict_lru_if_needed(core: &ServerCore) {
    let max_loaded = core.config().sessions.max_loaded_sessions;
    let handles = core.runtime().loaded_handles().await;
    if handles.len() < max_loaded {
        return;
    }
    let to_evict = handles.len().saturating_sub(max_loaded).saturating_add(1);
    let mut candidates: Vec<(Duration, rpi_protocol::SessionId)> = handles
        .into_iter()
        .filter_map(|handle| {
            let sid = handle.session_id();
            let snap = handle.snapshot();
            if snap.session.status != SessionStatus::Idle {
                return None;
            }
            if core.event_hub().active_subscribers(sid) > 0 {
                return None;
            }
            let elapsed = core.event_hub().idle_elapsed(sid).unwrap_or(Duration::ZERO);
            Some((elapsed, sid.clone()))
        })
        .collect();
    // Longest idle first (LRU).
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    for (_, sid) in candidates.into_iter().take(to_evict) {
        match core
            .close_session_with_reason(&sid, false, SessionCloseReason::Evicted)
            .await
        {
            Ok(()) => {
                tracing::info!(session_id = %sid, "evicted idle LRU session");
            }
            Err(err) => {
                tracing::debug!(
                    session_id = %sid,
                    error = %err,
                    "skipped LRU eviction (session became busy or closed concurrently)"
                );
            }
        }
    }
}
