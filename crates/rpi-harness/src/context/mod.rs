//! Unified context assembly, adaptive window budgeting, observability views, and four-layer
//! long-context governance (`Layer 1..4`).

pub mod budget;
pub mod build;
pub mod govern;

use crate::SessionError;
use rpi_ai::{
    ApiKind, Context as AiContext, Model, ModelCapabilities, ResolvedModel, SystemBlock,
    message::MessageOrigin,
};
use rpi_protocol::SessionContextView;
use rpi_session::{
    ArtifactStore, AssistantNode, FrozenEnvironment, NodePayload, SessionState, StepContextSummary,
};
use serde::{Deserialize, Serialize};

/// Pure in-memory context governance configuration injected via [`crate::WorkspaceOptions::context`].
///
/// `rpi-harness` never parses TOML files or environment variables directly; host configuration
/// loading and validation happen in `rpi-config`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ContextOptions {
    /// Enable explicit Anthropic 3-breakpoint prompt caching and OpenAI `prompt_cache_key` routing.
    pub prompt_caching: bool,
    /// Prefer native Anthropic server-side Context Editing (`clear_tool_uses` / `clear_thinking`)
    /// when targeting `ApiKind::AnthropicMessages`.
    pub provider_context_editing: bool,
    /// Maximum model-visible byte budget for a single tool output (Stage A, default `32_768` / 32 KB).
    pub tool_output_max_bytes: usize,
    /// Maximum model-visible line count for a single tool output (Stage A, default `400`).
    pub tool_output_max_lines: usize,
    /// Maximum aggregated model-visible byte budget across all tool outputs in a single step
    /// (Stage B `after_tool_batch`, default `98_304` / 96 KB).
    pub step_tool_output_max_bytes: usize,
    /// Enable automatic cache-aware historical tool output pruning (Layer 2).
    pub auto_prune: bool,
    /// Usable input token utilization ratio triggering Layer 2 prune evaluation (default `0.65`).
    pub prune_trigger_ratio: f64,
    /// Optional override for the recent thermal protection window in tokens
    /// (defaults to `(usable * 0.20).clamp(8_000, 40_000)`).
    pub prune_protect_recent_tokens: Option<u64>,
    /// Optional override for the minimum net token reclaim threshold
    /// (defaults to `(usable * 0.12).clamp(4_000, 20_000)`).
    pub prune_min_reclaim_tokens: Option<u64>,
    /// Idle duration in seconds after which upstream prompt cache is considered cold (default `300`).
    pub cache_ttl_seconds: u64,
    /// Enable automatic anchored context compaction (Layer 3).
    pub auto_compact: bool,
    /// Usable input token utilization ratio triggering Layer 3 compaction (default `0.85`).
    pub compact_trigger_ratio: f64,
    /// Optional override for verbatim recent tokens retained across compaction
    /// (defaults to `(usable * 0.15).clamp(6_000, 24_000)`).
    pub compact_keep_recent_tokens: Option<u64>,
    /// Optional override for the safety reserve token buffer
    /// (defaults to `(context_window * 0.10).clamp(4_000, 20_000)`).
    pub safety_reserve_tokens: Option<u64>,
}

impl Default for ContextOptions {
    fn default() -> Self {
        Self {
            prompt_caching: true,
            provider_context_editing: false,
            tool_output_max_bytes: 32_768,
            tool_output_max_lines: 400,
            step_tool_output_max_bytes: 98_304,
            auto_prune: true,
            prune_trigger_ratio: 0.65,
            prune_protect_recent_tokens: None,
            prune_min_reclaim_tokens: None,
            cache_ttl_seconds: 300,
            auto_compact: true,
            compact_trigger_ratio: 0.85,
            compact_keep_recent_tokens: None,
            safety_reserve_tokens: None,
        }
    }
}

