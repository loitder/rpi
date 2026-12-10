//! Bounded model-only retries never commit failed drafts or replay tool effects.
mod common;
use common::Fixture;
use rpi_agent::{
    AgentHooks, AgentTurnContext, BoxFuture, CancellationToken, HookError, RequestContext,
    RequestUpdate, TurnDecision, TurnOutcome,
};
use rpi_ai::{
    ApiKind, Auth, BlockKind, Client, ContentDelta, Message, Model, ProviderOptions, StopReason,
    StreamErrorKind,
    api::scripted::{ScriptStep, ScriptedAdapter},
    error::GenerationError,
    stream::AdapterEvent,
};
use rpi_harness::{Extension, WorkspaceOptions};
use rpi_protocol::{DisplayEvent, PromptInput, RunOutcome};
use std::sync::Arc;
use tokio::sync::Notify;

fn text(text: &str) -> Vec<ScriptStep> {
    [
        AdapterEvent::BlockStart {
            index: 0,
            kind: BlockKind::Text,
        },
        AdapterEvent::BlockDelta {
            index: 0,
            delta: ContentDelta::Text(text.into()),
        },
        AdapterEvent::BlockEnd {
            index: 0,
            replay: None,
        },
        AdapterEvent::Done {
            reason: StopReason::Stop,
        },
    ]
    .into_iter()
    .map(ScriptStep::Event)
    .collect()
}

fn call(id: &str, name: &str, args: serde_json::Value) -> Vec<ScriptStep> {
    [
        AdapterEvent::BlockStart {
            index: 0,
            kind: BlockKind::ToolCall,
        },
        AdapterEvent::BlockDelta {
            index: 0,
            delta: ContentDelta::ToolCall {
                id: id.into(),
                name: name.into(),
                arguments: args.to_string(),
            },
        },
        AdapterEvent::BlockEnd {
            index: 0,
            replay: None,
        },
        AdapterEvent::Done {
            reason: StopReason::ToolUse,
        },
    ]
    .into_iter()
    .map(ScriptStep::Event)
    .collect()
}

async fn session(
    settings: WorkspaceOptions,
    scripts: Vec<Vec<ScriptStep>>,
) -> (Fixture, ScriptedAdapter) {
    let adapter = ScriptedAdapter::new(ApiKind::OpenAiChat, scripts);
    let mut model = Model::new("offline", "retry", ApiKind::OpenAiChat);
    model.capabilities.tool_calling = true;
    let client = Client::builder()
        .provider(ProviderOptions::new(
            "offline",
            "http://localhost/v1",
            Auth::None,
        ))
        .model(model.clone())
        .adapter(adapter.clone())
        .build()
        .unwrap();
    (
        Fixture::new(client, model, settings).await.unwrap(),
        adapter,
    )
}

fn input() -> PromptInput {
    PromptInput {
        text: "complete the task".into(),
    }
}

fn failure(kind: StreamErrorKind) -> Vec<ScriptStep> {
    vec![ScriptStep::Error(GenerationError::new(kind))]
}

