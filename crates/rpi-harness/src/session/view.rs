use rpi_agent::AgentMessage;
use rpi_protocol::{DisplayEvent, RunId, RunResult, SessionId};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Current lifecycle of a session owned by a runner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SessionStatus {
    /// Accepting a new run or structural operations.
    Idle,
    /// Driving a model request or tool batch.
    Running,
    /// Cancellation was requested; started work is still settling.
    Cancelling,
    /// Storage failed; this runner will accept no further work.
    Faulted,
    /// Runner stopped after all started work settled.
    Closed,
}

/// Authoritative committed history plus the runner's current execution state.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SessionView {
    /// Stable conversation identity.
    pub session_id: SessionId,
    /// Canonical execution directory, independent of other sessions.
    pub cwd: PathBuf,
    /// Current lifecycle state.
    pub status: SessionStatus,
    /// Run still executing or settling, including when storage is faulted.
    pub active_run: Option<RunId>,
    /// Latest reliably settled result.
    pub last_run: Option<RunResult>,
    /// Last complete journal record; memory sessions retain a logical cursor only.
    pub record_seq: u64,
    /// Last display event cursor; distinct from the durable journal cursor.
    pub event_seq: u64,
    /// Active conversation path, containing only committed complete messages.
    pub messages: Vec<AgentMessage>,
    /// Most recent execution or storage diagnostic.
    pub error: Option<String>,
}

/// Best-effort display envelope; after lag, clients resynchronize from the snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RuntimeEvent {
    /// Conversation emitting this event.
    pub session_id: SessionId,
    /// Monotonic cursor within this runner, never a journal sequence number.
    pub event_seq: u64,
    /// Last committed journal position when this event was forwarded.
    pub record_seq: u64,
    /// Temporary display data or a committed run transition.
    pub event: DisplayEvent,
}