impl ContextOptions {
    /// Validates runtime bounds on injected context governance limits.
    ///
    /// # Errors
    /// Returns [`SessionError::Invalid`] if any byte/line limit or trigger ratio is out of range.
    pub fn validate(&self) -> Result<(), SessionError> {
        const MAX_STREAM_BYTES: usize = 16 * 1024 * 1024;
        if self.tool_output_max_bytes < 512 || self.tool_output_max_bytes > MAX_STREAM_BYTES {
            return Err(SessionError::Invalid(format!(
                "tool_output_max_bytes ({}) must be within [512, {MAX_STREAM_BYTES}]",
                self.tool_output_max_bytes
            )));
        }
        if self.tool_output_max_lines < 4 || self.tool_output_max_lines > 50_000 {
            return Err(SessionError::Invalid(format!(
                "tool_output_max_lines ({}) must be within [4, 50000]",
                self.tool_output_max_lines
            )));
        }
        if self.step_tool_output_max_bytes < self.tool_output_max_bytes
            || self.step_tool_output_max_bytes > MAX_STREAM_BYTES
        {
            return Err(SessionError::Invalid(format!(
                "step_tool_output_max_bytes ({}) must be within [{}, {MAX_STREAM_BYTES}]",
                self.step_tool_output_max_bytes, self.tool_output_max_bytes
            )));
        }
        if !self.prune_trigger_ratio.is_finite()
            || !self.compact_trigger_ratio.is_finite()
            || self.prune_trigger_ratio <= 0.10
            || self.compact_trigger_ratio >= 0.98
            || self.prune_trigger_ratio >= self.compact_trigger_ratio
        {
            return Err(SessionError::Invalid(format!(
                "trigger ratios must satisfy 0.10 < prune_trigger_ratio ({}) < compact_trigger_ratio ({}) < 0.98",
                self.prune_trigger_ratio, self.compact_trigger_ratio
            )));
        }
        Ok(())
    }
}

/// Co-derived outputs of [`build_session_context`]: wire-ready model request, durable pre-step
/// summary, and authoritative control-plane observability view.
#[derive(Debug, Clone)]
pub struct SessionContext {
    /// Target-adapted stateless model request context ready for [`rpi_ai::Client::stream`].
    pub model_context: AiContext,
    /// Pre-step compiled context summary recorded on `LogEvent::StepCompleted`.
    pub step_summary: StepContextSummary,
    /// Authoritative observability view returned by `GET /v1/sessions/{sessionId}/context`.
    pub view: SessionContextView,
}

/// Environment inputs driving [`build_session_context`] for both live and offline sessions.
#[derive(Debug, Clone)]
pub struct BuildEnvironment<'a> {
    /// Frozen base system prompt, `AGENTS.md` instruction files, discovered skills, and sorted tools.
    pub frozen: &'a FrozenEnvironment,
    /// Target model identity, capabilities, and protocol endpoint for history transformation.
    pub target_model: &'a ResolvedModel,
    /// Whether the session is currently loaded in a live in-memory owner.
    pub loaded: bool,
    /// Provenance of the static `system` and `tools` blocks.
    pub environment_source: rpi_protocol::EnvironmentSource,
    /// Active context governance options.
    pub options: &'a ContextOptions,
    /// Optional explicit system block override installed by a persistent extension hook.
    pub system_override: Option<&'a [SystemBlock]>,
}

impl<'a> BuildEnvironment<'a> {
    /// Constructs a [`BuildEnvironment`] without an extension system override.
    #[must_use]
    pub const fn new(
        frozen: &'a FrozenEnvironment,
        target_model: &'a ResolvedModel,
        loaded: bool,
        options: &'a ContextOptions,
    ) -> Self {
        Self {
            frozen,
            target_model,
            loaded,
            environment_source: if loaded {
                rpi_protocol::EnvironmentSource::Live
            } else {
                rpi_protocol::EnvironmentSource::FrozenSnapshot
            },
            options,
            system_override: None,
        }
    }

    /// Overrides the reported [`rpi_protocol::EnvironmentSource`] for offline fallback inspection.
    #[must_use]
    pub const fn with_environment_source(
        mut self,
        environment_source: rpi_protocol::EnvironmentSource,
    ) -> Self {
        self.environment_source = environment_source;
        self
    }

    /// Attaches an explicit system prompt block override installed by an extension hook.
    #[must_use]
    pub const fn with_system_override(
        mut self,
        system_override: Option<&'a [SystemBlock]>,
    ) -> Self {
        self.system_override = system_override;
        self
    }
}

/// Single pure context assembly entry point shared identically across online model inference,
/// online `GET /context`, and unloaded offline [`inspect_offline`].
///
/// # Errors
/// Returns [`SessionError`] if a referenced artifact cannot be read or if history transformation
/// for `env.target_model` fails.
pub fn build_session_context(
    state: &SessionState,
    artifacts: &ArtifactStore,
    env: &BuildEnvironment<'_>,
) -> Result<SessionContext, SessionError> {
    build::build_session_context_impl(state, artifacts, env)
}

