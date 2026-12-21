//! Single-owner coding conversations and their command handles.
mod approval;
mod command;
mod handle;
pub(crate) mod input;
pub(crate) mod owner;
mod view;

pub use command::OpenSessionOverrides;
pub use handle::SessionHandle;
pub(crate) use input::{plain_message, plain_messages};
pub(crate) use owner::Session;
pub use view::{SessionStatus, SessionView};
