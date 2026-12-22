//! Adaptive proportional + clamped window budgets, deterministic UTF-8 token estimation,
//! and dual-source (`ProviderAnchored` vs `Estimated`) pre-step input token accounting.

use super::ContextOptions;
use rpi_protocol::{BudgetSource, ContextBreakdownView, ItemId, Timestamp};
use rpi_session::SessionState;

/// Fixed conservative token bucket charged per externalized image part.
pub const IMAGE_TOKEN_BUCKET: u64 = 1_600;

/// Per-message framing / role envelope overhead in tokens.
pub const MESSAGE_ENVELOPE_TOKENS: u64 = 4;

/// Adaptive token watermarks and intervals derived from a known `context_window`.
///
/// When a custom model does not declare `context_window`, [`WindowBudget::compute`] returns
/// `None` so proactive ratio watermarks disable cleanly while Layer 1, manual operations,
/// and Layer 4 overflow recovery remain active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowBudget {
    /// Total model context window in tokens.
    pub context_window: u64,
    /// Reserved maximum output tokens per step.
    pub max_output_tokens: u64,
    /// Safety buffer tokens reserved to absorb local estimation drift.
    pub safety_reserve_tokens: u64,
    /// Usable input token capacity (`context_window - max_output_tokens - safety_reserve_tokens`).
    pub usable_input_tokens: u64,
    /// Soft watermark triggering automatic Layer 2 prune evaluation (`usable * prune_trigger_ratio`).
    pub prune_at_tokens: u64,
    /// Hysteresis stop line (`usable * 0.50`) leaving a 15% cache-stable runway after pruning.
    pub prune_target_tokens: u64,
    /// Recent thermal protection window (`(usable * 0.20).clamp(8_000, 40_000)` unless overridden).
    pub prune_protect_tokens: u64,
    /// Minimum net reclaim threshold (`(usable * 0.12).clamp(4_000, 20_000)` unless overridden).
    pub prune_min_reclaim: u64,
    /// Hard watermark triggering automatic Layer 3 compaction (`usable * compact_trigger_ratio`).
    pub compact_at_tokens: u64,
    /// Recent verbatim tail budget retained across compaction (`(usable * 0.15).clamp(6_000, 24_000)` unless overridden).
    pub compact_keep_tokens: u64,
}

impl WindowBudget {
    /// Computes adaptive window watermarks using proportional scaling with clamped bounds.
    #[must_use]
    pub fn compute(
        context_window: Option<u64>,
        max_output_tokens: Option<u64>,
        opts: &ContextOptions,
    ) -> Option<Self> {
        let cw = context_window.filter(|&w| w > 0)?;
        let max_out = max_output_tokens.unwrap_or(0);
        let safety_reserve_tokens = opts
            .safety_reserve_tokens
            .unwrap_or_else(|| scale_ratio(cw, 0.10).clamp(4_000, 20_000))
            .min(cw);
        let usable_input_tokens = cw.saturating_sub(max_out.saturating_add(safety_reserve_tokens));

        let prune_at_tokens = scale_ratio(usable_input_tokens, opts.prune_trigger_ratio);
        let prune_target_tokens = scale_ratio(usable_input_tokens, 0.50);
        let prune_protect_tokens = opts
            .prune_protect_recent_tokens
            .unwrap_or_else(|| scale_ratio(usable_input_tokens, 0.20).clamp(8_000, 40_000));
        let prune_min_reclaim = opts
            .prune_min_reclaim_tokens
            .unwrap_or_else(|| scale_ratio(usable_input_tokens, 0.12).clamp(4_000, 20_000));
        let compact_at_tokens = scale_ratio(usable_input_tokens, opts.compact_trigger_ratio);
        let compact_keep_tokens = opts
            .compact_keep_recent_tokens
            .unwrap_or_else(|| scale_ratio(usable_input_tokens, 0.15).clamp(6_000, 24_000));

        Some(Self {
            context_window: cw,
            max_output_tokens: max_out,
            safety_reserve_tokens,
            usable_input_tokens,
            prune_at_tokens,
            prune_target_tokens,
            prune_protect_tokens,
            prune_min_reclaim,
            compact_at_tokens,
            compact_keep_tokens,
        })
    }
}

#[inline]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]
fn scale_ratio(tokens: u64, ratio: f64) -> u64 {
    if ratio <= 0.0 || tokens == 0 {
        return 0;
    }
    ((tokens as f64) * ratio) as u64
}

/// Deterministic zero-dependency UTF-8 token estimator.
///
/// Charges `1.5 chars/token` for CJK / fullwidth characters and `3.5 chars/token` for ASCII / code /
/// other Unicode scalar values, rounding up (`0` for empty strings, at least `1` for non-empty).
#[must_use]
pub fn estimate_text_tokens(text: &str) -> u64 {
    if text.is_empty() {
        return 0;
    }
    let mut cjk: u128 = 0;
    let mut other: u128 = 0;
    for ch in text.chars() {
        if is_cjk_or_fullwidth(ch) {
            cjk += 1;
        } else {
            other += 1;
        }
    }
    // cjk / 1.5 + other / 3.5 == (14 * cjk + 6 * other) / 21
    let numerator = cjk
        .saturating_mul(14)
        .saturating_add(other.saturating_mul(6));
    let ceil_tokens = numerator.div_ceil(21);
    u64::try_from(ceil_tokens).unwrap_or(u64::MAX).max(1)
}

