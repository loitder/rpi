//! `[context]` governance configuration schema, hard safety bounds, and layered resolution.

use crate::error::ConfigError;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Default prompt caching toggle (`true`).
pub const DEFAULT_PROMPT_CACHING: bool = true;

/// Default native Anthropic server-side context editing toggle (`false`).
pub const DEFAULT_PROVIDER_CONTEXT_EDITING: bool = false;

/// Default per-tool output byte cap (`32 KiB`) before truncation into `ArtifactStore`.
pub const DEFAULT_TOOL_OUTPUT_MAX_BYTES: usize = 32_768;

/// Default per-tool output line cap (`400`) before truncation into `ArtifactStore`.
pub const DEFAULT_TOOL_OUTPUT_MAX_LINES: usize = 400;

/// Default per-step aggregate tool batch output byte cap (`96 KiB`) before largest-first folding.
pub const DEFAULT_STEP_TOOL_OUTPUT_MAX_BYTES: usize = 98_304;

/// Default automatic Layer 2 old tool output pruning toggle (`true`).
pub const DEFAULT_AUTO_PRUNE: bool = true;

/// Default usable-window utilization ratio (`0.65`) triggering Layer 2 pruning evaluation.
pub const DEFAULT_PRUNE_TRIGGER_RATIO: f64 = 0.65;

/// Default idle duration in seconds (`300`) after which upstream prompt cache is treated as cold.
pub const DEFAULT_CACHE_TTL_SECONDS: u64 = 300;

/// Default automatic Layer 3 structured compaction toggle (`true`).
pub const DEFAULT_AUTO_COMPACT: bool = true;

/// Default usable-window utilization ratio (`0.85`) triggering Layer 3 compaction.
pub const DEFAULT_COMPACT_TRIGGER_RATIO: f64 = 0.85;

/// Hard lower bound (`1 KiB`) for `tool_output_max_bytes` and `step_tool_output_max_bytes`.
pub const MIN_TOOL_OUTPUT_MAX_BYTES: usize = 1_024;

/// Hard upper bound (`16 MiB`) for `tool_output_max_bytes` and `step_tool_output_max_bytes`.
pub const MAX_TOOL_OUTPUT_MAX_BYTES: usize = 16 * 1024 * 1024;

/// Hard lower bound (`16` lines) for `tool_output_max_lines`.
pub const MIN_TOOL_OUTPUT_MAX_LINES: usize = 16;

/// Hard upper bound (`50_000` lines) for `tool_output_max_lines`.
pub const MAX_TOOL_OUTPUT_MAX_LINES: usize = 50_000;

/// Exclusive lower bound (`0.10`) for `prune_trigger_ratio` and `compact_trigger_ratio`.
pub const MIN_CONTEXT_TRIGGER_RATIO: f64 = 0.10;

/// Exclusive upper bound (`0.98`) for `prune_trigger_ratio` and `compact_trigger_ratio`.
pub const MAX_CONTEXT_TRIGGER_RATIO: f64 = 0.98;

/// Optional `[context]` configuration section shared by host and repository-shared `config.toml`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextSectionConfig {
    /// Enable Anthropic 3-breakpoint caching and OpenAI `prompt_cache_key` (default `true`).
    #[serde(default)]
    pub prompt_caching: Option<bool>,
    /// Prefer native Anthropic server-side context editing when available (default `false`).
    #[serde(default)]
    pub provider_context_editing: Option<bool>,
    /// Per-tool output byte cap in `[1_024, 16_777_216]` (default `32_768`).
    #[serde(default)]
    pub tool_output_max_bytes: Option<usize>,
    /// Per-tool output line cap in `[16, 50_000]` (default `400`).
    #[serde(default)]
    pub tool_output_max_lines: Option<usize>,
    /// Per-step aggregate tool output byte cap in `[tool_output_max_bytes, 16_777_216]` (default `98_304`).
    #[serde(default)]
    pub step_tool_output_max_bytes: Option<usize>,
    /// Enable automatic cache-aware Layer 2 old tool output pruning (default `true`).
    #[serde(default)]
    pub auto_prune: Option<bool>,
    /// Usable input utilization ratio strictly inside `(0.10, 0.98)` triggering pruning (default `0.65`).
    #[serde(default)]
    pub prune_trigger_ratio: Option<f64>,
    /// Optional positive token override for the recent hot protection window during pruning.
    #[serde(default)]
    pub prune_protect_recent_tokens: Option<u64>,
    /// Optional positive token override for the minimum net reclaim threshold during pruning.
    #[serde(default)]
    pub prune_min_reclaim_tokens: Option<u64>,
    /// Idle seconds after which upstream prompt cache is treated as cold (default `300`).
    #[serde(default)]
    pub cache_ttl_seconds: Option<u64>,
    /// Enable automatic Layer 3 structured compaction (default `true`).
    #[serde(default)]
    pub auto_compact: Option<bool>,
    /// Usable input utilization ratio strictly inside `(prune_trigger_ratio, 0.98)` triggering compaction (default `0.85`).
    #[serde(default)]
    pub compact_trigger_ratio: Option<f64>,
    /// Optional positive token override for recent uncompacted tail retention.
    #[serde(default)]
    pub compact_keep_recent_tokens: Option<u64>,
    /// Optional positive token override for the input safety reserve buffer.
    #[serde(default)]
    pub safety_reserve_tokens: Option<u64>,
}

