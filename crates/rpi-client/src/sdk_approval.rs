//! Programmatic SDK `canUseTool` approval bridge over [`Client`] (`LocalClient` and `HttpClient`).
//!
//! Allows Headless, CI, and embedded Rust SDK callers to subscribe to a session's real-time
//! event stream, inspect every pending [`ApprovalRequest`], and automatically submit an
//! [`ApprovalReply`] (including `Deny` with steering feedback) without interactive terminal UI.

use crate::{BoxFuture, Client, ClientError, ListApprovalsQuery};
use futures::StreamExt;
use rpi_protocol::{
    ApprovalDecision, ApprovalId, ApprovalReply, ApprovalRequest, ApprovalStatus, ErrorCode, Run,
    RunId, ServerEventPayload, SessionId,
};
use std::{collections::HashSet, fmt, future::Future, sync::Arc};

/// Programmatic approval callback invoked for every pending [`ApprovalRequest`] observed by
/// [`drive_approvals_with_callback`] or [`drive_run_approvals_with_callback`].
pub trait SdkApprovalHandler: Send + Sync {
    /// Evaluates `request` and returns the [`ApprovalReply`] to submit via [`Client::reply_approval`].
    fn can_use_tool<'a>(&'a self, request: &'a ApprovalRequest) -> BoxFuture<'a, ApprovalReply>;
}

impl<T: SdkApprovalHandler + ?Sized> SdkApprovalHandler for Arc<T> {
    fn can_use_tool<'a>(&'a self, request: &'a ApprovalRequest) -> BoxFuture<'a, ApprovalReply> {
        (**self).can_use_tool(request)
    }
}

/// Async closure adapter implementing [`SdkApprovalHandler`].
pub struct FnSdkApprovalHandler<F>(F);

impl<F> fmt::Debug for FnSdkApprovalHandler<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FnSdkApprovalHandler")
            .finish_non_exhaustive()
    }
}

impl<F, Fut> FnSdkApprovalHandler<F>
where
    F: Fn(ApprovalRequest) -> Fut + Send + Sync,
    Fut: Future<Output = ApprovalReply> + Send + 'static,
{
    /// Wraps an async closure as an [`SdkApprovalHandler`].
    #[must_use]
    pub const fn new(callback: F) -> Self {
        Self(callback)
    }
}

impl<F, Fut> SdkApprovalHandler for FnSdkApprovalHandler<F>
where
    F: Fn(ApprovalRequest) -> Fut + Send + Sync,
    Fut: Future<Output = ApprovalReply> + Send + 'static,
{
    fn can_use_tool<'a>(&'a self, request: &'a ApprovalRequest) -> BoxFuture<'a, ApprovalReply> {
        let req = request.clone();
        Box::pin((self.0)(req))
    }
}

/// Counters summarizing decisions submitted by an SDK approval driver loop.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApprovalDriverSummary {
    /// Total number of pending approval requests replied to.
    pub handled: usize,
    /// Number of approvals granted (`AllowOnce`, `AllowSession`, `AllowAlways`).
    pub allowed: usize,
    /// Number of approvals rejected or cancelled (`Deny`, `DenyAlways`, `CancelRun`).
    pub denied: usize,
}

impl ApprovalDriverSummary {
    fn record(&mut self, decision: ApprovalDecision) {
        self.handled += 1;
        match decision {
            ApprovalDecision::AllowOnce
            | ApprovalDecision::AllowSession
            | ApprovalDecision::AllowAlways => self.allowed += 1,
            ApprovalDecision::Deny | ApprovalDecision::DenyAlways | ApprovalDecision::CancelRun => {
                self.denied += 1
            }
        }
    }
}

/// Replies to all currently pending [`ApprovalRequest`]s for `session_id` using `callback`.
///
/// # Errors
/// Returns [`ClientError`] if listing pending approvals or submitting a reply fails.
pub async fn handle_pending_approvals<H: SdkApprovalHandler + ?Sized>(
    client: &Client,
    session_id: &SessionId,
    callback: &H,
) -> Result<ApprovalDriverSummary, ClientError> {
    let mut seen = HashSet::new();
    let mut summary = ApprovalDriverSummary::default();
    drain_pending_approvals(client, session_id, None, callback, &mut seen, &mut summary).await?;
    Ok(summary)
}

