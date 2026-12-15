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

    /// Accumulates token counts from `other` into `self` using saturating addition.
    ///
    /// Each counter preserves `None` when both `self` and `other` are `None`.
    /// Once either side reports a known (`Some`) count, the counter becomes `Some`
    /// and sums known values with [`u64::saturating_add`].
    pub fn accumulate(&mut self, other: &Usage) {
        add_opt(&mut self.input_tokens, other.input_tokens);
        add_opt(&mut self.output_tokens, other.output_tokens);
        add_opt(&mut self.cache_read_tokens, other.cache_read_tokens);
        add_opt(&mut self.cache_write_tokens, other.cache_write_tokens);
        add_opt(&mut self.reasoning_tokens, other.reasoning_tokens);
    }
}

fn add_opt(target: &mut Option<u64>, delta: Option<u64>) {
    if let Some(value) = delta {
        *target = Some(target.map_or(value, |current| current.saturating_add(value)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accumulate_preserves_unknowns_sums_knowns_and_saturates() {
        let mut total = Usage::default();
        total.accumulate(&Usage::default());
        assert_eq!(total, Usage::default());

        total.accumulate(&Usage {
            input_tokens: Some(10),
            output_tokens: Some(5),
            cache_read_tokens: None,
            cache_write_tokens: Some(2),
            reasoning_tokens: None,
        });
        assert_eq!(
            total,
            Usage {
                input_tokens: Some(10),
                output_tokens: Some(5),
                cache_read_tokens: None,
                cache_write_tokens: Some(2),
                reasoning_tokens: None,
            }
        );

        total.accumulate(&Usage {
            input_tokens: Some(20),
            output_tokens: None,
            cache_read_tokens: Some(4),
            cache_write_tokens: None,
            reasoning_tokens: Some(3),
        });
        assert_eq!(
            total,
            Usage {
                input_tokens: Some(30),
                output_tokens: Some(5),
                cache_read_tokens: Some(4),
                cache_write_tokens: Some(2),
                reasoning_tokens: Some(3),
            }
        );

        total.accumulate(&Usage {
            input_tokens: Some(u64::MAX),
            ..Default::default()
        });
        assert_eq!(total.input_tokens, Some(u64::MAX));
    }
}
