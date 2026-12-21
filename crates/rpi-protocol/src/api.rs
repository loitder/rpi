//! HTTP control-plane request, response, filter, and configuration DTOs.

use crate::{
    ApprovalScope, ArtifactId, Input, InputDelivery, Item, ItemId, Sequence, Session, SessionId,
    SessionOrigin, SessionStorage, Timestamp,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Response body for `GET /healthz`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct HealthResponse {
    /// Process health status (for example `"ok"`).
    pub status: String,
}

/// Response body for `GET /readyz`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ReadyResponse {
    /// Whether the server is ready to accept new requests.
    pub ready: bool,
    /// Human-readable readiness status (for example `"ready"` or `"shutting_down"`).
    pub status: String,
}

/// Response body for `GET /v1/info`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ServerInfo {
    /// Service name (for example `"rpi-server"`).
    pub name: String,
    /// Running server crate version.
    pub version: String,
    /// Wire protocol version identifier (for example `"v1"`).
    pub protocol_version: String,
    /// Advertised capability/feature flags.
    #[serde(default)]
    pub features: Vec<String>,
    /// Number of sessions currently loaded in memory.
    pub loaded_sessions: usize,
}

/// Sanitized server default configuration returned by `GET /v1/config` (never contains secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PublicConfig {
    /// Default working directory used when `CreateSessionRequest::cwd` is omitted.
    pub default_cwd: String,
    /// Allowed workspace root directories; empty means unrestricted.
    #[serde(default)]
    pub allowed_roots: Vec<String>,
    /// Default model profile identifier, if configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model_id: Option<String>,
    /// Server-enforced permission ceiling merged with client session policies.
    pub permissions_ceiling: PermissionsConfigDto,
    /// Whether clients are allowed to select `full_access` permission mode.
    pub allow_full_access: bool,
    /// Built-in tool names available by default.
    #[serde(default)]
    pub builtin_tools: Vec<String>,
    /// Default per-run `maxSteps` budget.
    pub default_max_steps: usize,
    /// Default approval deadline in milliseconds, if configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_approval_timeout_ms: Option<u64>,
    /// Idle session auto-unload timeout in seconds, if enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_unload_seconds: Option<u64>,
    /// Loaded configuration file paths ordered from lowest to highest precedence.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub config_files: Vec<String>,
}

/// Declarative capability flags exposed for a configured model profile.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ModelCapabilitiesDto {
    /// Whether the model accepts image inputs.
    pub image_input: bool,
    /// Whether the model supports reasoning controls and thinking output.
    pub reasoning: bool,
    /// Whether the model supports tool calling.
    pub tool_calling: bool,
}

/// Sanitized model profile descriptor returned by `GET /v1/models` (never contains API keys).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    /// Model profile identifier accepted by session creation APIs.
    pub id: String,
    /// Configured provider name.
    pub provider: String,
    /// Wire API adapter name (for example `"openai-chat"` or `"anthropic-messages"`).
    pub api: String,
    /// Whether this profile is the server's default model.
    #[serde(default)]
    pub is_default: bool,
    /// Informational context window size in tokens, if declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// Maximum output tokens per inference step, if declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    /// Declared model capabilities.
    pub capabilities: ModelCapabilitiesDto,
}

/// Scope filter for `GET /v1/sessions`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum SessionScopeFilter {
    /// Include both loaded and persisted-only sessions.
    #[default]
    All,
    /// Include only sessions currently loaded in memory.
    Loaded,
    /// Include only persisted sessions discovered on disk.
    Persisted,
}

/// Archive visibility filter for `GET /v1/sessions`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ArchivedFilter {
    /// Exclude archived sessions (default).
    #[default]
    False,
    /// Return only archived sessions.
    True,
    /// Include both archived and non-archived sessions.
    All,
}

/// Model reasoning effort level exposed across session and run options.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    /// Low reasoning effort.
    Low,
    /// Medium reasoning effort.
    Medium,
    /// High reasoning effort.
    High,
}

