//! Immutable registry, synchronous validation, and the shared lazy execution path.
use crate::{
    api::{Anthropic, ApiAdapter, ApiRequest, OpenAiChat},
    context::Context,
    error::{CompleteError, ConfigError, RequestError},
    message::{AssistantMessage, MessageOrigin},
    model::{ApiKind, Model, ModelKey},
    provider::{ProviderOptions, validate_model},
    request::{RequestControl, RequestOptions, ResourceLimits, ToolChoice},
    stream::AssistantStream,
    transform::{ResolvedModel, transform_messages},
};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
/// Cheaply cloned immutable configuration and shared HTTP connection pool.
#[derive(Clone)]
pub struct Client(Arc<Inner>);
struct Inner {
    providers: HashMap<String, ProviderOptions>,
    models: HashMap<ModelKey, Model>,
    adapters: HashMap<ApiKind, Arc<dyn ApiAdapter>>,
    limits: ResourceLimits,
}
impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("providers", &self.0.providers.keys())
            .field("models", &self.0.models.keys())
            .field("limits", &self.0.limits)
            .finish()
    }
}
/// Explicit setup. Duplicate entries are rejected by build rather than overwritten.
#[derive(Default)]
pub struct ClientBuilder {
    providers: Vec<ProviderOptions>,
    models: Vec<Model>,
    adapters: Vec<Arc<dyn ApiAdapter>>,
    limits: ResourceLimits,
}
impl std::fmt::Debug for ClientBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientBuilder")
            .field("providers", &self.providers)
            .field("models", &self.models)
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}
impl Client {
    /// Begins an explicitly configured client; no environment variables are read.
    pub fn builder() -> ClientBuilder {
        ClientBuilder::default()
    }
    /// Looks up a model by provider and remote identifier.
    ///
    /// # Errors
    /// Returns NotFound for an unregistered identity.
    pub fn model(&self, provider: &str, id: &str) -> Result<&Model, ConfigError> {
        self.0
            .models
            .get(&ModelKey {
                provider: provider.into(),
                id: id.into(),
            })
            .ok_or_else(|| ConfigError::NotFound(format!("model {provider}/{id}")))
    }
    /// Resolves `model` against this client's registered provider base URL into a [`ResolvedModel`].
    #[must_use]
    pub fn resolve_model(&self, model: &Model) -> ResolvedModel {
        let endpoint = self
            .0
            .providers
            .get(&model.key.provider)
            .map(|p| p.base_url.clone())
            .unwrap_or_default();
        ResolvedModel {
            model: model.clone(),
            origin: MessageOrigin {
                provider: model.key.provider.clone(),
                api: model.api,
                model: model.key.id.clone(),
                endpoint,
            },
        }
    }
    /// Validates all inputs and returns an owned lazy request.
    ///
    /// # Errors
    /// Rejects unsupported options, abilities, invalid histories or unknown providers.
    pub fn stream(
        &self,
        model: &Model,
        mut context: Context,
        options: RequestOptions,
        control: RequestControl,
    ) -> Result<AssistantStream, RequestError> {
        validate_model(model)
            .map_err(|_| RequestError::Model("invalid model configuration".into()))?;
        let provider = self
            .0
            .providers
            .get(&model.key.provider)
            .ok_or_else(|| RequestError::Model("unknown provider".into()))?;
        let adapter = self
            .0
            .adapters
            .get(&model.api)
            .ok_or_else(|| RequestError::Model("unavailable API".into()))?;
        validate(model, &context, &options)?;
        let origin = MessageOrigin {
            provider: model.key.provider.clone(),
            api: model.api,
            model: model.key.id.clone(),
            endpoint: provider.base_url.clone(),
        };
        context.messages = transform_messages(
            &context.messages,
            &ResolvedModel {
                model: model.clone(),
                origin: origin.clone(),
            },
        )?
        .messages;
        let request = ApiRequest {
            model: model.clone(),
            provider: provider.clone(),
            context,
            options,
            origin: origin.clone(),
            limits: self.0.limits.clone(),
        };
        tracing::debug!(provider = %model.key.provider, model = %model.key.id, phase = "validated", "model request");
        Ok(AssistantStream::new(
            origin,
            adapter.stream(request),
            control,
            self.0.limits.clone(),
        ))
    }
    /// Consumes exactly the same request chain as stream().finish().
    ///
    /// # Errors
    /// Preserves either preflight RequestError or terminal StreamError and its partial.
    pub async fn complete(
        &self,
        model: &Model,
        context: Context,
        options: RequestOptions,
        control: RequestControl,
    ) -> Result<AssistantMessage, CompleteError> {
        Ok(self
            .stream(model, context, options, control)?
            .finish()
            .await?)
    }
}
impl ClientBuilder {
    /// Creates an empty explicit registry with standard HTTP adapters.
    pub fn new() -> Self {
        Self::default()
    }
    /// Registers an endpoint. Validation is deferred to build().
    pub fn provider(&mut self, provider: ProviderOptions) -> &mut Self {
        self.providers.push(provider);
        self
    }
    /// Registers a model. Identical IDs on different providers are independent.
    pub fn model(&mut self, model: Model) -> &mut Self {
        self.models.push(model);
        self
    }
    /// Overrides a built-in protocol with a concrete adapter; duplicate overrides fail.
    pub fn adapter(&mut self, adapter: impl ApiAdapter + 'static) -> &mut Self {
        self.adapters.push(Arc::new(adapter));
        self
    }
    /// Sets hard memory bounds for all requests.
    pub fn resource_limits(&mut self, limits: ResourceLimits) -> &mut Self {
        self.limits = limits;
        self
    }
    /// Builds immutable shared state and a reusable HTTP pool. Redirects are disabled
    /// so credentials cannot be forwarded to a redirected endpoint.
    ///
    /// # Errors
    /// Rejects duplicates, bad URLs/headers, missing providers and API mismatches.
    pub fn build(&self) -> Result<Client, ConfigError> {
        if [
            self.limits.max_sse_event_bytes,
            self.limits.max_response_bytes,
            self.limits.max_blocks,
            self.limits.max_tool_arguments_bytes,
        ]
        .contains(&0)
        {
            return Err(ConfigError::Invalid(
                "resource limits must be positive".into(),
            ));
        }
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(ConfigError::Http)?;
        let mut providers = HashMap::new();
        for mut provider in self.providers.clone() {
            provider.validate()?;
            let key = provider.id.clone();
            if providers.insert(key.clone(), provider).is_some() {
                return Err(ConfigError::Duplicate(format!("provider {key}")));
            }
        }
        let mut models = HashMap::new();
        for model in &self.models {
            validate_model(model)?;
            if !providers.contains_key(&model.key.provider) {
                return Err(ConfigError::NotFound(format!(
                    "provider {}",
                    model.key.provider
                )));
            }
            if models.insert(model.key.clone(), model.clone()).is_some() {
                return Err(ConfigError::Duplicate(format!(
                    "model {}/{}",
                    model.key.provider, model.key.id
                )));
            }
        }
        let mut adapters: HashMap<ApiKind, Arc<dyn ApiAdapter>> = HashMap::from([
            (
                ApiKind::OpenAiChat,
                Arc::new(OpenAiChat(http.clone())) as Arc<dyn ApiAdapter>,
            ),
            (
                ApiKind::AnthropicMessages,
                Arc::new(Anthropic(http)) as Arc<dyn ApiAdapter>,
            ),
        ]);
        let mut seen = HashSet::new();
        for adapter in &self.adapters {
            if !seen.insert(adapter.kind()) {
                return Err(ConfigError::Duplicate("adapter".into()));
            }
            adapters.insert(adapter.kind(), adapter.clone());
        }
        Ok(Client(Arc::new(Inner {
            providers,
            models,
            adapters,
            limits: self.limits.clone(),
        })))
    }
}
fn validate(
    model: &Model,
    context: &Context,
    options: &RequestOptions,
) -> Result<(), RequestError> {
    let invalid = |s: &str| RequestError::Invalid(s.into());
    let maximum = if model.api == ApiKind::AnthropicMessages {
        1.0
    } else {
        2.0
    };
    if options
        .temperature
        .is_some_and(|v| !v.is_finite() || !(0.0..=maximum).contains(&v))
    {
        return Err(invalid("temperature outside protocol range"));
    }
    if options.max_tokens == Some(0)
        || options
            .max_tokens
            .zip(model.max_output_tokens)
            .is_some_and(|(n, max)| n > max)
    {
        return Err(invalid("output token limit"));
    }
    if options.reasoning.is_some() && !model.capabilities.reasoning {
        return Err(RequestError::Unsupported(
            "reasoning effort is not supported by this model".into(),
        ));
    }
    if model.api == ApiKind::AnthropicMessages {
        let Some(max_tokens) = options.max_tokens.or(model.max_output_tokens) else {
            return Err(invalid(
                "Anthropic requires max_tokens or a model output limit",
            ));
        };
        crate::api::validate_anthropic_reasoning(max_tokens, options)?;
    }
    if !context.tools.is_empty() && !model.capabilities.tool_calling {
        return Err(RequestError::Unsupported("tool declarations".into()));
    }
    let mut names = HashSet::new();
    for tool in &context.tools {
        if tool.name.is_empty()
            || tool.name.len() > 64
            || !tool
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
            || !tool.parameters.is_object()
            || !names.insert(&tool.name)
        {
            return Err(invalid(
                "tool names must be unique and valid; schema must be an object",
            ));
        }
    }
    match &options.tool_choice {
        Some(ToolChoice::Named(name)) if !names.contains(name) => {
            return Err(invalid("named tool is not declared"));
        }
        Some(ToolChoice::Required) if context.tools.is_empty() => {
            return Err(invalid("required tool choice needs tools"));
        }
        _ => {}
    }
    if options.tool_choice.is_some() && !model.capabilities.tool_calling {
        return Err(RequestError::Unsupported("tool choice".into()));
    }
    if context.messages.is_empty()
        || context
            .messages
            .iter()
            .any(|m| matches!(m, crate::message::Message::User(user) if user.content.is_empty()))
    {
        return Err(invalid("messages and user contents must be nonempty"));
    }
    Ok(())
}
