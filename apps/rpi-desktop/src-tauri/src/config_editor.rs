//! Redacted reading and validated saving of `$RPI_HOME/config.toml` via `rpi-config`.
//!
//! Existing secrets (literal `api_key`, `headers`, `server.token`, `mcp_servers`) are never
//! returned to the frontend and are preserved intact when saving edits unless explicitly replaced.

use crate::error::DesktopError;
use rpi_config::{HostConfigFile, ProviderApi, RpiHome, expand_env_vars};
use rpi_policy::{PermissionMode, SandboxModeName};
use rpi_protocol::ReasoningEffort;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    time::Duration,
};

/// Redacted editable host configuration DTO surfaced to the Desktop Settings page.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostSettingsView {
    /// Path to `$RPI_HOME/config.toml`.
    pub config_path: String,
    /// Whether `$RPI_HOME/config.toml` currently exists on disk.
    pub exists: bool,
    /// Default model (`<provider>/<model>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Default reasoning effort (`low`, `medium`, `high`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<ReasoningEffort>,
    /// Default permission mode (`read_only`, `auto`, `full_access`).
    pub permission_mode: String,
    /// Default OS sandbox mode (`read-only`, `workspace-write`, `unrestricted`).
    pub sandbox_mode: String,
    /// Daemon idle session auto-unload timeout in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_unload_seconds: Option<u64>,
    /// Default max steps per run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_steps: Option<usize>,
    /// Configured providers (with API keys redacted or shown only as `${ENV_VAR}` placeholders).
    pub providers: Vec<ProviderSettingsItem>,
}

/// Redacted provider entry for the Desktop Settings UI.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderSettingsItem {
    /// Provider key under `[providers.<name>]`.
    pub name: String,
    /// Wire API (`"openai-chat"` or `"anthropic-messages"`).
    pub api: ProviderApi,
    /// Upstream base URL.
    pub base_url: String,
    /// Configured model IDs under this provider.
    pub models: Vec<String>,
    /// Optional max output tokens per step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    /// Optional context window size in tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// Whether models on this provider accept image inputs.
    pub image_input: bool,
    /// Whether an API key is already stored in `config.toml`.
    pub has_api_key: bool,
    /// Safe display hint: shows `"${ENV_VAR}"` if placeholder, `""` if unset, or `"[configured]"` if literal.
    pub api_key_display: String,
}

/// Update payload sent from the Desktop Settings UI to update `$RPI_HOME/config.toml`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostSettingsUpdate {
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub reasoning: Option<ReasoningEffort>,
    pub permission_mode: String,
    pub sandbox_mode: String,
    #[serde(default)]
    pub idle_unload_seconds: Option<u64>,
    #[serde(default)]
    pub max_steps: Option<usize>,
    pub providers: Vec<ProviderSettingsPatch>,
}

/// Editable provider patch (omitting `api_key_override` preserves any existing key in `config.toml`).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderSettingsPatch {
    pub name: String,
    pub api: ProviderApi,
    pub base_url: String,
    pub models: Vec<String>,
    #[serde(default)]
    pub max_tokens: Option<u64>,
    #[serde(default)]
    pub context_window: Option<u64>,
    #[serde(default)]
    pub image_input: bool,
    /// Optional new API key or `${ENV_VAR}` placeholder. `None` keeps existing key untouched;
    /// `Some("")` clears the key.
    #[serde(default)]
    pub api_key_override: Option<String>,
}

