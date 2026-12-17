use crate::{ApprovalMode, ContextProjection, ItemQuery, PromptSnapshot, SessionError};
use rpi_ai::{Client, Model, RequestOptions};
use rpi_protocol::{
    ApprovalId, ApprovalReply, ApprovalRequest, ApprovalStatusFilter, ExpandSkillResponse, Input,
    InputDelivery, Item, ItemId, ListPage, Run, RunId, Sequence, Session, SessionCloseReason,
    SessionPermissionsView, SessionResources, SessionTreeView, SortOrder, StepSummary,
    UpdateSessionRequest,
};
use std::sync::Arc;
use tokio::sync::oneshot;

pub(crate) type Reply<T> = oneshot::Sender<Result<T, SessionError>>;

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
        run_id: RunId,
        cursor: Option<String>,
        limit: Option<usize>,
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
        include_items: bool,
        reply: Reply<SessionTreeView>,
    },
    Projection {
        reply: Reply<ContextProjection>,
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
    PromptSnapshot {
        reply: Reply<PromptSnapshot>,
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
        repo_policy_summary: Option<rpi_protocol::RepoPolicySummaryDto>,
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
    Checkout {
        item_id: Option<ItemId>,
        reply: Reply<(Option<ItemId>, Sequence)>,
    },
    Compact {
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
