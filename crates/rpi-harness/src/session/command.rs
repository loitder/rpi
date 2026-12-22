use crate::{ApprovalMode, ItemQuery, SessionError};
use rpi_ai::{Client, Model, RequestOptions};
use rpi_protocol::{
    ApprovalId, ApprovalReply, ApprovalRequest, ApprovalStatusFilter, ExpandSkillResponse, Input,
    InputDelivery, Item, ItemId, ListPage, ModelOptionsPatch, PruneSessionRequest,
    PruneSessionResponse, Run, RunId, Sequence, Session, SessionCloseReason, SessionContextView,
    SessionPermissionsView, SessionResources, SessionTreeView, SortOrder, StepSummary,
    UpdateSessionRequest, node::HistoryNode,
};
use rpi_session::StepQuery;
use std::{sync::Arc, time::Duration};
use tokio::sync::oneshot;

pub(crate) type Reply<T> = oneshot::Sender<Result<T, SessionError>>;

/// Idle-only runtime overrides applied when re-opening an already loaded session.
#[derive(Default)]
pub struct OpenSessionOverrides {
    /// Optional atomic model switch (`Client`, `Model`, and resolved `RequestOptions`).
    pub model_switch: Option<(Client, Model, RequestOptions)>,
    /// Optional partial model generation options patch (used when `model_switch` is `None`).
    pub options: Option<ModelOptionsPatch>,
    /// Optional hot-switched permission mode.
    pub permission_mode: Option<ApprovalMode>,
    /// Optional default `max_steps` limit override.
    pub max_steps: Option<usize>,
    /// Optional approval timeout override.
    pub approval_timeout: Option<Duration>,
}

impl std::fmt::Debug for OpenSessionOverrides {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenSessionOverrides")
            .field("has_model_switch", &self.model_switch.is_some())
            .field("options", &self.options)
            .field("permission_mode", &self.permission_mode)
            .field("max_steps", &self.max_steps)
            .field("approval_timeout", &self.approval_timeout)
            .finish()
    }
}

impl OpenSessionOverrides {
    /// Returns `true` when no override fields are set.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.model_switch.is_none()
            && self.options.is_none()
            && self.permission_mode.is_none()
            && self.max_steps.is_none()
            && self.approval_timeout.is_none()
    }
}

pub(crate) enum Command {
    RespondApproval {
        approval_id: ApprovalId,
        reply_body: ApprovalReply,
        reply: Reply<ApprovalRequest>,
    },
    Approvals {
        status: ApprovalStatusFilter,
        reply: Reply<Vec<ApprovalRequest>>,
    },
    Approval {
        approval_id: ApprovalId,
        reply: Reply<ApprovalRequest>,
    },
    Submit {
        input: Input,
        max_steps: Option<usize>,
        options: Option<RequestOptions>,
        reply: Reply<Run>,
    },
    Wait {
        run_id: RunId,
        reply: Reply<Run>,
    },
    Run {
        run_id: RunId,
        reply: Reply<Run>,
    },
    Runs {
        order: SortOrder,
        cursor: Option<String>,
        limit: Option<usize>,
        reply: Reply<ListPage<Run>>,
    },
    Steps {
        query: StepQuery,
        reply: Reply<ListPage<StepSummary>>,
    },
    Items {
        query: ItemQuery,
        reply: Reply<ListPage<Item>>,
    },
    Error {
        run_id: RunId,
        reply: Reply<Option<Arc<SessionError>>>,
    },
    Enqueue {
        run_id: RunId,
        input: Input,
        delivery: InputDelivery,
        reply: Reply<Sequence>,
    },
    Clear {
        run_id: RunId,
        reply: Reply<()>,
    },
    Cancel {
        run_id: RunId,
        reply: Reply<Run>,
    },
    Tree {
        reply: Reply<SessionTreeView>,
    },
    Node {
        node_id: ItemId,
        reply: Reply<HistoryNode>,
    },
    Context {
        reply: Reply<SessionContextView>,
    },
    Pending {
        reply: Reply<Vec<Input>>,
    },
    Resources {
        reply: Reply<SessionResources>,
    },
    ExpandSkill {
        name: String,
        arguments: Option<String>,
        reply: Reply<ExpandSkillResponse>,
    },
    Options {
        options: RequestOptions,
        reply: Reply<()>,
    },
    SetPermissionMode {
        mode: ApprovalMode,
        reply: Reply<ApprovalMode>,
    },
    SetWorkspaceTrust {
        trust: rpi_policy::WorkspaceTrust,
        known: bool,
        policy_snapshot: rpi_policy::PolicySnapshot,
        repo_policy_summary: Option<rpi_protocol::RepoPolicySummary>,
        reply: Reply<()>,
    },
    PermissionsView {
        reply: Reply<SessionPermissionsView>,
    },
    RevokeGrant {
        grant_id: String,
        reply: Reply<bool>,
    },
    ClearGrants {
        reply: Reply<usize>,
    },
    UpdateMetadata {
        patch: UpdateSessionRequest,
        model_switch: Option<(Client, Model, RequestOptions)>,
        reply: Reply<Session>,
    },
    ApplyOpenOverrides {
        overrides: OpenSessionOverrides,
        reply: Reply<Session>,
    },
    Checkout {
        item_id: Option<ItemId>,
        reply: Reply<(Option<ItemId>, Sequence)>,
    },
    Prune {
        request: PruneSessionRequest,
        reply: Reply<PruneSessionResponse>,
    },
    Compact {
        instructions: Option<String>,
        summary: Option<String>,
        retained_from_item_id: Option<ItemId>,
        reply: Reply<(Item, Sequence)>,
    },
    Close {
        force: bool,
        reason: SessionCloseReason,
        reply: Reply<()>,
    },
    #[cfg(test)]
    FailAt {
        sequence: u64,
        reply: Reply<()>,
    },
}