/// Reads `$RPI_HOME/config.toml` into a secret-free [`HostSettingsView`].
pub fn read_host_settings(home: &RpiHome) -> Result<HostSettingsView, DesktopError> {
    let path = home.config_file();
    let exists = path.exists();
    let parsed = if exists {
        HostConfigFile::load(&path)?
    } else {
        HostConfigFile::default()
    };

    let permission_mode = match parsed.permissions.mode.unwrap_or(PermissionMode::Auto) {
        PermissionMode::ReadOnly => "read_only",
        PermissionMode::Auto => "auto",
        PermissionMode::FullAccess => "full_access",
    }
    .to_owned();

    let sandbox_mode = match parsed
        .sandbox
        .mode
        .unwrap_or(SandboxModeName::WorkspaceWrite)
    {
        SandboxModeName::ReadOnly => "read-only",
        SandboxModeName::WorkspaceWrite => "workspace-write",
        SandboxModeName::Unrestricted => "unrestricted",
    }
    .to_owned();

    let providers = parsed
        .providers
        .into_iter()
        .map(|(name, entry)| {
            let (has_api_key, api_key_display) = match entry.api_key.as_deref() {
                Some(raw) if !raw.trim().is_empty() => {
                    let trimmed = raw.trim();
                    if is_pure_env_placeholder(trimmed) {
                        (true, trimmed.to_owned())
                    } else {
                        (true, "[configured]".to_owned())
                    }
                }
                _ => (false, String::new()),
            };
            ProviderSettingsItem {
                name,
                api: entry.api.unwrap_or(ProviderApi::OpenAiChat),
                base_url: entry.base_url.unwrap_or_default(),
                models: entry.models,
                max_tokens: entry.max_tokens,
                context_window: entry.context_window,
                image_input: entry.image_input.unwrap_or(false),
                has_api_key,
                api_key_display,
            }
        })
        .collect();

    Ok(HostSettingsView {
        config_path: path.display().to_string(),
        exists,
        model: parsed.model,
        reasoning: parsed.reasoning,
        permission_mode,
        sandbox_mode,
        idle_unload_seconds: parsed.server.and_then(|s| s.idle_unload_seconds),
        max_steps: parsed.defaults.max_steps,
        providers,
    })
}

/// Input for probing a provider's `/models` discovery endpoint.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FetchProviderModelsInput {
    /// Existing provider key in `config.toml` (used to reuse stored literal keys/headers safely).
    #[serde(default)]
    pub provider_name: Option<String>,
    /// Wire protocol (`"openai-chat"` or `"anthropic-messages"`).
    pub api: ProviderApi,
    /// Upstream provider base URL.
    pub base_url: String,
    /// Optional unsaved API key or `${ENV_VAR}` entered in the UI.
    #[serde(default)]
    pub api_key_override: Option<String>,
}

/// Queries the provider's `/models` endpoint from Rust (keeping stored secrets out of the WebView)
/// and returns deduplicated, sorted model IDs.
pub async fn fetch_provider_models(
    home: &RpiHome,
    input: FetchProviderModelsInput,
) -> Result<Vec<String>, DesktopError> {
    let base = input.base_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err(DesktopError::InvalidInput(
            "provider base URL is required to fetch models".into(),
        ));
    }

    let existing_entry = input
        .provider_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|name| {
            let path = home.config_file();
            HostConfigFile::load(&path)
                .ok()
                .and_then(|cfg| cfg.providers.get(name).cloned())
        });

    // Resolve API key without ever sending literal secrets to the frontend.
    let raw_key = match input.api_key_override.as_deref().map(str::trim) {
        Some(k) if !k.is_empty() && k != "[configured]" => Some(k.to_owned()),
        Some("") => None,
        _ => existing_entry
            .as_ref()
            .and_then(|e| e.api_key.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
    };

    let resolved_key = match raw_key {
        Some(raw) => Some(
            expand_env_vars(&raw, "provider.api_key")
                .map_err(|err| DesktopError::InvalidInput(err.to_string()))?,
        ),
        None => None,
    };

    // Resolve any extra custom headers from existing `config.toml` entry.
    let mut extra_headers: Vec<(String, String)> = Vec::new();
    if let Some(entry) = &existing_entry {
        for (k, v) in &entry.headers {
            if let Ok(expanded) = expand_env_vars(v, &format!("provider.headers.{k}")) {
                extra_headers.push((k.clone(), expanded));
            }
        }
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|err| DesktopError::Runtime(format!("building HTTP client: {err}")))?;

    let candidate_urls = build_models_urls(base, input.api);
    let mut last_error: Option<String> = None;

    for url in &candidate_urls {
        let mut req = client.get(url).header("accept", "application/json");
        for (k, v) in &extra_headers {
            req = req.header(k, v);
        }
        if let Some(key) = &resolved_key {
            match input.api {
                ProviderApi::AnthropicMessages => {
                    req = req
                        .header("x-api-key", key)
                        .header("anthropic-version", "2023-06-01")
                        .bearer_auth(key);
                }
                ProviderApi::OpenAiChat => {
                    req = req.bearer_auth(key);
                }
            }
        } else if input.api == ProviderApi::AnthropicMessages {
            req = req.header("anthropic-version", "2023-06-01");
        }

        match req.send().await {
            Ok(resp) if resp.status().is_success() => {
                let body: serde_json::Value = resp.json().await.map_err(|err| {
                    DesktopError::Runtime(format!("invalid JSON from {url}: {err}"))
                })?;
                let models = extract_model_ids(&body);
                if !models.is_empty() {
                    return Ok(models);
                }
                last_error = Some(format!("{url} returned no models"));
            }
            Ok(resp) => {
                let status = resp.status();
                let snippet = resp.text().await.unwrap_or_default();
                let short = snippet.trim().chars().take(160).collect::<String>();
                last_error = Some(if short.is_empty() {
                    format!("{url} returned HTTP {status}")
                } else {
                    format!("{url} returned HTTP {status}: {short}")
                });
            }
            Err(err) => {
                last_error = Some(format!("request to {url} failed: {err}"));
            }
        }
    }

    Err(DesktopError::Runtime(last_error.unwrap_or_else(|| {
        "could not discover models from provider endpoint".into()
    })))
}

