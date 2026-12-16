//! Embedded coding sessions with durable Schema v3 history, recovery, lock-free store, and runtime control.
//!
//! [`Runtime`] owns each live session task and exposes a responsive [`SessionHandle`].
//! [`SessionStore`] provides lock-free read-only queries and session forking over persisted JSONL logs.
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
mod store;
pub mod tools;

pub use error::{RuntimeError, SessionError};
pub use extensions::Extension;
pub use options::{
    SessionOptions, SessionPersistence, WorkspaceOptions, apply_model_options_patch,
    reasoning_effort_from_level, reasoning_level_from_effort,
};
pub use permissions::{
    ApprovalChannel, ApprovalMode, ApprovalOptions, ModelSafetyClassifier, PermissionEffect,
    PermissionOptions, PermissionRule, ResourceMatcher, ToolSelector,
};
pub use projection::{ContextProjection, SessionEntry, SessionTree};
pub use prompt::PromptSnapshot;
pub use resources::InstructionSource;
pub use runtime::Runtime;
pub use session::{SessionHandle, SessionStatus, SessionView};
pub use skills::{ResourceCatalog, Skill};
pub use store::{ForkOptions, ItemQuery, RunQuery, SessionListFilter, SessionStore};
