//! OpenAPI 3.1 contract document generation aggregating all HTTP routes and `rpi-protocol` schemas.

use crate::http::routes::{approvals, events, runs, sessions, system};
use rpi_protocol::{
    ApiErrorBody, ApiErrorEnvelope, ApprovalDecision, ApprovalId, ApprovalKind, ApprovalOutcome,
    ApprovalReply, ApprovalRequest, ApprovalScope, ApprovalStatus, ApprovalStatusFilter,
    ArchivedFilter, CheckoutRequest, CheckoutResponse, ClearInputsResponse, CloseSessionRequest,
    CloseSessionResponse, CompactSessionRequest, CompactSessionResponse, ContentPart,
    CreateSessionRequest, EffectiveRuleDto, EnqueueInputRequest, EnqueueInputResponse, ErrorCode,
    ErrorType, ExpandSkillRequest, ExpandSkillResponse, ForkSessionRequest, HealthResponse,
    IncompleteDetails, IncompleteReason, Input, InputDelivery, Item, ItemDelta, ItemId, ItemStatus,
    ListMeta, ListPage, MessagePhase, ModelCapabilitiesDto, ModelInfo, ModelOptionsPatch,
    OpenSessionRequest, OpenSessionResponse, PermissionEffectDto, PermissionModeDto,
    PermissionRuleDto, PermissionsConfigDto, PersistenceMode, PublicConfig, ReadyResponse,
    ReasoningEffort, RecoverySummary, RepoPolicySummaryDto, RequiredAction, ResourceEntry,
    ResourceMatcherDto, ResyncReason, RevokeGrantResponse, RiskLevelDto, Run, RunId, RunStatus,
    Sequence, ServerEvent, ServerEventPayload, ServerInfo, Session, SessionCloseReason,
    SessionGrantDto, SessionId, SessionModelRef, SessionPermissionsView, SessionResources,
    SessionScopeFilter, SessionStatus, SessionTreeNode, SessionTreeView, SortOrder,
    StartRunRequest, StepFinishReason, StepStatus, StepSummary, Timestamp, ToolDeclaration,
    ToolOrigin, ToolSelectorDto, UpdateSessionPermissionsRequest, UpdateSessionRequest, Usage,
    WorkspaceTrustActionDto,
};
use utoipa::{
    Modify, OpenApi,
    openapi::security::{HttpAuthScheme, HttpBuilder, SecurityScheme},
};

struct BearerSecurityAddon;

impl Modify for BearerSecurityAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let components = openapi.components.get_or_insert_with(Default::default);
        components.add_security_scheme(
            "bearerAuth",
            SecurityScheme::Http(
                HttpBuilder::new()
                    .scheme(HttpAuthScheme::Bearer)
                    .bearer_format("token")
                    .description(Some(
                        "Bearer token required on /v1/* and /openapi.json when server authentication is enabled.",
                    ))
                    .build(),
            ),
        );
    }
}