/// Partial model generation option override for sessions and runs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ModelOptionsPatch {
    /// Optional sampling temperature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    /// Optional maximum output tokens per step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    /// Optional explicit reasoning effort.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<ReasoningEffort>,
}

/// Permission operating mode governing both approval policy and OS sandbox boundary.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum PermissionModeDto {
    /// Read-only exploration (`read-only` OS sandbox); denies file writes, mutating shell, and non-read-only MCP calls.
    ReadOnly,
    /// Sandboxed auto mode (`workspace-write` OS sandbox, default): workspace edits, safe read-only shell,
    /// and sandboxed shell commands run without prompts; external/sensitive/unsandboxed/untrusted actions ask.
    #[default]
    Auto,
    /// Full access (`unrestricted`, no OS sandbox); skips approval prompts while honoring explicit `deny` rules.
    FullAccess,
}

/// Effect of an explicit permission rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum PermissionEffectDto {
    /// Explicitly authorize matching tool calls.
    Allow,
    /// Require per-call confirmation (disallowing reusable session grants).
    Ask,
    /// Explicitly reject matching tool calls.
    Deny,
}

/// One explicit policy rule aligned with `rpi-policy`'s unified `[[permissions.rules]]` model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PolicyRuleDto {
    /// Unique non-empty rule identifier within its declaring tier.
    pub id: String,
    /// Policy decision applied when matched (`allow`, `ask`, or `deny`).
    pub effect: PermissionEffectDto,
    /// Priority within its declaring tier (higher wins; defaults to `0`).
    #[serde(default)]
    pub priority: i32,
    /// Optional tool selector(s) (for example `["file_read"]`, `["shell_exec"]`, or `["*"]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool: Vec<String>,
    /// Optional path glob matcher(s) for file actions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path_glob: Vec<String>,
    /// Optional token-level `argv` command prefixes for shell subcommands.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command_prefix: Vec<Vec<String>>,
    /// Optional linear-time regex matched against shell subcommands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_regex: Option<String>,
    /// Optional external-directory predicate (`true` = outside workspace, `false` = inside workspace).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_directory: Option<bool>,
    /// Optional host glob matcher(s) for network fetch actions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub host_glob: Vec<String>,
    /// Optional MCP server name or glob matcher.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_server: Option<String>,
    /// Optional MCP tool name or glob matcher(s).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_tool: Vec<String>,
    /// Optional permission modes where this rule applies (empty means all modes).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modes: Vec<PermissionModeDto>,
    /// Optional human-readable rationale.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl PolicyRuleDto {
    /// Creates a minimal rule with the given `id` and `effect` and empty matchers.
    #[must_use]
    pub fn new(id: impl Into<String>, effect: PermissionEffectDto) -> Self {
        Self {
            id: id.into(),
            effect,
            priority: 0,
            tool: Vec::new(),
            path_glob: Vec::new(),
            command_prefix: Vec::new(),
            command_regex: None,
            external_directory: None,
            host_glob: Vec::new(),
            mcp_server: None,
            mcp_tool: Vec::new(),
            modes: Vec::new(),
            reason: None,
        }
    }
}

/// Session-level or server-ceiling permission policy DTO.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PermissionsConfigDto {
    /// Default mode for unresolved tool calls.
    #[serde(default)]
    pub mode: PermissionModeDto,
    /// Explicit rules (deny outranks ask, which outranks allow).
    #[serde(default)]
    pub rules: Vec<PolicyRuleDto>,
}

