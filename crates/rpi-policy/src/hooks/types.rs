//! Domain types, compiled hook representation, and JSON wire protocols for programmable hooks.

use crate::{
    config::{CompiledGlob, HookConfig, compile_glob},
    error::PolicyConfigError,
    model::{ConfigTier, EvaluationResult, ToolAction},
};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use serde_json::Value;
use std::{collections::BTreeMap, fmt, path::Path, str::FromStr};
use url::Url;

/// Default execution timeout for a single hook invocation (5 seconds).
pub const DEFAULT_HOOK_TIMEOUT_MS: u64 = 5_000;

/// Maximum permitted timeout for a single hook invocation (30 seconds).
pub const MAX_HOOK_TIMEOUT_MS: u64 = 30_000;

/// Default hard byte cap for command stdout or HTTP webhook response bodies (64 KiB).
pub const DEFAULT_HOOK_MAX_OUTPUT_BYTES: usize = 64 * 1024;

/// Maximum consecutive `ModifyInput` re-evaluation iterations allowed for a single tool call.
pub const MAX_MODIFY_INPUT_ITERATIONS: usize = 3;

/// Lifecycle hook event selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookEvent {
    /// Invoked after policy (or approval) allows a tool call and immediately before execution.
    #[serde(alias = "PreToolUse")]
    PreToolUse,
    /// Invoked only when deterministic policy evaluation resolves to `Ask`.
    #[serde(alias = "PermissionRequest")]
    PermissionRequest,
}

impl HookEvent {
    /// Returns the canonical snake_case event identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PreToolUse => "pre_tool_use",
            Self::PermissionRequest => "permission_request",
        }
    }
}

impl fmt::Display for HookEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for HookEvent {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "pre_tool_use" | "PreToolUse" | "pre-tool-use" => Ok(Self::PreToolUse),
            "permission_request" | "PermissionRequest" | "permission-request" => {
                Ok(Self::PermissionRequest)
            }
            other => Err(format!(
                "unsupported hook event `{other}` (expected `pre_tool_use` or `permission_request`)"
            )),
        }
    }
}

/// Transport handler configured for a [`CompiledHook`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HookHandler {
    /// Local subprocess receiving [`HookPayload`] JSON on stdin and returning decision JSON on stdout.
    Command {
        /// Executable and argument vector (`argv[0]` is invoked directly without a shell).
        argv: Vec<String>,
        /// Effective timeout in milliseconds (clamped to [`MAX_HOOK_TIMEOUT_MS`]).
        timeout_ms: u64,
        /// Hard stdout byte cap before terminating the hook fail-closed.
        max_output_bytes: usize,
    },
    /// HTTP/HTTPS webhook receiving a `POST` request with [`HookPayload`] JSON body.
    Http {
        /// Target `http://` or `https://` endpoint URL.
        url: String,
        /// Additional HTTP headers sent on the request.
        #[serde(default)]
        headers: BTreeMap<String, String>,
        /// Effective timeout in milliseconds (clamped to [`MAX_HOOK_TIMEOUT_MS`]).
        timeout_ms: u64,
        /// Hard response body byte cap before aborting fail-closed.
        max_output_bytes: usize,
    },
}

/// Validated, pre-compiled hook definition retaining its originating [`ConfigTier`].
#[derive(Debug, Clone)]
pub struct CompiledHook {
    /// Unique or positional identifier for tracing and diagnostics.
    pub id: String,
    /// Configuration tier that declared this hook (`Managed` executes first).
    pub tier: ConfigTier,
    /// Lifecycle event on which this hook triggers.
    pub event: HookEvent,
    /// Command or HTTP transport handler.
    pub handler: HookHandler,
    /// Normalized lowercase tool selector filters (empty matches all tools).
    pub tools: Vec<String>,
    /// Optional compiled MCP server glob matcher (when present, matches only MCP actions).
    pub mcp_server: Option<CompiledGlob>,
}

impl CompiledHook {
    /// Validates and compiles a [`HookConfig`] into a [`CompiledHook`].
    pub fn from_config(
        tier: ConfigTier,
        cfg: &HookConfig,
        fallback_index: usize,
        source_path: &Path,
    ) -> Result<Self, PolicyConfigError> {
        let id = cfg
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("hook[{fallback_index}]:{}", cfg.event.trim()));