#[inline]
const fn is_cjk_or_fullwidth(ch: char) -> bool {
    matches!(
        ch,
        '\u{2E80}'..='\u{9FFF}'
            | '\u{AC00}'..='\u{D7AF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{FE10}'..='\u{FE6F}'
            | '\u{FF01}'..='\u{FF60}'
            | '\u{FFE0}'..='\u{FFE6}'
            | '\u{20000}'..='\u{323AF}'
    )
}

/// Resolves current input tokens using the dual-source `ProviderAnchored` vs `Estimated` model.
///
/// Uses `BudgetSource::ProviderAnchored` (`measured + delta_after_head_before`) when all 4
/// invariants hold on `state.last_step_telemetry()`:
/// 1. `telemetry.usage.input_tokens` is `Some(measured)` (`> 0`);
/// 2. `telemetry.model_id == current_model_id` and `telemetry.context.prefix_hash == current_prefix_hash`;
/// 3. `telemetry.head_before` lies on the active branch (`None` matches an empty pre-step root);
/// 4. No `ContextPruned`, `CompactionNode`, or `BranchSelected` occurred after `telemetry.record_seq`.
///
/// Falls back to `(breakdown.total(), BudgetSource::Estimated)` whenever any invariant does not hold.
#[must_use]
pub fn resolve_input_tokens(
    state: &SessionState,
    current_model_id: &str,
    current_prefix_hash: &str,
    breakdown: &ContextBreakdownView,
    per_node_estimated_tokens: &[(ItemId, u64)],
) -> (u64, BudgetSource) {
    let Some(telemetry) = state.last_step_telemetry() else {
        return (breakdown.total(), BudgetSource::Estimated);
    };
    let Some(measured) = telemetry.usage.input_tokens.filter(|&n| n > 0) else {
        return (breakdown.total(), BudgetSource::Estimated);
    };
    if telemetry.model_id != current_model_id {
        return (breakdown.total(), BudgetSource::Estimated);
    }
    let Some(step_ctx) = &telemetry.context else {
        return (breakdown.total(), BudgetSource::Estimated);
    };
    if step_ctx.prefix_hash != current_prefix_hash {
        return (breakdown.total(), BudgetSource::Estimated);
    }
    if state.has_context_invalidation_after(telemetry.record_seq) {
        return (breakdown.total(), BudgetSource::Estimated);
    }

    let delta_tokens = match &telemetry.head_before {
        None => per_node_estimated_tokens
            .iter()
            .fold(0_u64, |acc, (_, tok)| acc.saturating_add(*tok)),
        Some(anchor_id) => {
            let Some(pos) = per_node_estimated_tokens
                .iter()
                .position(|(id, _)| id == anchor_id)
            else {
                return (breakdown.total(), BudgetSource::Estimated);
            };
            per_node_estimated_tokens[pos + 1..]
                .iter()
                .fold(0_u64, |acc, (_, tok)| acc.saturating_add(*tok))
        }
    };

    (
        measured.saturating_add(delta_tokens),
        BudgetSource::ProviderAnchored,
    )
}

/// Parses an ISO-8601 UTC [`Timestamp`] into Unix epoch seconds, if well-formed.
#[must_use]
pub(crate) fn timestamp_to_unix_seconds(ts: &Timestamp) -> Option<i64> {
    let s = ts.as_str();
    if s.len() < 20 || !s.ends_with('Z') {
        return None;
    }
    let year: i32 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    let hour: i64 = s.get(11..13)?.parse().ok()?;
    let minute: i64 = s.get(14..16)?.parse().ok()?;
    let second: i64 = s.get(17..19)?.parse().ok()?;
    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + hour * 3_600 + minute * 60 + second)
}

const fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let y = year as i64 - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + (day as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_window_budget_matches_design_spec_reference_points() {
        let opts = ContextOptions::default();

        // 200k model with 8,192 max output tokens (01-context-design.md Example 5)
        let b200 = WindowBudget::compute(Some(200_000), Some(8_192), &opts).unwrap();
        assert_eq!(b200.safety_reserve_tokens, 20_000);
        assert_eq!(b200.usable_input_tokens, 171_808);
        assert_eq!(b200.prune_at_tokens, 111_675);
        assert_eq!(b200.prune_target_tokens, 85_904);
        assert_eq!(b200.prune_protect_tokens, 34_361);
        assert_eq!(b200.prune_min_reclaim, 20_000);
        assert_eq!(b200.compact_at_tokens, 146_036);
        assert_eq!(b200.compact_keep_tokens, 24_000);

        // 32k model with 4,000 max output tokens -> hits lower clamps
        let b32 = WindowBudget::compute(Some(32_000), Some(4_000), &opts).unwrap();
        assert_eq!(b32.safety_reserve_tokens, 4_000);
        assert_eq!(b32.usable_input_tokens, 24_000);
        assert_eq!(b32.prune_protect_tokens, 8_000);
        assert_eq!(b32.prune_min_reclaim, 4_000);
        assert_eq!(b32.compact_keep_tokens, 6_000);

        // Unknown context_window -> None
        assert!(WindowBudget::compute(None, Some(4_096), &opts).is_none());
    }

    #[test]
    fn text_token_estimator_weights_cjk_and_ascii_deterministically() {
        assert_eq!(estimate_text_tokens(""), 0);
        assert_eq!(estimate_text_tokens("a"), 1);
        // 7 ASCII chars -> ceil(7 / 3.5) = 2
        assert_eq!(estimate_text_tokens("1234567"), 2);
        // 3 CJK chars -> ceil(3 / 1.5) = 2
        assert_eq!(estimate_text_tokens("上下文"), 2);
    }
}