/// Subscribes to `session_id`'s event stream and drives every [`ApprovalRequest`] through
/// `callback` until the session closes or the event stream terminates.
///
/// Works identically over both [`crate::LocalClient`] and [`crate::HttpClient`].
///
/// # Errors
/// Returns [`ClientError`] if subscribing, listing pending approvals, reading events, or
/// submitting an approval reply fails.
pub async fn drive_approvals_with_callback<H: SdkApprovalHandler + ?Sized>(
    client: &Client,
    session_id: &SessionId,
    callback: &H,
) -> Result<ApprovalDriverSummary, ClientError> {
    let mut stream = client.subscribe_session(session_id, None).await?;
    let mut seen = HashSet::new();
    let mut summary = ApprovalDriverSummary::default();

    // Catch any approvals created immediately prior to subscribing.
    drain_pending_approvals(client, session_id, None, callback, &mut seen, &mut summary).await?;

    while let Some(frame) = stream.next().await {
        let event = frame?;
        match event.payload {
            ServerEventPayload::StreamConnected {
                pending_approvals, ..
            } => {
                for req in pending_approvals {
                    handle_one_request(client, &req, callback, &mut seen, &mut summary).await?;
                }
            }
            ServerEventPayload::ApprovalRequested { approval } => {
                handle_one_request(client, &approval, callback, &mut seen, &mut summary).await?;
            }
            ServerEventPayload::StreamResyncRequired { .. } => {
                drain_pending_approvals(
                    client,
                    session_id,
                    None,
                    callback,
                    &mut seen,
                    &mut summary,
                )
                .await?;
            }
            ServerEventPayload::SessionClosed { .. } => break,
            _ => {}
        }
    }

    Ok(summary)
}

/// Subscribes to `session_id`, answers every [`ApprovalRequest`] belonging to `run_id` via
/// `callback`, and returns the settled terminal [`Run`] along with [`ApprovalDriverSummary`].
///
/// # Errors
/// Returns [`ClientError`] if subscribing, querying run state, reading events, or replying to an
/// approval fails.
pub async fn drive_run_approvals_with_callback<H: SdkApprovalHandler + ?Sized>(
    client: &Client,
    session_id: &SessionId,
    run_id: &RunId,
    callback: &H,
) -> Result<(Run, ApprovalDriverSummary), ClientError> {
    let mut stream = client.subscribe_session(session_id, None).await?;
    let mut seen = HashSet::new();
    let mut summary = ApprovalDriverSummary::default();

    // Handle any already-pending approvals for this run before checking run status.
    drain_pending_approvals(
        client,
        session_id,
        Some(run_id),
        callback,
        &mut seen,
        &mut summary,
    )
    .await?;

    let initial_run = client.get_run(session_id, run_id).await?;
    if initial_run.status.is_terminal() {
        return Ok((initial_run, summary));
    }

    while let Some(frame) = stream.next().await {
        let event = frame?;
        match event.payload {
            ServerEventPayload::StreamConnected {
                pending_approvals, ..
            } => {
                for req in pending_approvals {
                    if &req.run_id == run_id {
                        handle_one_request(client, &req, callback, &mut seen, &mut summary).await?;
                    }
                }
            }
            ServerEventPayload::ApprovalRequested { approval } => {
                if &approval.run_id == run_id {
                    handle_one_request(client, &approval, callback, &mut seen, &mut summary)
                        .await?;
                }
            }
            ServerEventPayload::StreamResyncRequired { .. } => {
                drain_pending_approvals(
                    client,
                    session_id,
                    Some(run_id),
                    callback,
                    &mut seen,
                    &mut summary,
                )
                .await?;
                let run = client.get_run(session_id, run_id).await?;
                if run.status.is_terminal() {
                    return Ok((run, summary));
                }
            }
            ServerEventPayload::RunCompleted { run } if &run.id == run_id => {
                return Ok((*run, summary));
            }
            ServerEventPayload::SessionClosed { .. } => break,
            _ => {}
        }
    }

    let final_run = client.get_run(session_id, run_id).await?;
    Ok((final_run, summary))
}

async fn drain_pending_approvals<H: SdkApprovalHandler + ?Sized>(
    client: &Client,
    session_id: &SessionId,
    run_filter: Option<&RunId>,
    callback: &H,
    seen: &mut HashSet<ApprovalId>,
    summary: &mut ApprovalDriverSummary,
) -> Result<(), ClientError> {
    let page = client
        .list_approvals(ListApprovalsQuery::new().with_session_id(session_id.clone()))
        .await?;
    for req in page.data {
        if run_filter.is_some_and(|expected| &req.run_id != expected) {
            continue;
        }
        handle_one_request(client, &req, callback, seen, summary).await?;
    }
    Ok(())
}

async fn handle_one_request<H: SdkApprovalHandler + ?Sized>(
    client: &Client,
    request: &ApprovalRequest,
    callback: &H,
    seen: &mut HashSet<ApprovalId>,
    summary: &mut ApprovalDriverSummary,
) -> Result<(), ClientError> {
    if request.status != ApprovalStatus::Pending || !seen.insert(request.id.clone()) {
        return Ok(());
    }
    let reply = callback.can_use_tool(request).await;
    let decision = reply.decision;
    match client.reply_approval(&request.id, reply).await {
        Ok(_) => {
            summary.record(decision);
            Ok(())
        }
        Err(err)
            if matches!(
                err.known_code(),
                Some(ErrorCode::ApprovalConflict | ErrorCode::ApprovalNotFound)
            ) =>
        {
            // Another actor or JIT re-evaluation already settled this approval.
            Ok(())
        }
        Err(err) => Err(err),
    }
}