        let event =
            HookEvent::from_str(&cfg.event).map_err(|message| PolicyConfigError::InvalidHook {
                path: source_path.to_path_buf(),
                hook_id: id.clone(),
                message,
            })?;

        let timeout_ms = match cfg.timeout_ms {
            Some(0) => {
                return Err(PolicyConfigError::InvalidHook {
                    path: source_path.to_path_buf(),
                    hook_id: id,
                    message: "timeout_ms must be greater than 0".to_owned(),
                });
            }
            Some(ms) => ms.min(MAX_HOOK_TIMEOUT_MS),
            None => DEFAULT_HOOK_TIMEOUT_MS,
        };

        let max_output_bytes = match cfg.max_output_bytes {
            Some(0) => {
                return Err(PolicyConfigError::InvalidHook {
                    path: source_path.to_path_buf(),
                    hook_id: id,
                    message: "max_output_bytes must be greater than 0".to_owned(),
                });
            }
            Some(limit) => limit,
            None => DEFAULT_HOOK_MAX_OUTPUT_BYTES,
        };

        let cmd_argv = cfg
            .command
            .as_ref()
            .filter(|argv| !argv.is_empty())
            .cloned();
        let url_str = cfg
            .url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .map(ToOwned::to_owned);

        let handler = match (cmd_argv, url_str) {
            (Some(_), Some(_)) => {
                return Err(PolicyConfigError::InvalidHook {
                    path: source_path.to_path_buf(),
                    hook_id: id,
                    message: "hook must specify exactly one of `command` or `url`, not both"
                        .to_owned(),
                });
            }
            (None, None) => {
                return Err(PolicyConfigError::InvalidHook {
                    path: source_path.to_path_buf(),
                    hook_id: id,
                    message: "hook must specify a non-empty `command` or `url`".to_owned(),
                });
            }
            (Some(argv), None) => {
                if argv[0].trim().is_empty() {
                    return Err(PolicyConfigError::InvalidHook {
                        path: source_path.to_path_buf(),
                        hook_id: id,
                        message: "hook `command[0]` executable must not be empty".to_owned(),
                    });
                }
                HookHandler::Command {
                    argv,
                    timeout_ms,
                    max_output_bytes,
                }
            }
            (None, Some(url)) => {
                let parsed = Url::parse(&url).map_err(|err| PolicyConfigError::InvalidHook {
                    path: source_path.to_path_buf(),
                    hook_id: id.clone(),
                    message: format!("invalid hook URL `{url}`: {err}"),
                })?;
                if !matches!(parsed.scheme(), "http" | "https") {
                    return Err(PolicyConfigError::InvalidHook {
                        path: source_path.to_path_buf(),
                        hook_id: id,
                        message: format!(
                            "hook URL scheme `{}` is not supported (expected `http` or `https`)",
                            parsed.scheme()
                        ),
                    });
                }
                HookHandler::Http {
                    url,
                    headers: cfg.headers.clone(),
                    timeout_ms,
                    max_output_bytes,
                }
            }
        };