/// Request body for `POST /v1/sessions`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CreateSessionRequest {
    /// Optional human-readable session title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Optional working directory (must fall within server `allowedRoots` when configured).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Optional model profile identifier (defaults to server default model).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// Optional storage lifecycle mode (`memory`, `draft`, or `persisted`).
    /// Defaults to host `[sessions].lazy_materialize` policy when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persistence: Option<SessionStorage>,
    /// Optional explicit session provenance (defaults to [`SessionOrigin::User`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<SessionOrigin>,
    /// Optional initial model generation options.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<ModelOptionsPatch>,
    /// Optional permission policy (intersected with server ceiling).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<PermissionsConfigDto>,
    /// Optional approval timeout in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_timeout_ms: Option<u64>,
    /// Optional ordered list of enabled built-in tool names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub builtin_tools: Option<Vec<String>>,
    /// Optional default `maxSteps` limit for runs in this session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_steps: Option<usize>,
    /// Optional conservative context byte budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_budget: Option<usize>,
    /// Optional toggle for automatic context compaction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_compact: Option<bool>,
    /// Optional arbitrary key-value metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<BTreeMap<String, String>>,
}

/// Request body for `PATCH /v1/sessions/{sessionId}`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct UpdateSessionRequest {
    /// Updated session title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Replacement metadata key-value entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<BTreeMap<String, String>>,
    /// Archive or unarchive the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
    /// Updated model profile identifier (permitted only while the session is idle).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// Updated model generation options (permitted only while the session is idle).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<ModelOptionsPatch>,
}

/// Request body for `POST /v1/sessions/{sessionId}/open`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct OpenSessionRequest {
    /// Optional model profile identifier override when resuming the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// Optional model option overrides for the loaded owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<ModelOptionsPatch>,
    /// Optional permission policy override (intersected with server ceiling).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<PermissionsConfigDto>,
    /// Optional default `maxSteps` override for runs in this session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_steps: Option<usize>,
    /// Optional approval timeout override in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_timeout_ms: Option<u64>,
}

/// Diagnostics describing crash recovery actions performed while opening a persisted session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct RecoverySummary {
    /// Trailing partial bytes truncated from an incomplete last JSONL line.
    pub truncated_tail_bytes: u64,
    /// Number of previously in-flight runs settled as `incomplete` (`interrupted`).
    pub interrupted_runs: usize,
    /// Number of previously pending approvals marked `expired`.
    pub expired_approvals: usize,
}

/// Response body for `POST /v1/sessions/{sessionId}/open`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct OpenSessionResponse {
    /// Loaded session snapshot.
    pub session: Session,
    /// Recovery diagnostics, present when crash recovery repaired the log or settled interrupted work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovered: Option<RecoverySummary>,
}

/// Request body for `POST /v1/sessions/{sessionId}/close`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CloseSessionRequest {
    /// Whether to force cancellation and closure if a run is currently active (defaults to `false`).
    #[serde(default)]
    pub force: bool,
}

/// Response body for `POST /v1/sessions/{sessionId}/close`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CloseSessionResponse {
    /// Closed session identity (`ses_*`).
    pub id: SessionId,
    /// Always `true` once the session has been closed and unloaded.
    pub closed: bool,
}

/// Response body for `DELETE /v1/sessions/{sessionId}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct DeleteSessionResponse {
    /// Permanently deleted session identity (`ses_*`).
    pub id: SessionId,
    /// Always `true` once the persisted session log has been removed.
    pub deleted: bool,
}

/// Request body for `POST /v1/sessions/{sessionId}/fork`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ForkSessionRequest {
    /// Optional inclusive item boundary to fork from (defaults to the active branch head).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_item_id: Option<ItemId>,
    /// Optional title for the forked child session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Optional metadata for the forked child session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<BTreeMap<String, String>>,
}

/// Request body for `POST /v1/sessions/{sessionId}/compact`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CompactSessionRequest {
    /// Optional focus instructions guiding model-generated compaction summaries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// Optional caller-supplied summary text (generated by the model when omitted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Optional first verbatim item retained after the compaction boundary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retained_from_item_id: Option<ItemId>,
}

/// Response body for `POST /v1/sessions/{sessionId}/compact`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CompactSessionResponse {
    /// Newly committed [`Item::Compaction`] item.
    pub compaction_item: Item,
    /// Durable commit sequence after appending the compaction record.
    pub record_seq: Sequence,
}