fn build_models_urls(base: &str, api: ProviderApi) -> Vec<String> {
    let trimmed = base.trim_end_matches('/');
    if trimmed.ends_with("/models") {
        return vec![trimmed.to_owned()];
    }
    let has_v1 = trimmed.ends_with("/v1");
    match (api, has_v1) {
        (_, true) => vec![format!("{trimmed}/models")],
        (ProviderApi::AnthropicMessages, false) => {
            vec![format!("{trimmed}/v1/models"), format!("{trimmed}/models")]
        }
        (ProviderApi::OpenAiChat, false) => {
            vec![format!("{trimmed}/models"), format!("{trimmed}/v1/models")]
        }
    }
}

fn extract_model_ids(body: &serde_json::Value) -> Vec<String> {
    let mut ids = BTreeSet::new();
    let arrays = [
        body.get("data").and_then(serde_json::Value::as_array),
        body.get("models").and_then(serde_json::Value::as_array),
        body.as_array(),
    ];
    for arr in arrays.into_iter().flatten() {
        for item in arr {
            if let Some(s) = item.as_str() {
                let t = s.trim();
                if !t.is_empty() {
                    ids.insert(t.to_owned());
                }
            } else if let Some(obj) = item.as_object() {
                let candidate = obj
                    .get("id")
                    .or_else(|| obj.get("name"))
                    .or_else(|| obj.get("model"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(id) = candidate {
                    ids.insert(id.to_owned());
                }
            }
        }
    }
    ids.into_iter().collect()
}

/// Applies `patch` to `$RPI_HOME/config.toml` while preserving existing untouched sections and secrets,
/// validates strict `HostConfigFile` deserialization, and writes atomically.
pub fn save_host_settings(
    home: &RpiHome,
    patch: HostSettingsUpdate,
) -> Result<HostSettingsView, DesktopError> {
    let path = home.config_file();
    let mut doc: toml::Table = if path.exists() {
        let raw = fs::read_to_string(&path).map_err(|source| DesktopError::Io {
            path: path.clone(),
            source,
        })?;
        toml::from_str(&raw).map_err(|err| {
            DesktopError::InvalidInput(format!("existing config.toml is invalid TOML: {err}"))
        })?
    } else {
        toml::Table::new()
    };

    // Preserve existing provider secrets/headers by name.
    let existing_providers: BTreeMap<String, toml::Table> = doc
        .get("providers")
        .and_then(toml::Value::as_table)
        .map(|tbl| {
            tbl.iter()
                .filter_map(|(k, v)| v.as_table().cloned().map(|t| (k.clone(), t)))
                .collect()
        })
        .unwrap_or_default();

    set_or_remove_string(&mut doc, "model", patch.model);
    if let Some(reasoning) = patch.reasoning {
        let value = match reasoning {
            ReasoningEffort::Low => "low",
            ReasoningEffort::Medium => "medium",
            ReasoningEffort::High => "high",
        };
        doc.insert("reasoning".into(), toml::Value::String(value.into()));
    } else {
        doc.remove("reasoning");
    }

    // [permissions]
    if !matches!(
        patch.permission_mode.as_str(),
        "read_only" | "auto" | "full_access"
    ) {
        return Err(DesktopError::InvalidInput(format!(
            "unsupported permission mode `{}`",
            patch.permission_mode
        )));
    }
    let permissions = ensure_table(&mut doc, "permissions");
    permissions.insert(
        "mode".into(),
        toml::Value::String(patch.permission_mode.clone()),
    );

    // [sandbox]
    if !matches!(
        patch.sandbox_mode.as_str(),
        "read-only" | "workspace-write" | "unrestricted"
    ) {
        return Err(DesktopError::InvalidInput(format!(
            "unsupported sandbox mode `{}`",
            patch.sandbox_mode
        )));
    }
    let sandbox = ensure_table(&mut doc, "sandbox");
    sandbox.insert("mode".into(), toml::Value::String(patch.sandbox_mode));

    // [defaults]
    if let Some(max_steps) = patch.max_steps {
        let defaults = ensure_table(&mut doc, "defaults");
        defaults.insert("max_steps".into(), toml::Value::Integer(max_steps as i64));
    } else if let Some(defaults) = doc.get_mut("defaults").and_then(toml::Value::as_table_mut) {
        defaults.remove("max_steps");
    }

    // [server]
    if let Some(idle) = patch.idle_unload_seconds {
        if idle == 0 {
            return Err(DesktopError::InvalidInput(
                "idle_unload_seconds must be greater than 0".into(),
            ));
        }
        let server = ensure_table(&mut doc, "server");
        server.insert(
            "idle_unload_seconds".into(),
            toml::Value::Integer(idle as i64),
        );
    } else if let Some(server) = doc.get_mut("server").and_then(toml::Value::as_table_mut) {
        server.remove("idle_unload_seconds");
    }

    // [providers]
    let mut new_providers = toml::Table::new();
    for entry in patch.providers {
        let name = entry.name.trim();
        if name.is_empty() {
            return Err(DesktopError::InvalidInput(
                "provider name must not be empty".into(),
            ));
        }
        let mut tbl = existing_providers.get(name).cloned().unwrap_or_default();
        let api_str = match entry.api {
            ProviderApi::OpenAiChat => "openai-chat",
            ProviderApi::AnthropicMessages => "anthropic-messages",
        };
        tbl.insert("api".into(), toml::Value::String(api_str.into()));
        tbl.insert(
            "base_url".into(),
            toml::Value::String(entry.base_url.trim().into()),
        );
        let models: Vec<toml::Value> = entry
            .models
            .into_iter()
            .map(|m| m.trim().to_owned())
            .filter(|m| !m.is_empty())
            .map(toml::Value::String)
            .collect();
        tbl.insert("models".into(), toml::Value::Array(models));

        if let Some(max_tokens) = entry.max_tokens {
            let val = i64::try_from(max_tokens).map_err(|_| {
                DesktopError::InvalidInput("max_tokens exceeds TOML integer range".into())
            })?;
            tbl.insert("max_tokens".into(), toml::Value::Integer(val));
        } else {
            tbl.remove("max_tokens");
        }
        if let Some(ctx) = entry.context_window {
            let val = i64::try_from(ctx).map_err(|_| {
                DesktopError::InvalidInput("context_window exceeds TOML integer range".into())
            })?;
            tbl.insert("context_window".into(), toml::Value::Integer(val));
        } else {
            tbl.remove("context_window");
        }
        if entry.image_input {
            tbl.insert("image_input".into(), toml::Value::Boolean(true));
        } else {
            tbl.remove("image_input");
        }

        if let Some(override_key) = entry.api_key_override {
            let trimmed = override_key.trim();
            if trimmed.is_empty() {
                tbl.remove("api_key");
            } else if trimmed != "[configured]" {
                tbl.insert("api_key".into(), toml::Value::String(trimmed.to_owned()));
            }
        }

        new_providers.insert(name.to_owned(), toml::Value::Table(tbl));
    }
    if new_providers.is_empty() {
        doc.remove("providers");
    } else {
        doc.insert("providers".into(), toml::Value::Table(new_providers));
    }

    let rendered = toml::to_string_pretty(&doc)
        .map_err(|err| DesktopError::Runtime(format!("serializing config.toml: {err}")))?;

    // Strict schema check before touching disk.
    let _: HostConfigFile = toml::from_str(&rendered).map_err(|err| {
        DesktopError::InvalidInput(format!("updated config failed schema validation: {err}"))
    })?;

    write_atomic(&path, &rendered)?;
    read_host_settings(home)
}

fn ensure_table<'a>(root: &'a mut toml::Table, key: &str) -> &'a mut toml::Table {
    if !matches!(root.get(key), Some(toml::Value::Table(_))) {
        root.insert(key.into(), toml::Value::Table(toml::Table::new()));
    }
    root.get_mut(key)
        .and_then(toml::Value::as_table_mut)
        .expect("inserted table exists")
}

