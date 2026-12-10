//! Embedded coding sessions with durable history, recovery and runtime control.
//!
//! [`Runtime`] owns each session task and exposes a responsive [`SessionHandle`].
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
pub use permissions::{
    ApprovalChannel, ApprovalMode, ApprovalOptions, PermissionEffect, PermissionOptions,
    PermissionRule, ResourceMatcher, ToolSelector,
};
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
pub use options::{SessionOptions, SessionPersistence, WorkspaceOptions};
pub use projection::{ContextProjection, SessionEntry, SessionTree};
pub use prompt::PromptSnapshot;
pub use resources::InstructionSource;
pub use runtime::Runtime;
pub use session::{RuntimeEvent, SessionHandle, SessionStatus, SessionView, ToolExecutionView};
pub use skills::{PromptTemplate, ResourceCatalog, Skill};
