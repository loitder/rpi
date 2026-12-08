//! Process-local unique suffixes and record timestamps.
use rpi_protocol::SessionId;
use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) fn timestamp_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

pub(crate) fn fresh_id() -> SessionId {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    SessionId(format!(
        "{:x}-{:x}-{:x}",
        timestamp_ms(),
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ))
}