fn set_or_remove_string(root: &mut toml::Table, key: &str, value: Option<String>) {
    match value.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()) {
        Some(v) => {
            root.insert(key.into(), toml::Value::String(v));
        }
        None => {
            root.remove(key);
        }
    }
}

fn is_pure_env_placeholder(raw: &str) -> bool {
    raw.starts_with("${")
        && raw.ends_with('}')
        && raw.len() > 3
        && raw[2..raw.len() - 1]
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn write_atomic(path: &Path, content: &str) -> Result<(), DesktopError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|source| DesktopError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let tmp = path.with_extension("toml.tmp");
    fs::write(&tmp, content).map_err(|source| DesktopError::Io {
        path: tmp.clone(),
        source,
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp, path).map_err(|source| DesktopError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_host_settings_preserves_existing_literal_secrets_and_redacts_view() {
        let dir = tempfile::tempdir().unwrap();
        let home = RpiHome::new(dir.path(), None);
        fs::write(
            home.config_file(),
            r#"
model = "openai/gpt-4.1"

[providers.openai]
api = "openai-chat"
base_url = "https://api.openai.com/v1"
api_key = "literal-secret-must-never-leak"
models = ["gpt-4.1"]
"#,
        )
        .unwrap();

        let view = read_host_settings(&home).unwrap();
        assert_eq!(view.providers.len(), 1);
        assert!(view.providers[0].has_api_key);
        assert_eq!(view.providers[0].api_key_display, "[configured]");

        let saved = save_host_settings(
            &home,
            HostSettingsUpdate {
                model: Some("openai/gpt-4.1-mini".into()),
                reasoning: Some(ReasoningEffort::Medium),
                permission_mode: "auto".into(),
                sandbox_mode: "workspace-write".into(),
                idle_unload_seconds: Some(900),
                max_steps: Some(40),
                providers: vec![ProviderSettingsPatch {
                    name: "openai".into(),
                    api: ProviderApi::OpenAiChat,
                    base_url: "https://api.openai.com/v1".into(),
                    models: vec!["gpt-4.1".into(), "gpt-4.1-mini".into()],
                    max_tokens: Some(4096),
                    context_window: Some(128000),
                    image_input: true,
                    api_key_override: None,
                }],
            },
        )
        .unwrap();

        assert_eq!(saved.model.as_deref(), Some("openai/gpt-4.1-mini"));
        assert_eq!(saved.idle_unload_seconds, Some(900));
        assert_eq!(saved.providers[0].api_key_display, "[configured]");

        let on_disk = fs::read_to_string(home.config_file()).unwrap();
        assert!(on_disk.contains("literal-secret-must-never-leak"));
    }

    #[test]
    fn extract_model_ids_supports_openai_anthropic_and_bare_array_shapes() {
        let openai = serde_json::json!({
            "object": "list",
            "data": [
                { "id": "gateway/vendor/model-v4" },
                { "id": "claude-sonnet-4-5" },
                { "id": "claude-sonnet-4-5" }
            ]
        });
        assert_eq!(
            extract_model_ids(&openai),
            vec!["claude-sonnet-4-5", "gateway/vendor/model-v4"]
        );

        let ollama = serde_json::json!({
            "models": [{ "name": "qwen2.5-coder:32b" }]
        });
        assert_eq!(extract_model_ids(&ollama), vec!["qwen2.5-coder:32b"]);

        assert_eq!(
            build_models_urls("http://127.0.0.1:3425/v1", ProviderApi::AnthropicMessages),
            vec!["http://127.0.0.1:3425/v1/models"]
        );
        assert_eq!(
            build_models_urls("https://api.anthropic.com", ProviderApi::AnthropicMessages),
            vec![
                "https://api.anthropic.com/v1/models",
                "https://api.anthropic.com/models"
            ]
        );
    }
}