impl ContextSectionConfig {
    /// Validates this section's individual field bounds and cross-field invariants against defaults.
    ///
    /// # Errors
    /// Returns [`ConfigError::Validation`] if any configured value violates hard safety bounds or
    /// cross-field ordering invariants.
    pub fn validate(&self, path: &Path) -> Result<(), ConfigError> {
        if let Some(bytes) = self.tool_output_max_bytes {
            validate_byte_bound("context.tool_output_max_bytes", bytes, path)?;
        }
        if let Some(lines) = self.tool_output_max_lines {
            validate_line_bound("context.tool_output_max_lines", lines, path)?;
        }
        if let Some(step_bytes) = self.step_tool_output_max_bytes {
            validate_byte_bound("context.step_tool_output_max_bytes", step_bytes, path)?;
        }
        if let Some(ratio) = self.prune_trigger_ratio {
            validate_trigger_ratio("context.prune_trigger_ratio", ratio, path)?;
        }
        if let Some(ratio) = self.compact_trigger_ratio {
            validate_trigger_ratio("context.compact_trigger_ratio", ratio, path)?;
        }
        if let Some(tokens) = self.prune_protect_recent_tokens {
            validate_positive_tokens("context.prune_protect_recent_tokens", tokens, path)?;
        }
        if let Some(tokens) = self.prune_min_reclaim_tokens {
            validate_positive_tokens("context.prune_min_reclaim_tokens", tokens, path)?;
        }
        if let Some(tokens) = self.compact_keep_recent_tokens {
            validate_positive_tokens("context.compact_keep_recent_tokens", tokens, path)?;
        }
        if let Some(tokens) = self.safety_reserve_tokens {
            validate_positive_tokens("context.safety_reserve_tokens", tokens, path)?;
        }

        let mut candidate = ResolvedContextConfig::default();
        candidate.apply_layer(self);
        candidate.validate(path)
    }

    /// Resolves this single section against [`ResolvedContextConfig::default`] and validates bounds.
    ///
    /// # Errors
    /// Returns [`ConfigError::Validation`] if any field or cross-field invariant is violated.
    pub fn resolve(&self, path: &Path) -> Result<ResolvedContextConfig, ConfigError> {
        self.validate(path)?;
        let mut resolved = ResolvedContextConfig::default();
        resolved.apply_layer(self);
        Ok(resolved)
    }
}

/// Effective `[context]` governance configuration after layered merging and bounds validation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedContextConfig {
    /// Enable Anthropic 3-breakpoint caching and OpenAI `prompt_cache_key`.
    pub prompt_caching: bool,
    /// Prefer native Anthropic server-side context editing when available.
    pub provider_context_editing: bool,
    /// Per-tool output byte cap in `[1_024, 16_777_216]`.
    pub tool_output_max_bytes: usize,
    /// Per-tool output line cap in `[16, 50_000]`.
    pub tool_output_max_lines: usize,
    /// Per-step aggregate tool batch output byte cap in `[tool_output_max_bytes, 16_777_216]`.
    pub step_tool_output_max_bytes: usize,
    /// Enable automatic Layer 2 old tool output pruning.
    pub auto_prune: bool,
    /// Usable input utilization ratio strictly inside `(0.10, 0.98)` triggering Layer 2 pruning.
    pub prune_trigger_ratio: f64,
    /// Optional positive token override for the recent hot protection window during pruning.
    pub prune_protect_recent_tokens: Option<u64>,
    /// Optional positive token override for the minimum net reclaim threshold during pruning.
    pub prune_min_reclaim_tokens: Option<u64>,
    /// Idle seconds after which upstream prompt cache is treated as cold.
    pub cache_ttl_seconds: u64,
    /// Enable automatic Layer 3 structured compaction.
    pub auto_compact: bool,
    /// Usable input utilization ratio strictly inside `(prune_trigger_ratio, 0.98)` triggering compaction.
    pub compact_trigger_ratio: f64,
    /// Optional positive token override for recent uncompacted tail retention.
    pub compact_keep_recent_tokens: Option<u64>,
    /// Optional positive token override for the input safety reserve buffer.
    pub safety_reserve_tokens: Option<u64>,
}

