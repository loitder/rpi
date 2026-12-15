//! Single-owner coding conversations and their command handles.
mod approval;
mod command;
mod handle;
pub(crate) mod identity;
mod input;
pub(crate) mod owner;
pub(crate) mod persistence;
pub(crate) mod record;
pub(crate) mod state;
mod view;

pub use handle::SessionHandle;
pub(crate) use input::{plain_message, plain_messages};
pub(crate) use owner::Session;
pub use view::{SessionStatus, SessionView};
