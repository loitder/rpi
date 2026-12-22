//! Transport-independent domain models and wire contracts for `rpi`.
//!
//! `rpi-protocol` is the single contract shared by `rpi-session`, `rpi-harness`, `rpi-server`,
//! `rpi-client`, `rpi-cli`, OpenAPI 3.1 schemas, and generated multi-language SDKs. It has zero
//! runtime or HTTP crate dependencies; enable the `openapi` feature to derive `utoipa::ToSchema`
//! for every wire type.
//!
//! # Wire Conventions
//!
//! - Struct fields serialize as `camelCase`; enum tags and variants serialize as `snake_case`.
//! - Entity identifiers carry mandatory entity prefixes (`ses_*`, `run_*`, `itm_*`, `apr_*`, `art_*`)
//!   and are validated on construction, `FromStr`, and `Deserialize`.
//! - 64-bit cursors ([`Sequence`]) serialize strictly as base-10 JSON strings.
//! - Timestamps ([`Timestamp`]) serialize as ISO-8601 UTC strings ending in `Z`.

mod api;
mod approval;
mod content;
mod context;
mod error;
mod event;
mod id;
mod item;
mod node;
mod page;
mod run;
mod session;
mod step;
mod usage;

pub use api::{
    ApprovalStatusFilter, ArchivedFilter, ArtifactLinesPage, CheckoutRequest, CheckoutResponse,
    ClearInputsResponse, CloseSessionRequest, CloseSessionResponse, CompactSessionRequest,
    CompactSessionResponse, CreateSessionRequest, DeleteSessionResponse, EffectiveRuleDto,
    EnqueueInputRequest, EnqueueInputResponse, ExpandSkillRequest, ExpandSkillResponse,
    ExportFormat, ExportedSession, ForkSessionRequest, GcOptions, GcReport, HealthResponse,
    ModelCapabilitiesDto, ModelInfo, ModelOptionsPatch, OpenSessionRequest, OpenSessionResponse,
    PermissionEffectDto, PermissionModeDto, PermissionsConfigDto, PolicyRuleDto, PublicConfig,
    ReadyResponse, ReasoningEffort, RecoverySummary, RepairReport, RepairTarget,
    RepoPolicySummaryDto, ResolveSessionPrefixResponse, RevokeGrantResponse, ServerInfo,
    SessionGrantDto, SessionPermissionsView, SessionScopeFilter, StartRunRequest,
    UpdateSessionPermissionsRequest, UpdateSessionRequest, WorkspaceTrustActionDto,
};
pub use approval::{
    ApprovalDecision, ApprovalKind, ApprovalOutcome, ApprovalReply, ApprovalRequest, ApprovalScope,
    ApprovalStatus, RiskLevelDto, ToolOrigin,
};
pub use content::{ContentPart, Input, InputDelivery};
pub use context::{
    BudgetSource, ContextBreakdownView, ContextBudgetView, ContextNodeStatus, ContextNodeView,
    ContextToolGroupView, ContextToolsView, EnvironmentSource, PruneReason, PruneSessionRequest,
    PruneSessionResponse, RuntimeBlockKind, RuntimeBlockView, SessionContextView,
    StepCacheStatsView, SystemBlockKind, SystemBlockView, ThinkingStatus, ToolOriginKind,
};
pub use error::{
    ApiErrorBody, ApiErrorEnvelope, ErrorCode, ErrorType, ParseErrorCodeError, ParseIdError,
    ParseSequenceError, ParseTimestampError,
};
pub use event::{EventEnvelope, ResyncReason, ServerEvent, ServerEventPayload, SessionCloseReason};
pub use id::{ApprovalId, ArtifactId, ItemId, RunId, Sequence, SessionId, Timestamp};
pub use item::{Item, ItemDelta, ItemStatus, MessagePhase};
pub use node::{
    AssistantBlock, AssistantNode, CompactionNode, DiscoveredInstruction, EnvDelta, HistoryNode,
    ModelOrigin, NodeKind, PREVIEW_MAX_CHARS, SkillRef, StoredPart, ToolResultNode, UserNode,
    WorkingSet, single_line_preview,
};
pub use page::{ListMeta, ListPage, PageQuery, SortOrder};
pub use run::{IncompleteDetails, IncompleteReason, RequiredAction, Run, RunStatus};
pub use session::{
    ContextTrigger, ResourceEntry, Session, SessionKind, SessionModelRef, SessionOrigin,
    SessionResources, SessionStatus, SessionStorage, SessionTreeNode, SessionTreeView, TitleSource,
    ToolDeclaration, TreeNodeKind, WorkspaceIdentity,
};
pub use step::{
    ContextTokenBreakdown, StepContextSummary, StepFinishReason, StepStatus, StepSummary,
};
pub use usage::Usage;
