use crate::{
    ContextProjection, PromptSnapshot, RuntimeError, SessionError, SessionTree, WorkspaceOptions,
};
use rpi_ai::RequestOptions;
use rpi_protocol::{EntryId, PromptInput, RunId, RunResult};
use std::sync::Arc;
use tokio::sync::oneshot;

#[derive(Debug, Clone, Copy)]
pub(crate) enum InputQueue {
    Steering,
    FollowUp,
}
pub(crate) type Reply<T> = oneshot::Sender<Result<T, RuntimeError>>;
pub(crate) enum Command {
    RespondApproval {
        response: rpi_protocol::ApprovalResponse,
        reply: Reply<()>,
    },
    Submit {
        input: PromptInput,
        reply: Reply<RunId>,
    },
    Wait {
        run_id: RunId,
        reply: Reply<RunResult>,
    },
    Error {
        run_id: RunId,
        reply: Reply<Option<Arc<SessionError>>>,
    },
    Enqueue {
        run_id: RunId,
        input: PromptInput,
        queue: InputQueue,
        reply: Reply<()>,
    },
    Clear {
        run_id: RunId,
        reply: Reply<()>,
    },
    Cancel {
        run_id: RunId,
        reply: Reply<()>,
    },
    Tree {
        reply: Reply<SessionTree>,
    },
    Projection {
        reply: Reply<ContextProjection>,
    },
    Pending {
        reply: Reply<Vec<PromptInput>>,
    },
    Resources {
        reply: Reply<(WorkspaceOptions, PromptSnapshot)>,
    },
    Options {
        options: RequestOptions,
        reply: Reply<()>,
    },
    Navigate {
        entry: Option<EntryId>,
        reply: Reply<()>,
    },
    Compact {
        summary: String,
        retained_from: EntryId,
        reply: Reply<ContextProjection>,
    },
    Close {
        reply: oneshot::Sender<()>,
    },
    #[cfg(test)]
    FailAt {
        sequence: u64,
        reply: Reply<()>,
    },
}
