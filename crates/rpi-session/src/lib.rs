//! Pure synchronous Schema v4 session persistence, immutable conversation tree, deterministic
//! state machine, artifact store, and lock-free multi-session store.
//!
//! `rpi-session` is a horizontal component with zero `tokio`, `rpi-ai`, `rpi-agent`, `rpi-policy`,
//! or `rpi-config` dependencies. Asynchronous hosts (`rpi-harness` and `rpi-server`) invoke it at
//! their own concurrency boundaries.

mod artifacts;
mod error;
mod identity;
mod log;
mod record;
mod state;
mod storage;
mod store;
mod tree;

pub use artifacts::{
    ArtifactBlob, ArtifactStore, DEFAULT_MEMORY_ARTIFACT_LIMIT_BYTES, StoredArtifact,
};
pub use error::StoreError;
pub use identity::{
    detect_workspace_identity, fresh_approval_id, fresh_artifact_id, fresh_event_id,
    fresh_session_id, item_id_for_number, parse_item_number, parse_run_number, run_id_for_number,
};
pub use log::{CommittedRecord, CreateSessionOptions, OpenedSession, SessionLog};
pub use record::{
    ArchiveUpdate, ContextPrunedEvent, EnvironmentSnapshot, FrozenEnvironment, InputQueuedEvent,
    InstructionEntry, LogEvent, LogPayload, LogRecord, ModelWindowSnapshot, PermissionDecidedEvent,
    PruneTarget, RecordedToolCall, RunAcceptedEvent, RuntimeEnvSnapshot, SCHEMA_VERSION,
    SessionHeader, SessionMetadataPatch, StepCompletedEvent, TaggedHeader, TitleUpdate,
    ToolSettledEvent,
};
pub use rpi_protocol::node::{
    AssistantBlock, AssistantNode, CompactionNode, DiscoveredInstruction, EnvDelta, HistoryNode,
    ModelOrigin, NodeKind, NodePayload, StoredPart, ToolResultNode, UserNode, WorkingSet,
};
pub use rpi_protocol::{
    BudgetSource, ContextBreakdownSummary, PruneReason, SkillRef, StepContextSummary,
};
pub use state::{
    ItemQuery, LastStepTelemetry, LiveSessionOverlay, QueuedInput, RunQuery, SessionState,
    StepQuery, ToolCallState,
};
pub use storage::SessionMeta;
pub use store::{
    ExportOptions, ForkOptions, OfflineMetadataPatch, SessionListQuery, SessionStore,
    matches_session_filter, paginate_sessions,
};
pub use tree::SessionTree;