/// Request body for `POST /v1/sessions/{sessionId}/checkout`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CheckoutRequest {
    /// Target branch head item, or `None` (`null`) to check out an empty context.
    #[serde(default)]
    pub item_id: Option<ItemId>,
}

/// Response body for `POST /v1/sessions/{sessionId}/checkout`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CheckoutResponse {
    /// Resulting active branch head item, or `None` (`null`) for an empty context.
    pub head_item_id: Option<ItemId>,
    /// Durable commit sequence after moving the branch pointer.
    pub record_seq: Sequence,
}

/// Request body for `POST /v1/sessions/{sessionId}/skills/{name}/expand`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ExpandSkillRequest {
    /// Optional argument string appended when expanding the skill instructions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<String>,
}

/// Response body for `POST /v1/sessions/{sessionId}/skills/{name}/expand`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ExpandSkillResponse {
    /// Resolved skill name.
    pub name: String,
    /// Path to the skill's `SKILL.md` file on disk.
    pub path: String,
    /// Server-expanded prompt text ready to submit as run input.
    pub expanded_text: String,
}

/// Request body for `POST /v1/sessions/{sessionId}/runs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct StartRunRequest {
    /// User prompt as either a bare string or an array of [`ContentPart`](crate::ContentPart).
    pub input: Input,
    /// Optional per-run override for `maxSteps`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_steps: Option<usize>,
    /// Optional per-run model generation option overrides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<ModelOptionsPatch>,
}

/// Request body for `POST /v1/sessions/{sessionId}/runs/{runId}/inputs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct EnqueueInputRequest {
    /// Delivery channel (`steer` or `follow_up`).
    pub delivery: InputDelivery,
    /// User input payload as either a bare string or an array of [`ContentPart`](crate::ContentPart).
    pub input: Input,
}

/// Response body for `POST /v1/sessions/{sessionId}/runs/{runId}/inputs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct EnqueueInputResponse {
    /// Always `true` once accepted into the active run's queue.
    pub accepted: bool,
    /// Durable commit sequence after recording the queued input.
    pub record_seq: Sequence,
}

/// Response body for `DELETE /v1/sessions/{sessionId}/runs/{runId}/inputs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ClearInputsResponse {
    /// Always `true` once unconsumed queued inputs have been cleared.
    pub cleared: bool,
}

/// Status filter for `GET /v1/approvals`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStatusFilter {
    /// Return only currently pending approvals (default).
    #[default]
    Pending,
    /// Return both pending and resolved approvals.
    All,
}

/// Summary of a single live session-scoped approval grant returned by `/permissions` introspection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionGrantDto {
    /// Stable grant identifier (for example `"grt_1"` or a session rule ID) usable for revocation.
    pub id: String,
    /// Human-readable description of the granted tool and scope.
    pub summary: String,
    /// Exact reusable approval scope granted for the live session.
    pub scope: ApprovalScope,
    /// Optional UTC timestamp when the grant was installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<Timestamp>,
}

/// Summary of one merged effective permission rule in exact evaluation precedence order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct EffectiveRuleDto {
    /// Configuration tier owning this rule (`managed`, `runtime_cli`, `project_local`, `session_memory`, `project_shared`, `user_global`, `built_in_default`).
    pub tier: String,
    /// Rule identifier within its tier.
    pub id: String,
    /// Verdict effect (`allow`, `ask`, or `deny`).
    pub effect: PermissionEffectDto,
    /// Numeric priority within its tier.
    pub priority: i32,
    /// Concise human-readable match selector summary.
    pub summary: String,
    /// Optional identifier of a higher-precedence rule shadowing this rule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadowed_by: Option<String>,
}

