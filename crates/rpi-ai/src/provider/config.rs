//! Strict TOML loader. Credentials are referenced through environment variables.
use crate::{
    ClientBuilder,
    error::ConfigError,
    model::{ApiKind, Model, ModelCapabilities},
    provider::{Auth, Compatibility, ProviderOptions, Secret},
};
use serde::Deserialize;
use std::collections::BTreeMap;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    providers: BTreeMap<String, Provider>,
    models: Vec<ModelEntry>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Provider {
    base_url: String,
    auth: AuthRef,
}
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case", deny_unknown_fields)]
enum AuthRef {
    None,
    BearerEnv { variable: String },
    ApiKeyHeaderEnv { name: String, variable: String },
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelEntry {
    id: String,
    provider: String,
    api: ApiKind,
    context_window: Option<u32>,
    max_output_tokens: Option<u32>,
    #[serde(default)]
    tool_calling: bool,
    #[serde(default)]
    reasoning: bool,
    #[serde(default)]
    image_input: bool,
    #[serde(default)]
    compatibility: Compatibility,
}
impl ClientBuilder {
    /// Loads the documented strict TOML format and resolves credentials once.
    /// Files cannot contain plaintext credential values or arbitrary request bodies.
    ///
    /// # Errors
    /// Returns malformed TOML, missing environment variables, or invalid references
    /// (the latter are validated by build()).
    pub fn from_toml(input: &str) -> Result<Self, ConfigError> {
        let config: Config = toml::from_str(input).map_err(|mut error: toml::de::Error| {
            error.set_input(None);
            ConfigError::Toml(error)
        })?;
        let mut builder = Self::new();
        let secret = |variable: String| {
            std::env::var(&variable)
                .map(Secret::new)
                .map_err(|_| ConfigError::MissingEnvironment(variable))
        };
        for (id, provider) in config.providers {
            let auth = match provider.auth {
                AuthRef::None => Auth::None,
                AuthRef::BearerEnv { variable } => Auth::Bearer(secret(variable)?),
                AuthRef::ApiKeyHeaderEnv { name, variable } => Auth::ApiKeyHeader {
                    name,
                    value: secret(variable)?,
                },
            };
            builder.provider(ProviderOptions::new(id, provider.base_url, auth));
        }
        for entry in config.models {
            let mut model = Model::new(entry.provider, entry.id, entry.api);
            model.context_window = entry.context_window;
            model.max_output_tokens = entry.max_output_tokens;
            model.capabilities = ModelCapabilities {
                tool_calling: entry.tool_calling,
                reasoning: entry.reasoning,
                image_input: entry.image_input,
            };
            model.compatibility = entry.compatibility;
            builder.model(model);
        }
        Ok(builder)
    }
}
