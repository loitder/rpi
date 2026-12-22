//! Transport-independent domain models and wire contracts for `rpi`.
//!
//! `rpi-protocol` is the single contract shared by `rpi-session`, `rpi-harness`, `rpi-server`,
//! `rpi-client`, `rpi-cli`, OpenAPI 3.1 schemas, and generated multi-language SDKs. It has zero
//! runtime or HTTP crate dependencies; enable the `openapi` feature to derive `utoipa::ToSchema`
//! for every wire type.
//!
//! # Module Layers
//!
//! - **Primitives**: [`id`], [`error`], [`page`], [`content`], [`tool`], [`usage`].
//! - **Control-plane domain & operations**: [`system`], [`permission`], [`session`], [`run`],
//!   [`step`], [`item`], [`approval`], [`context`], [`event`].
//! - **Storage tree source of truth**: [`node`] (intentionally kept under `rpi_protocol::node::*`
//!   so persistence-tree internals do not clutter the control-plane crate root).
//!
//! # Wire Conventions
//!
//! - Struct fields serialize as `camelCase`; enum tags and variants serialize as `snake_case`
//!   (except [`SandboxMode`], which uses `kebab-case` to match OS sandbox CLI/config values).
//! - Entity identifiers carry mandatory entity prefixes (`ses_*`, `run_*`, `itm_*`, `apr_*`, `art_*`)
//!   and are validated on construction, `FromStr`, and `Deserialize`.
//! - 64-bit cursors ([`Sequence`]) serialize strictly as base-10 JSON strings.
//! - Timestamps ([`Timestamp`]) serialize as ISO-8601 UTC strings ending in `Z`.

pub mod approval;
pub mod content;
pub mod context;
pub mod error;
pub mod event;
pub mod id;
pub mod item;
pub mod node;
pub mod page;
pub mod permission;
pub mod run;
pub mod session;
pub mod step;
pub mod system;
pub mod tool;
pub mod usage;

pub use approval::{
    ApprovalDecision, ApprovalKind, ApprovalReply, ApprovalRequest, ApprovalScope, ApprovalStatus,
    ApprovalStatusFilter, RiskLevel,
};
pub use content::{ContentPart, Input, InputDelivery};
pub use context::{
    BudgetSource, CompactSessionRequest, CompactSessionResponse, ContextBreakdown,
    ContextBreakdownSummary, ContextBudgetView, ContextNodeStatus, ContextNodeView,
    ContextToolGroupView, ContextToolsView, ContextTrigger, EnvironmentSource, PruneReason,
    PruneSessionRequest, PruneSessionResponse, RuntimeBlockKind, RuntimeBlockView,
    SessionContextView, StepCacheStatsView, SystemBlockKind, SystemBlockView, ThinkingStatus,
    ToolGroupKey,
};
pub use error::{
    ApiErrorBody, ApiErrorEnvelope, ErrorCode, ErrorType, ParseErrorCodeError, ParseIdError,
    ParseSequenceError, ParseTimestampError,
};
pub use event::{ResyncReason, ServerEvent, ServerEventPayload, SessionCloseReason};
pub use id::{ApprovalId, ArtifactId, ItemId, RunId, Sequence, SessionId, Timestamp};
pub use item::{Item, ItemDelta, ItemStatus, MessagePhase};
pub use page::{ListMeta, ListPage, SortOrder};
pub use permission::{
    EffectiveRule, PermissionEffect, PermissionMode, PermissionsConfig, PolicyRule, PolicyTier,
    RepoPolicySummary, RevokeGrantResponse, SandboxMode, SessionGrant, SessionPermissionsView,
    UpdateSessionPermissionsRequest, WorkspaceTrust, WorkspaceTrustAction,
};
pub use run::{
    ClearInputsResponse, EnqueueInputRequest, EnqueueInputResponse, IncompleteReason,
    RequiredAction, Run, RunStatus, StartRunRequest,
};
pub use session::{
    ArchivedFilter, ArtifactLinesPage, CheckoutRequest, CheckoutResponse, CloseSessionRequest,
    CloseSessionResponse, CorruptSessionRecord, CreateSessionRequest, DeleteSessionResponse,
    ExpandSkillRequest, ExpandSkillResponse, ExportFormat, ExportedSession, ForkSessionRequest,
    GcOptions, GcReport, OpenSessionRequest, OpenSessionResponse, RecoverySummary, RepairReport,
    RepairTarget, ResolveSessionPrefixResponse, Session, SessionKind, SessionOrigin,
    SessionResources, SessionScopeFilter, SessionStatus, SessionStorage, SessionTreeNode,
    SessionTreeView, SkillRef, TitleSource, TruncatedTailRecord, UpdateSessionRequest,
    WorkspaceIdentity,
};
pub use step::{StepContextSummary, StepFinishReason, StepStatus, StepSummary};
pub use system::{
    HealthResponse, ModelCapabilities, ModelInfo, ModelOptionsPatch, ModelRef, PublicConfig,
    ReadyResponse, ReasoningEffort, ServerInfo,
};
pub use tool::{ToolDeclaration, ToolOrigin};
pub use usage::Usage;
