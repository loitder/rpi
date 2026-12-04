//! Token accounting; unknown quantities remain unknown.
use serde::{Deserialize, Serialize};
/// A full snapshot of currently known token counts. Subtotals overlap totals.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// Total input including cache reads and writes.
    pub input_tokens: Option<u64>,
    /// Total output including reasoning tokens.
    pub output_tokens: Option<u64>,
    /// Cached input reads.
    pub cache_read_tokens: Option<u64>,
    /// Cached input writes.
    pub cache_write_tokens: Option<u64>,
    /// Reasoning output subset.
    pub reasoning_tokens: Option<u64>,
}
impl Usage {
    /// Returns a total only when both totals are known and their sum fits.
    pub fn total_tokens(&self) -> Option<u64> {
        self.input_tokens?.checked_add(self.output_tokens?)
    }
}