/// Canonical type alias for [`ResolvedContextConfig`].
pub type ContextConfig = ResolvedContextConfig;

impl Default for ResolvedContextConfig {
    fn default() -> Self {
        Self {
            prompt_caching: DEFAULT_PROMPT_CACHING,
            provider_context_editing: DEFAULT_PROVIDER_CONTEXT_EDITING,
            tool_output_max_bytes: DEFAULT_TOOL_OUTPUT_MAX_BYTES,
            tool_output_max_lines: DEFAULT_TOOL_OUTPUT_MAX_LINES,
            step_tool_output_max_bytes: DEFAULT_STEP_TOOL_OUTPUT_MAX_BYTES,
            auto_prune: DEFAULT_AUTO_PRUNE,
            prune_trigger_ratio: DEFAULT_PRUNE_TRIGGER_RATIO,
            prune_protect_recent_tokens: None,
            prune_min_reclaim_tokens: None,
            cache_ttl_seconds: DEFAULT_CACHE_TTL_SECONDS,
            auto_compact: DEFAULT_AUTO_COMPACT,
            compact_trigger_ratio: DEFAULT_COMPACT_TRIGGER_RATIO,
            compact_keep_recent_tokens: None,
            safety_reserve_tokens: None,
        }
    }
}

impl ResolvedContextConfig {
    /// Overlays all explicitly set fields from `layer` onto `self`.
    pub fn apply_layer(&mut self, layer: &ContextSectionConfig) {
        if let Some(v) = layer.prompt_caching {
            self.prompt_caching = v;
        }
        if let Some(v) = layer.provider_context_editing {
            self.provider_context_editing = v;
        }
        if let Some(v) = layer.tool_output_max_bytes {
            self.tool_output_max_bytes = v;
        }
        if let Some(v) = layer.tool_output_max_lines {
            self.tool_output_max_lines = v;
        }
        if let Some(v) = layer.step_tool_output_max_bytes {
            self.step_tool_output_max_bytes = v;
        }
        if let Some(v) = layer.auto_prune {
            self.auto_prune = v;
        }
        if let Some(v) = layer.prune_trigger_ratio {
            self.prune_trigger_ratio = v;
        }
        if layer.prune_protect_recent_tokens.is_some() {
            self.prune_protect_recent_tokens = layer.prune_protect_recent_tokens;
        }
        if layer.prune_min_reclaim_tokens.is_some() {
            self.prune_min_reclaim_tokens = layer.prune_min_reclaim_tokens;
        }
        if let Some(v) = layer.cache_ttl_seconds {
            self.cache_ttl_seconds = v;
        }
        if let Some(v) = layer.auto_compact {
            self.auto_compact = v;
        }
        if let Some(v) = layer.compact_trigger_ratio {
            self.compact_trigger_ratio = v;
        }
        if layer.compact_keep_recent_tokens.is_some() {
            self.compact_keep_recent_tokens = layer.compact_keep_recent_tokens;
        }
        if layer.safety_reserve_tokens.is_some() {
            self.safety_reserve_tokens = layer.safety_reserve_tokens;
        }
    }

    /// Validates all field bounds and cross-field ordering invariants on this resolved config.
    ///
    /// # Errors
    /// Returns [`ConfigError::Validation`] if any field is out of range or cross-field ordering fails.
    pub fn validate(&self, path: &Path) -> Result<(), ConfigError> {
        validate_byte_bound(
            "context.tool_output_max_bytes",
            self.tool_output_max_bytes,
            path,
        )?;
        validate_line_bound(
            "context.tool_output_max_lines",
            self.tool_output_max_lines,
            path,
        )?;
        validate_byte_bound(
            "context.step_tool_output_max_bytes",
            self.step_tool_output_max_bytes,
            path,
        )?;
        if self.step_tool_output_max_bytes < self.tool_output_max_bytes {
            return Err(ConfigError::Validation {
                path: path.to_path_buf(),
                reason: format!(
                    "`context.step_tool_output_max_bytes` ({}) must be >= `context.tool_output_max_bytes` ({})",
                    self.step_tool_output_max_bytes, self.tool_output_max_bytes
                ),
            });
        }
        validate_trigger_ratio(
            "context.prune_trigger_ratio",
            self.prune_trigger_ratio,
            path,
        )?;
        validate_trigger_ratio(
            "context.compact_trigger_ratio",
            self.compact_trigger_ratio,
            path,
        )?;
        if self.prune_trigger_ratio >= self.compact_trigger_ratio {
            return Err(ConfigError::Validation {
                path: path.to_path_buf(),
                reason: format!(
                    "`context.prune_trigger_ratio` ({}) must be strictly less than `context.compact_trigger_ratio` ({})",
                    self.prune_trigger_ratio, self.compact_trigger_ratio
                ),
            });
        }
        if let Some(tokens) = self.prune_protect_recent_tokens {
            validate_positive_tokens("context.prune_protect_recent_tokens", tokens, path)?;
        }
        if let Some(tokens) = self.prune_min_reclaim_tokens {
            validate_positive_tokens("context.prune_min_reclaim_tokens", tokens, path)?;
        }
        if let Some(tokens) = self.compact_keep_recent_tokens {
            validate_positive_tokens("context.compact_keep_recent_tokens", tokens, path)?;
        }
        if let Some(tokens) = self.safety_reserve_tokens {
            validate_positive_tokens("context.safety_reserve_tokens", tokens, path)?;
        }
        Ok(())
    }
}

