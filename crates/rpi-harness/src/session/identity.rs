//! Prefixed entity ID generation and UTC timestamps conforming to `rpi-protocol`.
use rpi_protocol::{ApprovalId, ItemId, RunId, SessionId, Timestamp};
use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

pub(crate) fn timestamp_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

pub(crate) fn now_utc() -> Timestamp {
    Timestamp::now_utc()
}

fn fresh_suffix() -> String {
    let ts = timestamp_ms();
    let pid = std::process::id();
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{ts:012x}_{pid:04x}_{seq:06x}")
}

/// Generates a globally unique, time-ordered session identifier (`ses_*`).
pub(crate) fn fresh_session_id() -> SessionId {
    SessionId::from_suffix(fresh_suffix()).expect("generated session suffix is always valid")
}

/// Generates a globally unique, time-ordered approval identifier (`apr_*`).
pub(crate) fn fresh_approval_id() -> ApprovalId {
    ApprovalId::from_suffix(fresh_suffix()).expect("generated approval suffix is always valid")
}

/// Generates a globally unique, time-ordered SSE event identifier (`evt_*`).
pub(crate) fn fresh_event_id() -> String {
    format!("evt_{}", fresh_suffix())
}

/// Generates a unique live MCP connection identifier (`conn_*`).
pub(crate) fn fresh_connection_id() -> String {
    format!("conn_{}", fresh_suffix())
}

/// Constructs a session-scoped monotonic run identifier (`run_000001`, ...).
pub(crate) fn run_id_for_number(n: u64) -> RunId {
    RunId::from_suffix(format!("{n:06}")).expect("numeric run suffix is always valid")
}

/// Extracts the numeric counter from a run identifier if it uses our decimal format.
pub(crate) fn parse_run_number(id: &RunId) -> Option<u64> {
    id.suffix().parse::<u64>().ok()
}

/// Constructs a session-scoped monotonic item identifier (`itm_000001`, ...).
pub(crate) fn item_id_for_number(n: u64) -> ItemId {
    ItemId::from_suffix(format!("{n:06}")).expect("numeric item suffix is always valid")
}

/// Extracts the numeric counter from an item identifier if it uses our decimal format.
pub(crate) fn parse_item_number(id: &ItemId) -> Option<u64> {
    id.suffix().parse::<u64>().ok()
}
