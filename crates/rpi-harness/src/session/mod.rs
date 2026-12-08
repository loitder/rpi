//! Single-owner coding conversations and their command handles.
mod command;
mod handle;
mod identity;
mod input;
pub(crate) mod owner;
mod persistence;
mod record;
mod state;
mod view;

pub use handle::SessionHandle;
pub(crate) use input::{plain_message, plain_messages};
pub(crate) use owner::Session;
pub use owner::{SessionPersistence, SessionSpec};
pub use view::{RuntimeEvent, SessionStatus, SessionView};