/// Complete OpenAPI 3.1 specification for `rpi-server`.
#[derive(OpenApi)]
#[openapi(
    info(
        title = "rpi-server API",
        version = env!("CARGO_PKG_VERSION"),
        description = "Unified HTTP REST + SSE control plane for rpi sessions, runs, steps, items, and tool approvals.",
        license(name = "MIT")
    ),
    modifiers(&BearerSecurityAddon),
    tags(
        (name = "system", description = "Liveness, readiness, service info, sanitized config, OpenAPI, and model discovery"),
        (name = "sessions", description = "Session lifecycle management (list, create, inspect, patch, open, close, fork, resources)"),
        (name = "items", description = "Paginated active-path history items, context compaction, and immutable conversation tree"),
        (name = "runs", description = "Run execution, long-polling wait, per-step summaries, mid-run input injection, and cancellation"),
        (name = "approvals", description = "Flat tool permission approval inspection and decision replies"),
        (name = "events", description = "Real-time Server-Sent Events (SSE) streams with Last-Event-ID replay")
    ),
    paths(
        system::healthz,
        system::readyz,
        system::openapi_json,
        system::server_info,
        system::public_config,
        system::list_models,
        sessions::list_sessions,
        sessions::create_session,
        sessions::get_session,
        sessions::update_session,
        sessions::open_session,
        sessions::close_session,
        sessions::fork_session,
        sessions::session_resources,
        sessions::expand_skill,
        sessions::get_session_permissions,
        sessions::update_session_permissions,
        sessions::clear_session_grants,
        sessions::revoke_session_grant,
        sessions::list_items,
        sessions::compact_session,
        sessions::session_tree,
        sessions::checkout_session,
        runs::list_runs,
        runs::start_run,
        runs::get_run,
        runs::wait_run,
        runs::list_steps,
        runs::enqueue_input,
        runs::clear_inputs,
        runs::cancel_run,
        approvals::list_approvals,
        approvals::get_approval,
        approvals::reply_approval,
        events::session_events,
        events::global_events,
    ),
    components(schemas(
        ApiErrorBody,
        ApiErrorEnvelope,
        ApprovalDecision,
        ApprovalId,
        ApprovalKind,
        ApprovalOutcome,
        ApprovalReply,
        ApprovalRequest,
        ApprovalScope,
        ApprovalStatus,
        ApprovalStatusFilter,
        ArchivedFilter,
        CheckoutRequest,
        CheckoutResponse,
        ClearInputsResponse,
        CloseSessionRequest,
        CloseSessionResponse,
        CompactSessionRequest,
        CompactSessionResponse,
        ContentPart,
        CreateSessionRequest,
        EffectiveRuleDto,
        EnqueueInputRequest,
        EnqueueInputResponse,
        ErrorCode,
        ErrorType,
        ExpandSkillRequest,
        ExpandSkillResponse,
        ForkSessionRequest,
        HealthResponse,
        IncompleteDetails,
        IncompleteReason,
        Input,
        InputDelivery,
        Item,
        ItemDelta,
        ItemId,
        ItemStatus,
        ListMeta,
        ListPage<ApprovalRequest>,
        ListPage<Item>,
        ListPage<ModelInfo>,
        ListPage<Run>,
        ListPage<Session>,
        ListPage<StepSummary>,
        MessagePhase,
        ModelCapabilitiesDto,
        ModelInfo,
        ModelOptionsPatch,
        OpenSessionRequest,
        OpenSessionResponse,
        PermissionEffectDto,
        PermissionModeDto,
        PermissionRuleDto,
        PermissionsConfigDto,
        PersistenceMode,
        PublicConfig,
        ReadyResponse,
        ReasoningEffort,
        RecoverySummary,
        RepoPolicySummaryDto,
        RequiredAction,
        ResourceEntry,
        ResourceMatcherDto,
        ResyncReason,
        RevokeGrantResponse,
        RiskLevelDto,
        Run,
        RunId,
        RunStatus,
        Sequence,
        ServerEvent,
        ServerEventPayload,
        ServerInfo,
        Session,
        SessionCloseReason,
        SessionGrantDto,
        SessionId,
        SessionModelRef,
        SessionPermissionsView,
        SessionResources,
        SessionScopeFilter,
        SessionStatus,
        SessionTreeNode,
        SessionTreeView,
        SortOrder,
        StartRunRequest,
        StepFinishReason,
        StepStatus,
        StepSummary,
        Timestamp,
        ToolDeclaration,
        ToolOrigin,
        ToolSelectorDto,
        UpdateSessionPermissionsRequest,
        UpdateSessionRequest,
        Usage,
        WorkspaceTrustActionDto,
    ))
)]
pub struct ApiDoc;

/// Builds the complete OpenAPI 3.1 document for `rpi-server`.
#[must_use]
pub fn openapi_doc() -> utoipa::openapi::OpenApi {
    ApiDoc::openapi()
}
