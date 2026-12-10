//! Single-owner coding conversations and their command handles.
mod approval;
mod command;
mod handle;
pub(crate) mod identity;
mod input;
pub(crate) mod owner;
mod persistence;
mod record;
mod state;
mod view;

pub use handle::SessionHandle;
pub(crate) use input::{plain_message, plain_messages};
pub(crate) use owner::Session;
pub use view::{RuntimeEvent, SessionStatus, SessionView, ToolExecutionView};
