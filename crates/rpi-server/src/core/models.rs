//! Managed model profile registry with strict credential isolation.

use crate::error::ServerError;
use rpi_ai::{ApiKind, Client, Model, RequestOptions};
use rpi_protocol::{ModelCapabilitiesDto, ModelInfo, SessionModelRef};
use std::collections::BTreeMap;

/// Server-hosted model profile binding a [`Model`] and authenticated [`Client`] without exposing secrets.
#[derive(Clone)]
pub struct ModelProfile {
    /// Profile identifier exposed to clients (for example `"gpt-4o"` or `"claude-sonnet"`).
    pub id: String,
    /// Underlying `rpi-ai` model metadata.
    pub model: Model,
    /// Authenticated `rpi-ai` client used by sessions running on this profile.
    pub client: Client,
    /// Default generation options applied unless overridden by session/run patches.
    pub default_options: RequestOptions,
    /// Whether this profile is selected when a client omits `modelId`.
    pub is_default: bool,
}

impl std::fmt::Debug for ModelProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelProfile")
            .field("id", &self.id)
            .field("provider", &self.model.key.provider)
            .field("api", &self.model.api)
            .field("is_default", &self.is_default)
            .finish_non_exhaustive()
    }
}

impl ModelProfile {
    /// Constructs a model profile using `model.key.id` as its profile identifier.
    #[must_use]
    pub fn new(model: Model, client: Client) -> Self {
        let default_options = RequestOptions {
            max_tokens: model.max_output_tokens,
            ..Default::default()
        };
        Self {
            id: model.key.id.clone(),
            model,
            client,
            default_options,
            is_default: false,
        }
    }

    /// Sets an explicit profile identifier distinct from `model.key.id`.
    #[must_use]
    pub fn with_id(mut self, id: impl Into<String>) -> Self {
        self.id = id.into();
        self
    }

    /// Sets default generation options for sessions using this profile.
    #[must_use]
    pub fn with_default_options(mut self, options: RequestOptions) -> Self {
        self.default_options = options;
        self
    }

    /// Marks this profile as the server default.
    #[must_use]
    pub const fn as_default(mut self) -> Self {
        self.is_default = true;
        self
    }

    /// Converts this profile into a sanitized wire [`ModelInfo`] (never contains API keys).
    #[must_use]
    pub fn to_info(&self, is_default: bool) -> ModelInfo {
        let api = match self.model.api {
            ApiKind::OpenAiChat => "openai-chat",
            ApiKind::AnthropicMessages => "anthropic-messages",
        };
        ModelInfo {
            id: self.id.clone(),
            provider: self.model.key.provider.clone(),
            api: api.to_owned(),
            is_default,
            context_window: self.model.context_window,
            max_output_tokens: self.model.max_output_tokens,
            capabilities: ModelCapabilitiesDto {
                image_input: self.model.capabilities.image_input,
                reasoning: self.model.capabilities.reasoning,
                tool_calling: self.model.capabilities.tool_calling,
            },
        }
    }
}

/// Registry of server-hosted [`ModelProfile`] entries.
#[derive(Debug, Clone, Default)]
pub struct ModelRegistry {
    profiles: BTreeMap<String, ModelProfile>,
    default_id: Option<String>,
}

impl ModelRegistry {
    /// Creates an empty model registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a [`ModelProfile`]; the first registered profile or any profile marked
    /// `is_default` becomes the active default.
    pub fn register(&mut self, profile: ModelProfile) {
        let id = profile.id.clone();
        if profile.is_default || self.default_id.is_none() {
            self.default_id = Some(id.clone());
        }
        self.profiles.insert(id, profile);
    }

    /// Convenience builder method registering a profile and returning `self`.
    #[must_use]
    pub fn with_profile(mut self, profile: ModelProfile) -> Self {
        self.register(profile);
        self
    }

    /// Returns the default model profile identifier, if any profile is registered.
    #[must_use]
    pub fn default_model_id(&self) -> Option<&str> {
        self.default_id.as_deref()
    }

    /// Resolves `model_id` (or the default profile when `None`).
    ///
    /// # Errors
    /// Returns [`ServerError::ModelNotFound`] when no matching or default profile exists.
    pub fn resolve(&self, model_id: Option<&str>) -> Result<&ModelProfile, ServerError> {
        let target = match model_id {
            Some(id) => id,
            None => self.default_id.as_deref().ok_or_else(|| {
                ServerError::ModelNotFound("no default model profile configured".into())
            })?,
        };
        self.profiles
            .get(target)
            .ok_or_else(|| ServerError::ModelNotFound(target.to_owned()))
    }

    /// Resolves a persisted [`SessionModelRef`] against registered profiles, matching either the
    /// raw model ID or `<provider>/<id>`.
    #[must_use]
    pub fn resolve_model_ref(&self, model_ref: &SessionModelRef) -> Option<&ModelProfile> {
        if let Some(profile) = self.profiles.get(&model_ref.id) {
            return Some(profile);
        }
        if let Some(provider) = model_ref.provider.as_deref() {
            let qualified = format!("{provider}/{}", model_ref.id);
            if let Some(profile) = self.profiles.get(&qualified) {
                return Some(profile);
            }
        }
        None
    }

    /// Returns all registered model profiles in deterministic order (default first, then by ID).
    #[must_use]
    pub fn list_info(&self) -> Vec<ModelInfo> {
        let mut items: Vec<ModelInfo> = self
            .profiles
            .values()
            .map(|profile| {
                let is_default = self.default_id.as_deref() == Some(profile.id.as_str());
                profile.to_info(is_default)
            })
            .collect();
        items.sort_by(|a, b| {
            b.is_default
                .cmp(&a.is_default)
                .then_with(|| a.id.cmp(&b.id))
        });
        items
    }
}