pub(crate) fn merge_context_section(
    base: &mut ContextSectionConfig,
    overlay: ContextSectionConfig,
) {
    if overlay.prompt_caching.is_some() {
        base.prompt_caching = overlay.prompt_caching;
    }
    if overlay.provider_context_editing.is_some() {
        base.provider_context_editing = overlay.provider_context_editing;
    }
    if overlay.tool_output_max_bytes.is_some() {
        base.tool_output_max_bytes = overlay.tool_output_max_bytes;
    }
    if overlay.tool_output_max_lines.is_some() {
        base.tool_output_max_lines = overlay.tool_output_max_lines;
    }
    if overlay.step_tool_output_max_bytes.is_some() {
        base.step_tool_output_max_bytes = overlay.step_tool_output_max_bytes;
    }
    if overlay.auto_prune.is_some() {
        base.auto_prune = overlay.auto_prune;
    }
    if overlay.prune_trigger_ratio.is_some() {
        base.prune_trigger_ratio = overlay.prune_trigger_ratio;
    }
    if overlay.prune_protect_recent_tokens.is_some() {
        base.prune_protect_recent_tokens = overlay.prune_protect_recent_tokens;
    }
    if overlay.prune_min_reclaim_tokens.is_some() {
        base.prune_min_reclaim_tokens = overlay.prune_min_reclaim_tokens;
    }
    if overlay.cache_ttl_seconds.is_some() {
        base.cache_ttl_seconds = overlay.cache_ttl_seconds;
    }
    if overlay.auto_compact.is_some() {
        base.auto_compact = overlay.auto_compact;
    }
    if overlay.compact_trigger_ratio.is_some() {
        base.compact_trigger_ratio = overlay.compact_trigger_ratio;
    }
    if overlay.compact_keep_recent_tokens.is_some() {
        base.compact_keep_recent_tokens = overlay.compact_keep_recent_tokens;
    }
    if overlay.safety_reserve_tokens.is_some() {
        base.safety_reserve_tokens = overlay.safety_reserve_tokens;
    }
}

fn validate_byte_bound(field: &str, value: usize, path: &Path) -> Result<(), ConfigError> {
    if !(MIN_TOOL_OUTPUT_MAX_BYTES..=MAX_TOOL_OUTPUT_MAX_BYTES).contains(&value) {
        return Err(ConfigError::Validation {
            path: path.to_path_buf(),
            reason: format!(
                "`{field}` ({value}) must be within [{MIN_TOOL_OUTPUT_MAX_BYTES}, {MAX_TOOL_OUTPUT_MAX_BYTES}] bytes"
            ),
        });
    }
    Ok(())
}

fn validate_line_bound(field: &str, value: usize, path: &Path) -> Result<(), ConfigError> {
    if !(MIN_TOOL_OUTPUT_MAX_LINES..=MAX_TOOL_OUTPUT_MAX_LINES).contains(&value) {
        return Err(ConfigError::Validation {
            path: path.to_path_buf(),
            reason: format!(
                "`{field}` ({value}) must be within [{MIN_TOOL_OUTPUT_MAX_LINES}, {MAX_TOOL_OUTPUT_MAX_LINES}] lines"
            ),
        });
    }
    Ok(())
}

fn validate_trigger_ratio(field: &str, value: f64, path: &Path) -> Result<(), ConfigError> {
    if !value.is_finite()
        || value <= MIN_CONTEXT_TRIGGER_RATIO
        || value >= MAX_CONTEXT_TRIGGER_RATIO
    {
        return Err(ConfigError::Validation {
            path: path.to_path_buf(),
            reason: format!(
                "`{field}` ({value}) must be finite and strictly inside ({MIN_CONTEXT_TRIGGER_RATIO:.2}, {MAX_CONTEXT_TRIGGER_RATIO:.2})"
            ),
        });
    }
    Ok(())
}

fn validate_positive_tokens(field: &str, value: u64, path: &Path) -> Result<(), ConfigError> {
    if value == 0 {
        return Err(ConfigError::Validation {
            path: path.to_path_buf(),
            reason: format!("`{field}` must be greater than 0 when specified"),
        });
    }
    Ok(())
}
