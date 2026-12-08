//! Provider configuration, secret handling, and typed protocol variations.
pub mod config;
use crate::{
    error::ConfigError,
    model::{ApiKind, Model},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
/// Credentials deliberately omit Serialize and redact Debug.
#[derive(Clone)]
pub struct Secret(String);
impl Secret {
    /// Wraps an application-supplied credential.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}
impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret([redacted])")
    }
}
/// Explicit authentication, never inferred from endpoint or model names.
#[derive(Debug, Clone)]
pub enum Auth {
    /// No credential.
    None,
    /// Authorization: Bearer.
    Bearer(Secret),
    /// A configured API key header.
    ApiKeyHeader {
        /// Valid HTTP header name.
        name: String,
        /// Secret header value.
        value: Secret,
    },
}
/// An explicitly named API prefix and its credentials.
#[derive(Clone)]
pub struct ProviderOptions {
    /// Client-local identifier.
    pub id: String,
    /// API prefix, including /v1 when required.
    pub base_url: String,
    /// Explicit authentication.
    pub auth: Auth,
    /// Additional headers, validated at build time and redacted in Debug.
    pub headers: BTreeMap<String, String>,
}
impl std::fmt::Debug for ProviderOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderOptions")
            .field("id", &self.id)
            .field("base_url", &"[validated endpoint]")
            .field("auth", &"[redacted]")
            .field("headers", &"[redacted]")
            .finish()
    }
}
impl ProviderOptions {
    /// Creates provider configuration; the builder validates it before use.
    pub fn new(id: impl Into<String>, base_url: impl Into<String>, auth: Auth) -> Self {
        Self {
            id: id.into(),
            base_url: base_url.into(),
            auth,
            headers: BTreeMap::new(),
        }
    }
    pub(crate) fn validate(&mut self) -> Result<(), ConfigError> {
        let invalid = || ConfigError::Invalid("provider URL, headers or identity".into());
        let mut url = reqwest::Url::parse(&self.base_url).map_err(|_| invalid())?;
        if self.id.is_empty()
            || !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(invalid());
        }
        let path = url.path().trim_end_matches('/').to_owned();
        url.set_path(&path);
        self.base_url = url.as_str().trim_end_matches('/').into();
        self.header_map().map_err(|_| invalid())?;
        Ok(())
    }
    pub(crate) fn header_map(
        &self,
    ) -> Result<reqwest::header::HeaderMap, reqwest::header::InvalidHeaderValue> {
        use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
        let mut headers = HeaderMap::new();
        // HeaderName has another error type; produce a generic invalid-value error without input.
        let invalid = || HeaderValue::from_str("\n").expect_err("newline is never a header value");
        for (key, value) in &self.headers {
            let key = HeaderName::from_bytes(key.as_bytes()).map_err(|_| invalid())?;
            let mut value = HeaderValue::from_str(value)?;
            value.set_sensitive(true);
            headers.insert(key, value);
        }
        match &self.auth {
            Auth::None => {}
            Auth::Bearer(secret) => {
                let mut value = HeaderValue::from_str(&format!("Bearer {}", secret.expose()))?;
                value.set_sensitive(true);
                headers.insert(reqwest::header::AUTHORIZATION, value);
            }
            Auth::ApiKeyHeader { name, value } => {
                let key = HeaderName::from_bytes(name.as_bytes()).map_err(|_| invalid())?;
                let mut value = HeaderValue::from_str(value.expose())?;
                value.set_sensitive(true);
                headers.insert(key, value);
            }
        }
        Ok(headers)
    }
}
/// Protocol-specific configuration; names never activate hidden behaviors.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "api",
    content = "options",
    rename_all = "kebab-case",
    deny_unknown_fields
)]
pub enum Compatibility {
    /// Standard adapter defaults.
    #[default]
    Default,
    /// OpenAI Chat variations.
    #[serde(rename = "openai-chat")]
    OpenAiChat(OpenAiChatCompatibility),
}
/// Whether to request a final streaming usage chunk.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StreamUsageMode {
    /// Include stream_options.include_usage.
    #[default]
    Request,
    /// Omit stream_options.
    Omit,
}
/// Which token limit field the endpoint accepts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MaxTokensField {
    /// max_tokens.
    #[default]
    MaxTokens,
    /// max_completion_tokens.
    MaxCompletionTokens,
}
/// Role for the top-level instruction.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SystemRole {
    /// system.
    #[default]
    System,
    /// developer.
    Developer,
}
/// Supported OpenAI-compatible protocol variations.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OpenAiChatCompatibility {
    /// Streaming usage behavior.
    pub stream_usage: StreamUsageMode,
    /// Output limit field.
    pub max_tokens_field: MaxTokensField,
    /// Instruction role.
    pub system_role: SystemRole,
}
pub(crate) fn validate_model(model: &Model) -> Result<(), ConfigError> {
    if model.key.id.is_empty()
        || model.context_window == Some(0)
        || model.max_output_tokens == Some(0)
    {
        return Err(ConfigError::Invalid("model identity or capacity".into()));
    }
    if matches!(model.compatibility, Compatibility::OpenAiChat(_))
        && model.api != ApiKind::OpenAiChat
    {
        return Err(ConfigError::Invalid(
            "compatibility does not match model API".into(),
        ));
    }
    Ok(())
}
