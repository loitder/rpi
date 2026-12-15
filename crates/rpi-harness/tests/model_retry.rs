//! Bounded model-only retries never commit failed drafts or replay tool effects.
mod common;
use common::Fixture;
use rpi_agent::{
    AgentHooks, BoxFuture, CancellationToken, HookError, RequestContext, RequestUpdate,
    StepContext, StepDecision, StepOutcome,
};
use rpi_ai::{
    ApiKind, Auth, BlockKind, Client, ContentDelta, Message, Model, ProviderOptions, StopReason,
    StreamErrorKind,
    api::scripted::{ScriptStep, ScriptedAdapter},
    error::GenerationError,
    stream::AdapterEvent,
};
use rpi_harness::{Extension, WorkspaceOptions};
use rpi_protocol::{Input, RunStatus, ServerEventPayload};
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

fn input() -> Input {
    Input::from("complete the task")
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
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(result.step_count, 2);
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
        if let ServerEventPayload::StepRetrying {
            step_index,
            attempt,
            ..
        } = event
        {
            assert_eq!(step_index, 2);
            assert_eq!(attempt, 1);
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
    assert_eq!(result.output_text.as_deref(), Some("safe answer"));
    assert_eq!(result.step_count, 1);
    assert_eq!(adapter.calls(), 2);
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
async fn retry_limit_bounds_in_step_attempts_without_consuming_max_steps() {
    for (retries, max_steps, expected_calls) in [(2, 1, 3), (0, 10, 1)] {
        let root = tempfile::tempdir().unwrap();
        let mut settings = unrestricted_workspace(root.path());
        settings.model_retries = retries;
        settings.max_steps = max_steps;
        let (mut session, adapter) = session(
            settings,
            (0..5).map(|_| failure(StreamErrorKind::Http)).collect(),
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
            expected_calls,
            "retries={retries}, max_steps={max_steps}"
        );
        assert_eq!(session.last_run().unwrap().step_count, 1);
        assert_eq!(session.last_run().unwrap().status, RunStatus::Failed);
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
struct FailedStep(Arc<Notify>);
impl AgentHooks for FailedStep {
    fn finish_step(
        &self,
        context: StepContext,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<StepDecision, HookError>> {
        Box::pin(async move {
            if matches!(context.outcome, StepOutcome::Failed(_)) {
                self.0.notify_one();
            }
            Ok(StepDecision::Default)
        })
    }
}

#[tokio::test]
async fn cancellation_during_retry_backoff_ends_without_another_request() {
    let root = tempfile::tempdir().unwrap();
    let mut settings = unrestricted_workspace(root.path());
    settings.model_retries = 5;
    let failed = Arc::new(Notify::new());
    let mut extension = Extension::new("notify failed step");
    extension.hooks = Some(Arc::new(FailedStep(failed.clone())));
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
    assert_eq!(result.unwrap().status, RunStatus::Cancelled);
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
    assert_eq!(result.unwrap().status, RunStatus::Cancelled);
    assert_eq!(adapter.calls(), 0);
    assert_eq!(session.history().len(), 1);
}

fn unrestricted_workspace(cwd: impl Into<std::path::PathBuf>) -> rpi_harness::WorkspaceOptions {
    let mut options = rpi_harness::WorkspaceOptions::new(cwd);
    options.permissions.mode = rpi_harness::ApprovalMode::AutoApprove;
    options
}