        let tools: Vec<String> = cfg
            .tools
            .as_ref()
            .map(|t| {
                t.iter()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        let mcp_server = match cfg.mcp_server.as_deref().map(str::trim) {
            Some(raw) if !raw.is_empty() => {
                let compiled =
                    compile_glob(raw).map_err(|message| PolicyConfigError::InvalidHook {
                        path: source_path.to_path_buf(),
                        hook_id: id.clone(),
                        message: format!("invalid mcp_server glob `{raw}`: {message}"),
                    })?;
                Some(compiled)
            }
            Some(_) => {
                return Err(PolicyConfigError::InvalidHook {
                    path: source_path.to_path_buf(),
                    hook_id: id,
                    message: "mcp_server filter must not be empty".to_owned(),
                });
            }
            None => None,
        };

        Ok(Self {
            id,
            tier,
            event,
            handler,
            tools,
            mcp_server,
        })
    }

    /// Returns `true` if this hook matches `event`, `tool_name`, and normalized `action`.
    #[must_use]
    pub fn matches(&self, event: HookEvent, tool_name: &str, action: &ToolAction) -> bool {
        if self.event != event {
            return false;
        }

        if let Some(server_glob) = &self.mcp_server {
            let ToolAction::McpCall { server_name, .. } = action else {
                return false;
            };
            if !server_glob.is_match(server_name) {
                return false;
            }
        }

        if self.tools.is_empty() {
            return true;
        }

        let lower_tool = tool_name.trim().to_ascii_lowercase();
        let action_aliases: &[&str] = match action {
            ToolAction::FileRead { .. } => &["file_read", "read", "grep", "find", "ls"],
            ToolAction::FileWrite { .. } => &["file_write", "write", "edit"],
            ToolAction::ShellExec { .. } => &["shell_exec", "bash", "shell"],
            ToolAction::NetworkFetch { .. } => &["network_fetch", "fetch", "web_fetch"],
            ToolAction::McpCall { .. } => &["mcp", "mcp_call"],
            ToolAction::GenericTool { .. } => &[],
        };

        self.tools.iter().any(|selector| {
            selector == "*"
                || selector == &lower_tool
                || action_aliases.contains(&selector.as_str())
                || match action {
                    ToolAction::McpCall {
                        tool_name: mcp_tool,
                        ..
                    } => selector.eq_ignore_ascii_case(mcp_tool),
                    ToolAction::GenericTool {
                        tool_name: generic_name,
                        ..
                    } => selector.eq_ignore_ascii_case(generic_name),
                    _ => false,
                }
        })
    }
}

/// Standard JSON payload delivered to Command hooks (via stdin) and HTTP hooks (via POST body).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookPayload {
    /// Hook lifecycle event currently firing.
    pub event: HookEvent,
    /// Owning session identifier.
    pub session_id: String,
    /// Invoking agent or subagent identifier.
    pub agent_id: String,
    /// Raw tool name invoked by the model.
    pub tool_name: String,
    /// Raw JSON tool arguments prior to execution.
    pub raw_args: Value,
    /// Normalized canonical [`ToolAction`].
    pub tool_action: ToolAction,
    /// Deterministic [`EvaluationResult`] produced by `PolicyEngine`.
    pub evaluation: EvaluationResult,
}

/// JSON decision response protocol returned by a `PreToolUse` hook.
///
/// Serializes using `{"action": ...}` and accepts both `"action"` and `"decision"` discriminator
/// fields during deserialization (with `"allow"` accepted as an alias for `"continue"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreToolUseHookOutput {
    /// No objection; proceed with tool execution.
    Continue,
    /// Block tool execution with the supplied rationale.
    Deny {
        /// Human- and model-readable denial reason.
        reason: String,
    },
    /// Replace tool arguments (MUST trigger mandatory re-normalization and re-evaluation).
    ModifyInput {
        /// Replacement tool arguments JSON value.
        updated_args: Value,
    },
}

impl Serialize for PreToolUseHookOutput {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(tag = "action", rename_all = "snake_case")]
        enum Wire<'a> {
            Continue,
            Deny { reason: &'a str },
            ModifyInput { updated_args: &'a Value },
        }

        let wire = match self {
            Self::Continue => Wire::Continue,
            Self::Deny { reason } => Wire::Deny { reason },
            Self::ModifyInput { updated_args } => Wire::ModifyInput { updated_args },
        };
        wire.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for PreToolUseHookOutput {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        let obj = value
            .as_object()
            .ok_or_else(|| de::Error::custom("pre_tool_use hook output must be a JSON object"))?;

        let tag = obj
            .get("action")
            .or_else(|| obj.get("decision"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                de::Error::custom("pre_tool_use hook output missing string `action` or `decision`")
            })?;

        match tag.trim().to_ascii_lowercase().as_str() {
            "continue" | "allow" => Ok(Self::Continue),
            "deny" | "block" => {
                let reason = obj
                    .get("reason")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| "denied by pre_tool_use hook".to_owned());
                Ok(Self::Deny { reason })
            }
            "modify_input" => {
                let updated_args = obj
                    .get("updated_args")
                    .cloned()
                    .filter(|v| !v.is_null())
                    .ok_or_else(|| {
                        de::Error::custom(
                            "pre_tool_use `modify_input` output requires non-null `updated_args`",
                        )
                    })?;
                Ok(Self::ModifyInput { updated_args })
            }
            other => Err(de::Error::custom(format!(
                "unsupported pre_tool_use hook action `{other}`"
            ))),
        }
    }
}