/// Summary of trust-gated declarations inside `<workspace>/.rpi/policy.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct RepoPolicySummaryDto {
    /// Number of `allow` rules declared in repository-shared policy.
    #[serde(default)]
    pub allow_rule_count: usize,
    /// Mode, sandbox, or MCP trust relaxations declared in repository-shared policy.
    #[serde(default)]
    pub mode_relaxations: Vec<String>,
}

impl RepoPolicySummaryDto {
    /// Returns `true` when the repository policy contains trust-gated grants or relaxations.
    #[must_use]
    pub fn has_trust_gated_entries(&self) -> bool {
        self.allow_rule_count > 0 || !self.mode_relaxations.is_empty()
    }
}

/// Live runtime `/permissions` introspection view for a session (`GET /v1/sessions/{sessionId}/permissions`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionPermissionsView {
    /// Owning session identity (`ses_*`).
    pub session_id: SessionId,
    /// Active effective permission mode (`read_only`, `auto`, or `full_access`).
    pub mode: PermissionModeDto,
    /// Active OS sandbox mode derived from `mode` (`read-only`, `workspace-write`, or `unrestricted`).
    pub sandbox_mode: String,
    /// Whether OS-level sandboxing is actively enforced by the host runtime for this session.
    #[serde(default)]
    pub sandbox_active: bool,
    /// Human-readable reason when OS sandboxing is configured but unavailable on the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_unavailable_reason: Option<String>,
    /// Whether the server permits switching this session to `full_access`.
    #[serde(default)]
    pub allow_full_access: bool,
    /// Active workspace trust state (`trusted` or `untrusted`).
    pub workspace_trust: String,
    /// Whether an explicit trust decision (trusted or untrusted) is recorded for this workspace.
    #[serde(default)]
    pub workspace_trust_known: bool,
    /// Number of repository-shared rules or relaxations currently ignored because the workspace is untrusted.
    #[serde(default)]
    pub ignored_untrusted_count: usize,
    /// Optional summary of trust-gated declarations found in `<workspace>/.rpi/policy.toml`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_policy_summary: Option<RepoPolicySummaryDto>,
    /// Merged effective rules sorted in exact evaluation precedence order.
    #[serde(default)]
    pub effective_rules: Vec<EffectiveRuleDto>,
    /// Human-readable conflict warnings for shadowed rules.
    #[serde(default)]
    pub shadowed_warnings: Vec<String>,
    /// Active live session-scoped approval grants.
    #[serde(default)]
    pub session_grants: Vec<SessionGrantDto>,
}

/// Requested workspace trust update for `PATCH /v1/sessions/{sessionId}/permissions`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceTrustActionDto {
    /// Persist trust for the session's workspace directory and reload policy.
    Trust,
    /// Persist trust for the workspace's parent directory (when not filesystem root) and reload policy.
    TrustParent,
    /// Persist explicit untrusted state for the session's workspace and reload policy.
    Untrust,
    /// Continue this session as untrusted without writing to the persistent trust store.
    SessionUntrusted,
}

/// Request body for `PATCH /v1/sessions/{sessionId}/permissions`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct UpdateSessionPermissionsRequest {
    /// Optional replacement permission mode (atomically updates linked OS sandbox mode).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<PermissionModeDto>,
    /// Optional workspace trust decision update (`trust`, `trust_parent`, `untrust`, or `session_untrusted`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_trust: Option<WorkspaceTrustActionDto>,
}

/// Response body for `DELETE /v1/sessions/{sessionId}/permissions/grants` and `DELETE /v1/sessions/{sessionId}/permissions/grants/{grantId}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct RevokeGrantResponse {
    /// Owning session identity (`ses_*`).
    pub session_id: SessionId,
    /// Number of live session grants revoked (`0` when grant ID was not present).
    pub revoked_count: usize,
}