#[tokio::test]
async fn retry_after_a_tool_batch_preserves_exactly_once_side_effects() {
    let root = tempfile::tempdir().unwrap();
    let mut settings = unrestricted_workspace(root.path());
    settings.model_retries = 1;
    let (mut session, adapter) = session(
        settings,
        vec![
            call(
                "append",
                "bash",
                serde_json::json!({"command":"printf x >> executions"}),
            ),
            failure(StreamErrorKind::Http),
            text("finished"),
        ],
    )
    .await;
    let mut events = session.subscribe();
    let result = session
        .prompt(input(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result.outcome, RunOutcome::Completed);
    assert_eq!(result.model_requests, 3);
    assert_eq!(adapter.calls(), 3);
    assert_eq!(
        std::fs::read_to_string(root.path().join("executions")).unwrap(),
        "x"
    );
    assert_eq!(
        adapter.requests()[1].context.messages,
        adapter.requests()[2].context.messages
    );
    assert_eq!(session.history().len(), 4);
    let mut retries = 0;
    while let Ok(event) = events.try_recv() {
        if let DisplayEvent::ModelRetry { retry, .. } = event {
            assert_eq!(retry, 1);
            retries += 1;
        }
    }
    assert_eq!(retries, 1);
}

#[tokio::test]
async fn a_failed_draft_is_discarded_before_retry_without_executing_its_tools() {
    let root = tempfile::tempdir().unwrap();
    let mut settings = unrestricted_workspace(root.path());
    settings.model_retries = 1;
    let mut draft = call(
        "draft",
        "write",
        serde_json::json!({"path":"must-not-exist","content":"bad"}),
    );
    draft.pop();
    draft.push(ScriptStep::Error(GenerationError::new(
        StreamErrorKind::Truncated,
    )));
    let (mut session, adapter) = session(settings, vec![draft, text("safe answer")]).await;
    let result = session
        .prompt(input(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result.text, "safe answer");
    assert_eq!(result.model_requests, 2);
    assert!(!root.path().join("must-not-exist").exists());
    assert_eq!(session.history().len(), 2);
    assert_eq!(
        adapter.requests()[0].context.messages,
        adapter.requests()[1].context.messages
    );
    assert!(!session.history().iter().any(|entry| matches!(
        entry,
        rpi_agent::AgentMessage::Model(Message::ToolResult(_))
    )));
}

#[tokio::test]
async fn retry_limit_and_total_request_budget_both_bound_attempts() {
    for (retries, limit, expected) in [(2, 10, 3), (10, 2, 2), (0, 10, 1)] {
        let root = tempfile::tempdir().unwrap();
        let mut settings = unrestricted_workspace(root.path());
        settings.model_retries = retries;
        settings.max_model_requests = limit;
        let (mut session, adapter) = session(
            settings,
            (0..4).map(|_| failure(StreamErrorKind::Http)).collect(),
        )
        .await;
        assert!(
            session
                .prompt(input(), CancellationToken::new())
                .await
                .is_err()
        );
        assert_eq!(
            adapter.calls(),
            expected,
            "retries={retries}, limit={limit}"
        );
        assert_eq!(session.last_run().unwrap().model_requests, expected);
        assert_eq!(session.last_run().unwrap().outcome, RunOutcome::Failed);
    }
}

#[tokio::test]
async fn authentication_and_invalid_generation_failures_are_never_retried() {
    for (kind, status) in [
        (StreamErrorKind::Http, Some(401)),
        (StreamErrorKind::Http, Some(403)),
        (StreamErrorKind::InvalidJson, None),
        (StreamErrorKind::ResourceLimit, None),
        (StreamErrorKind::Protocol, None),
    ] {
        let root = tempfile::tempdir().unwrap();
        let mut settings = unrestricted_workspace(root.path());
        settings.model_retries = 3;
        let mut error = GenerationError::new(kind);
        error.status = status;
        let (mut session, adapter) = session(
            settings,
            vec![vec![ScriptStep::Error(error)], text("never")],
        )
        .await;
        assert!(
            session
                .prompt(input(), CancellationToken::new())
                .await
                .is_err()
        );
        assert_eq!(adapter.calls(), 1, "kind={kind:?}, status={status:?}");
    }
}

#[derive(Debug)]
struct FailedTurn(Arc<Notify>);
impl AgentHooks for FailedTurn {
    fn finish_turn(
        &self,
        context: AgentTurnContext,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<TurnDecision, HookError>> {
        Box::pin(async move {
            if matches!(context.outcome, TurnOutcome::Failed(_)) {
                self.0.notify_one();
            }
            Ok(TurnDecision::Default)
        })
    }
}

#[tokio::test]
async fn cancellation_during_retry_backoff_ends_without_another_request() {
    let root = tempfile::tempdir().unwrap();
    let mut settings = unrestricted_workspace(root.path());
    settings.model_retries = 5;
    let failed = Arc::new(Notify::new());
    let mut extension = Extension::new("notify failed turn");
    extension.hooks = Some(Arc::new(FailedTurn(failed.clone())));
    settings.extensions.push(extension);
    let (mut session, adapter) = session(
        settings,
        vec![failure(StreamErrorKind::Timeout), text("never")],
    )
    .await;
    let cancellation = CancellationToken::new();
    let run = session.prompt(input(), cancellation.clone());
    let cancel = async {
        failed.notified().await;
        cancellation.cancel();
    };
    let (result, _) = tokio::join!(run, cancel);
    assert_eq!(result.unwrap().outcome, RunOutcome::Cancelled);
    assert_eq!(adapter.calls(), 1);
}

#[derive(Debug)]
struct WaitingHook(Arc<Notify>);

impl AgentHooks for WaitingHook {
    fn prepare_request(
        &self,
        _: RequestContext,
        cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<RequestUpdate, HookError>> {
        Box::pin(async move {
            self.0.notify_one();
            cancellation.cancelled().await;
            Err(HookError::new("request preparation cancelled"))
        })
    }
}

#[tokio::test]
async fn cooperative_cancellation_while_awaiting_a_request_hook_is_a_cancelled_run() {
    let root = tempfile::tempdir().unwrap();
    let mut settings = unrestricted_workspace(root.path());
    let entered = Arc::new(Notify::new());
    let mut extension = Extension::new("waiting hook");
    extension.hooks = Some(Arc::new(WaitingHook(entered.clone())));
    settings.extensions.push(extension);
    let (mut session, adapter) = session(settings, vec![text("never requested")]).await;
    let cancellation = CancellationToken::new();
    let run = session.prompt(input(), cancellation.clone());
    let cancel = async {
        entered.notified().await;
        cancellation.cancel();
    };
    let (result, _) = tokio::join!(run, cancel);
    assert_eq!(result.unwrap().outcome, RunOutcome::Cancelled);
    assert_eq!(adapter.calls(), 0);
    assert_eq!(session.history().len(), 1);
}

fn unrestricted_workspace(cwd: impl Into<std::path::PathBuf>) -> rpi_harness::WorkspaceOptions {
    let mut options = rpi_harness::WorkspaceOptions::new(cwd);
    options.permissions.mode = rpi_harness::ApprovalMode::AutoApprove;
    options
}
