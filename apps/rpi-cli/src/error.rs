use thiserror::Error;

#[derive(Debug, Error)]
#[error("{0}")]
pub(crate) struct InvalidInput(pub String);

pub(crate) fn invalid(message: &str) -> InvalidInput {
    InvalidInput(message.into())
}