/// Paginated line slice returned by `GET /v1/sessions/{sessionId}/artifacts/{artifactId}/lines`.
///
/// `offset` is a 1-based starting line number; `lines` contains raw line strings without
/// pre-formatted line-number prefixes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ArtifactLinesPage {
    /// Artifact identifier (`art_*`).
    pub artifact_id: ArtifactId,
    /// Media type of the text artifact (for example `"text/plain; charset=utf-8"`).
    pub media_type: String,
    /// Total byte length of the full artifact on disk or in memory.
    pub total_bytes: u64,
    /// Total number of lines in the full artifact.
    pub total_lines: usize,
    /// 1-based starting line offset of this page.
    pub offset: usize,
    /// Maximum number of lines requested for this page.
    pub limit: usize,
    /// Whether additional lines exist beyond this page.
    pub has_more: bool,
    /// Raw UTF-8 lines in this page.
    pub lines: Vec<String>,
}

/// Response body for `GET /v1/sessions/resolve?prefix=...`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ResolveSessionPrefixResponse {
    /// Uniquely resolved session identity (`ses_*`).
    pub session_id: SessionId,
}

/// Output format for `GET /v1/sessions/{sessionId}/export`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    /// Human-readable Markdown transcript.
    #[default]
    Markdown,
    /// Machine-readable JSON export.
    Json,
}

/// Exported transcript payload returned by `GET /v1/sessions/{sessionId}/export`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ExportedSession {
    /// Exported session identity (`ses_*`).
    pub session_id: SessionId,
    /// Format of [`Self::content`].
    pub format: ExportFormat,
    /// Rendered export payload.
    pub content: String,
}

/// Request body for `POST /v1/sessions/gc`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct GcOptions {
    /// When `true`, report reclaimable targets without removing any files.
    #[serde(default)]
    pub dry_run: bool,
    /// Remove archived sessions whose `updatedAt` is older than this many days (never removes
    /// unarchived or currently locked sessions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub older_than_days: Option<u32>,
    /// Remove orphaned `.*.tmp` artifact/metadata temporary files in unlocked sessions.
    #[serde(default)]
    pub clean_orphan_tmp: bool,
    /// Remove crash tail backup files under `backups/` older than this many days.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clean_backups_older_than_days: Option<u32>,
}

/// Summary returned by `POST /v1/sessions/gc`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct GcReport {
    /// Whether this run was a dry run.
    pub dry_run: bool,
    /// Archived sessions removed (or eligible for removal during dry run).
    #[serde(default)]
    pub removed_sessions: Vec<SessionId>,
    /// Eligible archived sessions skipped because another owner holds their file lock.
    #[serde(default)]
    pub skipped_locked: Vec<SessionId>,
    /// Number of orphaned temporary files removed (or eligible during dry run).
    pub removed_orphan_tmp_files: usize,
    /// Number of stale tail backup files removed (or eligible during dry run).
    pub removed_backup_files: usize,
    /// Total bytes reclaimed (or reclaimable during dry run).
    pub reclaimed_bytes: u64,
}

/// Target scope for `POST /v1/sessions/repair`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(tag = "scope", rename_all = "snake_case")]
pub enum RepairTarget {
    /// Repair a single persisted session by ID.
    One {
        /// Target session identity (`ses_*`).
        #[serde(rename = "sessionId")]
        session_id: SessionId,
    },
    /// Scan and repair all unlocked persisted sessions in the store.
    All,
}

/// Diagnostics returned by `POST /v1/sessions/repair`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct RepairReport {
    /// Total number of persisted session directories scanned.
    pub scanned: usize,
    /// Sessions whose `meta.json` sidecar was rebuilt or refreshed.
    #[serde(default)]
    pub rebuilt_meta: Vec<SessionId>,
    /// Sessions whose incomplete trailing JSONL bytes were backed up and truncated.
    #[serde(default)]
    pub truncated_tails: Vec<(SessionId, u64)>,
    /// Sessions skipped because an active owner holds their exclusive write lock.
    #[serde(default)]
    pub skipped_locked: Vec<SessionId>,
    /// Sessions whose `events.jsonl` failed structural integrity validation.
    #[serde(default)]
    pub corrupt: Vec<(SessionId, String)>,
}