/// Lock-free offline context inspection for unloaded persisted sessions (`loaded: false`).
///
/// Reconstructs [`FrozenEnvironment`] and discovered nested instructions exclusively from
/// `artifacts/` without acquiring the `events.jsonl` write lock or reading live workspace files.
///
/// # Errors
/// Returns [`SessionError`] if a referenced artifact is missing/corrupt or transformation fails.
pub fn inspect_offline(
    state: &SessionState,
    artifacts: &ArtifactStore,
    options: &ContextOptions,
    fallback_model: Option<&Model>,
) -> Result<SessionContextView, SessionError> {
    let latest_env = state.latest_environment_snapshot();
    let frozen = match latest_env {
        Some(snap) => artifacts.read_json::<FrozenEnvironment>(&snap.snapshot_artifact_id)?,
        None => FrozenEnvironment {
            base_system_prompt: build::BASE_SYSTEM_PROMPT.to_owned(),
            instructions: Vec::new(),
            skills: Vec::new(),
            tools: Vec::new(),
        },
    };

    let resolved = resolve_offline_model(state, fallback_model);
    let env_source = if latest_env.is_some() {
        rpi_protocol::EnvironmentSource::FrozenSnapshot
    } else {
        rpi_protocol::EnvironmentSource::Unavailable
    };
    let env = BuildEnvironment::new(&frozen, &resolved, false, options)
        .with_environment_source(env_source);
    let compiled = build_session_context(state, artifacts, &env)?;
    Ok(compiled.view)
}

/// Formats a canonical `<provider>/<id>` model identifier (avoiding duplicate `<provider>/` prefixes).
#[must_use]
pub(crate) fn canonical_model_id(model: &Model) -> String {
    let provider = model.key.provider.trim();
    let id = model.key.id.trim();
    if provider.is_empty() || id.starts_with(&format!("{provider}/")) {
        id.to_owned()
    } else {
        format!("{provider}/{id}")
    }
}

/// Maps `rpi-ai` [`rpi_ai::Usage`] counters into protocol [`rpi_protocol::Usage`].
#[must_use]
pub(crate) fn protocol_usage(usage: &rpi_ai::Usage) -> rpi_protocol::Usage {
    rpi_protocol::Usage {
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        cache_read_tokens: usage.cache_read_tokens,
        cache_write_tokens: usage.cache_write_tokens,
        reasoning_tokens: usage.reasoning_tokens,
        total_tokens: usage.total_tokens(),
    }
}

fn resolve_offline_model(state: &SessionState, fallback_model: Option<&Model>) -> ResolvedModel {
    let latest_env = state.latest_environment_snapshot();
    let persisted_ref = state.model();

    let (provider, raw_id) = if let Some(m) = fallback_model {
        (m.key.provider.clone(), m.key.id.clone())
    } else if let Some(p) = &persisted_ref.provider {
        let stripped = persisted_ref
            .id
            .strip_prefix(&format!("{p}/"))
            .unwrap_or(&persisted_ref.id)
            .to_owned();
        (p.clone(), stripped)
    } else if let Some((p, rest)) = persisted_ref.id.split_once('/') {
        (p.to_owned(), rest.to_owned())
    } else {
        ("unknown".to_owned(), persisted_ref.id.clone())
    };

    let matching_assistant: Option<&AssistantNode> =
        state.active_nodes().into_iter().rev().find_map(|node| {
            let NodePayload::Assistant(assistant) = &node.payload else {
                return None;
            };
            (assistant.origin.provider == provider && assistant.origin.model == raw_id)
                .then_some(assistant)
        });

    let api = if let Some(m) = fallback_model {
        m.api
    } else if let Some(assistant) = matching_assistant {
        build::str_to_api_kind(&assistant.origin.api)
    } else if provider.eq_ignore_ascii_case("anthropic") {
        ApiKind::AnthropicMessages
    } else {
        ApiKind::OpenAiChat
    };

    let context_window = latest_env
        .and_then(|e| e.model.context_window)
        .or_else(|| fallback_model.and_then(|m| m.context_window));
    let max_output_tokens = latest_env
        .and_then(|e| e.model.max_output_tokens)
        .or_else(|| fallback_model.and_then(|m| m.max_output_tokens));

    let endpoint = matching_assistant
        .and_then(|a| a.origin.endpoint.clone())
        .unwrap_or_default();

    let mut model = Model::new(provider.clone(), raw_id.clone(), api);
    model.context_window = context_window;
    model.max_output_tokens = max_output_tokens;
    model.capabilities = ModelCapabilities {
        reasoning: true,
        image_input: true,
        tool_calling: true,
    };
    if let Some(fb) = fallback_model {
        model.capabilities = fb.capabilities.clone();
    }

    ResolvedModel {
        model,
        origin: MessageOrigin {
            provider,
            api,
            model: raw_id,
            endpoint,
        },
    }
}
