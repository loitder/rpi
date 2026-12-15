//! Unified token usage accounting aggregated across steps, runs, and sessions.

use serde::{Deserialize, Serialize};

/// Token counts reported by model steps and rolled up across runs and sessions.
///
/// Unknown counters remain `None`. Subtotals such as `cache_read_tokens`, `cache_write_tokens`,
/// and `reasoning_tokens` may overlap `input_tokens` and `output_tokens`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    /// Total input tokens (including cached reads/writes when reported by the provider).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    /// Total output tokens (including reasoning tokens when reported by the provider).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    /// Cached input tokens read from prompt cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
    /// Input tokens written into prompt cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u64>,
    /// Output tokens spent on model reasoning/thinking.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
    /// Total token count (`input_tokens + output_tokens`), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
}

impl Usage {
    /// Returns `true` when every token counter is unknown (`None`).
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.input_tokens.is_none()
            && self.output_tokens.is_none()
            && self.cache_read_tokens.is_none()
            && self.cache_write_tokens.is_none()
            && self.reasoning_tokens.is_none()
            && self.total_tokens.is_none()
    }

    /// Returns `total_tokens` when present, or `input_tokens + output_tokens` when both are known.
    #[must_use]
    pub const fn compute_total(&self) -> Option<u64> {
        if let Some(total) = self.total_tokens {
            return Some(total);
        }
        match (self.input_tokens, self.output_tokens) {
            (Some(input), Some(output)) => input.checked_add(output),
            _ => None,
        }
    }

    /// Accumulates token counts from `other` into `self` using saturating addition.
    ///
    /// Unknown counters stay `None` when both sides are `None`.
    pub fn accumulate(&mut self, other: &Usage) {
        let lhs_was_empty = self.is_empty();
        let lhs_total = self.total_tokens;
        let lhs_computed = self.compute_total();
        let rhs_is_empty = other.is_empty();
        let rhs_total = other.total_tokens;
        let rhs_computed = other.compute_total();

        add_opt(&mut self.input_tokens, other.input_tokens);
        add_opt(&mut self.output_tokens, other.output_tokens);
        add_opt(&mut self.cache_read_tokens, other.cache_read_tokens);
        add_opt(&mut self.cache_write_tokens, other.cache_write_tokens);
        add_opt(&mut self.reasoning_tokens, other.reasoning_tokens);

        self.total_tokens = match (lhs_total, rhs_total) {
            (Some(a), Some(b)) => Some(a.saturating_add(b)),
            (None, None) => None,
            (Some(a), None) => {
                if rhs_is_empty {
                    Some(a)
                } else {
                    rhs_computed.map(|b| a.saturating_add(b))
                }
            }
            (None, Some(b)) => {
                if lhs_was_empty {
                    Some(b)
                } else {
                    lhs_computed.map(|a| a.saturating_add(b))
                }
            }
        };
    }
}

fn add_opt(target: &mut Option<u64>, delta: Option<u64>) {
    if let Some(value) = delta {
        *target = Some(target.map_or(value, |current| current.saturating_add(value)));
    }
}
