/// A session identity contains an empty value or unsupported filename characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseSessionIdError;

impl std::fmt::Display for ParseSessionIdError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("session id must contain only letters, digits, underscores or hyphens")
    }
}

impl std::error::Error for ParseSessionIdError {}