/// JSON decision response protocol returned by a `PermissionRequest` hook.
///
/// Serializes using `{"action": ...}` and accepts both `"action"` and `"decision"` discriminator
/// fields during deserialization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionRequestHookOutput {
    /// Approve this single invocation.
    AllowOnce,
    /// Approve this invocation and install a session-scoped rule when a safe draft exists.
    AllowSession,
    /// Deny this invocation with a rationale.
    Deny {
        /// Human- and model-readable denial reason.
        reason: String,
    },
    /// Defer decision to the next hook or the underlying approval transport / human UI.
    Passthrough,
}

impl Serialize for PermissionRequestHookOutput {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(tag = "action", rename_all = "snake_case")]
        enum Wire<'a> {
            AllowOnce,
            AllowSession,
            Deny { reason: &'a str },
            Passthrough,
        }

        let wire = match self {
            Self::AllowOnce => Wire::AllowOnce,
            Self::AllowSession => Wire::AllowSession,
            Self::Deny { reason } => Wire::Deny { reason },
            Self::Passthrough => Wire::Passthrough,
        };
        wire.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for PermissionRequestHookOutput {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        let obj = value.as_object().ok_or_else(|| {
            de::Error::custom("permission_request hook output must be a JSON object")
        })?;

        let tag = obj
            .get("action")
            .or_else(|| obj.get("decision"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                de::Error::custom(
                    "permission_request hook output missing string `action` or `decision`",
                )
            })?;

        match tag.trim().to_ascii_lowercase().as_str() {
            "allow_once" | "allow" => Ok(Self::AllowOnce),
            "allow_session" => Ok(Self::AllowSession),
            "deny" | "block" => {
                let reason = obj
                    .get("reason")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| "denied by permission_request hook".to_owned());
                Ok(Self::Deny { reason })
            }
            "passthrough" | "passthrough_to_user" => Ok(Self::Passthrough),
            other => Err(de::Error::custom(format!(
                "unsupported permission_request hook action `{other}`"
            ))),
        }
    }
}

/// Aggregated outcome of running all matching `PreToolUse` hooks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreToolUseOutcome {
    /// All matching hooks returned `Continue` (or no hooks matched).
    Continue,
    /// A hook requested input modification; caller MUST re-normalize and re-evaluate.
    ModifyInput {
        /// Identifier of the hook that returned `ModifyInput`.
        hook_id: String,
        /// Replacement JSON arguments supplied by the hook.
        updated_args: Value,
    },
    /// A hook explicitly denied execution or failed (fail-closed).
    Denied {
        /// Identifier of the hook that denied or faulted.
        hook_id: String,
        /// Denial rationale or fault description.
        reason: String,
    },
}

/// Aggregated outcome of running matching `PermissionRequest` hooks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionRequestOutcome {
    /// A hook approved this single tool call.
    AllowOnce {
        /// Identifier of the approving hook.
        hook_id: String,
    },
    /// A hook approved this tool call for the current session.
    AllowSession {
        /// Identifier of the approving hook.
        hook_id: String,
    },
    /// A hook explicitly denied this tool call.
    Denied {
        /// Identifier of the denying hook.
        hook_id: String,
        /// Human- and model-readable denial rationale.
        reason: String,
    },
    /// No hook matched or all matching hooks deferred with `Passthrough`.
    Passthrough,
    /// A hook faulted (timeout, crash, non-2xx HTTP, or invalid JSON).
    ///
    /// Interactive transports fall back to prompting the user with an error note;
    /// Headless and `DontAsk` modes MUST fail closed to `Deny`.
    ErrorPassthrough {
        /// Identifier of the faulted hook.
        hook_id: String,
        /// Human-readable fault description.
        reason: String,
    },
}
