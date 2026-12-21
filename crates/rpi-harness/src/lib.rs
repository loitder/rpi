//! Embedded coding sessions with durable Schema v4 history, recovery, artifacts, and runtime control.
//!
//! [`Runtime`] owns each live session task and exposes a responsive [`SessionHandle`].
//! Persistence, lock-free store queries, forking, artifacts, and Schema v4 JSONL management are
//! delegated to [`rpi_session`].
//! A session exclusively owns its history and persistence; per-run Core agents
//! submit reliable facts through acknowledged requests. Local tools are not
//! a sandbox: absolute paths, parent paths, shell commands and symlinks can access
//! resources outside the working directory. Keep awaiting a cancelled run so
//! started commands can be killed, reaped and paired with their tool results.
mod compaction;
mod display;
mod error;
mod execution;
mod extensions;
pub mod mcp;
mod options;
mod permissions;
mod policy;
mod projection;
mod prompt;
mod resources;
mod run_policy;
mod runtime;
mod session;
mod skills;
pub mod tools;

pub use error::{RuntimeError, SessionError};
pub use extensions::Extension;
pub use options::{
    SessionOptions, SessionPersistence, WorkspaceOptions, apply_model_options_patch,
    reasoning_effort_from_level, reasoning_level_from_effort,
};
pub use permissions::{
    ApprovalChannel, ApprovalMode, ApprovalOptions, PermissionOptions, RulePersister,
    rule_config_from_dto, rule_config_to_dto,
};
pub use projection::ContextProjection;
pub use prompt::PromptSnapshot;
pub use resources::InstructionSource;
pub use rpi_session::{ArtifactBlob, ArtifactStore, ItemQuery, RunQuery, StoreError};
pub use runtime::Runtime;
pub use session::{OpenSessionOverrides, SessionHandle, SessionStatus, SessionView};
pub use skills::{ResourceCatalog, Skill};
