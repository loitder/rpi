//! Input correlation survives queue priority, races, discarded queues and hooks.
mod common;
use common::Fixture;
use rpi_agent::{
    AgentHooks, AgentMessage, BoxFuture, CancellationToken, HookError, NextStepUpdate,
    RequestContext, RequestUpdate, StepContext, StepDecision,
};
use rpi_ai::{
    ApiKind, Auth, BlockKind, Client, ContentDelta, Message, Model, ProviderOptions, StopReason,
    UserContent, UserMessage,
    api::scripted::{ScriptStep, ScriptedAdapter},
    stream::AdapterEvent,
};
use rpi_harness::Extension;
use rpi_protocol::{Input, RunStatus};
use serde_json::Value;
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::Notify;

fn input(text: &str) -> Input {
    Input::from(text)
}

fn user(text: &str) -> AgentMessage {
    Message::User(UserMessage {
        content: vec![UserContent::Text(text.into())],
    })
    .into()
}

fn text() -> Vec<ScriptStep> {
    vec![
        AdapterEvent::BlockStart {
            index: 0,
            kind: BlockKind::Text,
        },
        AdapterEvent::BlockDelta {
            index: 0,
            delta: ContentDelta::Text("done".into()),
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

fn blocked() -> Vec<ScriptStep> {
    vec![ScriptStep::Barrier(Arc::new(Notify::new()))]
}

fn assert_plain(messages: &[AgentMessage]) {
    assert!(
        messages.iter().all(
            |message| !matches!(message, AgentMessage::Custom { kind, .. } if kind == "rpi.input")
        ),
        "internal input transport leaked: {messages:?}"
    );
}

#[derive(Debug, Default)]
struct Boundary {
    entered: Notify,
    release: Notify,
    pause_once: AtomicBool,
    inject: bool,
}

impl AgentHooks for Boundary {
    fn prepare_request(
        &self,
        context: RequestContext,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<RequestUpdate, HookError>> {
        assert_plain(context.context.messages());
        Box::pin(async { Ok(RequestUpdate::default()) })
    }

    fn finish_step(
        &self,
        context: StepContext,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<StepDecision, HookError>> {
        assert_plain(context.context.messages());
        assert_plain(&context.new_messages);
        if let rpi_agent::StepOutcome::Failed(error) = &context.outcome {
            assert_plain(error.new_messages());
        }
        let decision = if self.inject {
            StepDecision::Continue
        } else {
            StepDecision::Default
        };
        Box::pin(async move { Ok(decision) })
    }

    fn prepare_next_step(
        &self,
        context: StepContext,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<NextStepUpdate, HookError>> {
        assert_plain(context.context.messages());
        assert_plain(&context.new_messages);
        Box::pin(async move {
            if !self.pause_once.swap(true, Ordering::SeqCst) {
                self.entered.notify_one();
                self.release.notified().await;
            }
            Ok(NextStepUpdate {
                messages: if self.inject {
                    vec![user("same")]
                } else {
                    vec![]
                },
                ..Default::default()
            })
        })
    }
}

async fn session(
    root: &Path,
    scripts: Vec<Vec<ScriptStep>>,
    hook: Option<Arc<Boundary>>,
) -> (Fixture, ScriptedAdapter) {
    let adapter = ScriptedAdapter::new(ApiKind::OpenAiChat, scripts);
    let mut model = Model::new("offline", "test", ApiKind::OpenAiChat);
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
    let mut settings = unrestricted_workspace(root);
    if let Some(hook) = hook {
        let mut extension = Extension::new("boundary");
        extension.hooks = Some(hook);
        settings.extensions.push(extension);
    }
    (
        Fixture::create(client, model, settings, root.join("ses_identity.jsonl"))
            .await
            .unwrap(),
        adapter,
    )
}

fn records(root: &Path) -> Vec<Value> {
    std::fs::read_to_string(root.join("ses_identity").join("events.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn record_seq(record: &Value) -> String {
    record["recordSeq"].as_str().unwrap().to_owned()
}

fn materialized(records: &[Value]) -> Vec<Option<String>> {
    records
        .iter()
        .filter(|record| record["type"] == "history_node" && record["node"]["kind"] == "user")
        .map(|record| record["node"]["inputId"].as_str().map(ToOwned::to_owned))
        .collect()
}

fn queued(records: &[Value], steering: bool) -> Vec<String> {
    let delivery = if steering { "steer" } else { "follow_up" };
    records
        .iter()
        .filter(|record| record["type"] == "input_queued" && record["delivery"] == delivery)
        .map(|record| record["inputId"].as_str().unwrap().to_owned())
        .collect()
}

async fn wait_calls(adapter: &ScriptedAdapter, count: usize) {
    while adapter.calls() < count {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn same_text_steering_keeps_its_identity_ahead_of_earlier_followup() {
    let root = tempfile::tempdir().unwrap();
    let hook = Arc::new(Boundary {
        pause_once: AtomicBool::new(true),
        ..Default::default()
    });
    let initial = Arc::new(Notify::new());
    let mut first = text();
    first.insert(0, ScriptStep::Barrier(initial.clone()));
    let (mut session, adapter) = session(root.path(), vec![first, blocked()], Some(hook)).await;
    let run_id = session.accept(input("same")).await.unwrap();
    let control = session.control_handle();
    wait_calls(&adapter, 1).await;
    control.follow_up(&run_id, input("same")).await.unwrap();
    control.steer(&run_id, input("same")).await.unwrap();
    initial.notify_one();
    let token = CancellationToken::new();
    let cancel = async {
        wait_calls(&adapter, 2).await;
        token.cancel();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(session.run_accepted(run_id, token.clone()), cancel)
    })
    .await
    .unwrap();
    assert_eq!(result.unwrap().status, RunStatus::Cancelled);
    let log = records(root.path());
    let accepted = record_seq(
        log.iter()
            .find(|record| record["type"] == "run_accepted")
            .unwrap(),
    );
    assert_eq!(
        materialized(&log),
        [Some(accepted), Some(queued(&log, true)[0].clone())]
    );
    assert_eq!(session.pending_inputs(), [input("same")]);
    assert_plain(session.history());
    assert_plain(&session.projection().messages);
    assert_eq!(adapter.requests()[1].context.messages.len(), 3);
}

#[tokio::test]
async fn followup_already_taken_before_late_steering_keeps_fifo_identity() {
    let root = tempfile::tempdir().unwrap();
    let hook = Arc::new(Boundary::default());
    let initial = Arc::new(Notify::new());
    let mut first = text();
    first.insert(0, ScriptStep::Barrier(initial.clone()));
    let (mut session, adapter) =
        session(root.path(), vec![first, blocked()], Some(hook.clone())).await;
    let run_id = session.accept(input("initial")).await.unwrap();
    let control = session.control_handle();
    wait_calls(&adapter, 1).await;
    control.follow_up(&run_id, input("same")).await.unwrap();
    initial.notify_one();
    let token = CancellationToken::new();
    let steer = async {
        hook.entered.notified().await;
        control.steer(&run_id, input("same")).await.unwrap();
        hook.release.notify_one();
        wait_calls(&adapter, 2).await;
        token.cancel();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(session.run_accepted(run_id.clone(), token.clone()), steer)
    })
    .await
    .unwrap();
    assert_eq!(result.unwrap().status, RunStatus::Cancelled);
    let log = records(root.path());
    let ids = materialized(&log);
    assert_eq!(
        &ids[1..],
        [
            Some(queued(&log, false)[0].clone()),
            Some(queued(&log, true)[0].clone())
        ]
    );
    assert!(session.pending_inputs().is_empty());
    assert_plain(session.history());
}

#[tokio::test]
async fn clearing_queued_same_text_does_not_steal_its_replacement_identity() {
    let root = tempfile::tempdir().unwrap();
    let initial = Arc::new(Notify::new());
    let mut first = text();
    first.insert(0, ScriptStep::Barrier(initial.clone()));
    let (mut session, adapter) = session(root.path(), vec![first, blocked()], None).await;
    let run_id = session.accept(input("initial")).await.unwrap();
    let control = session.control_handle();
    wait_calls(&adapter, 1).await;
    control.follow_up(&run_id, input("same")).await.unwrap();
    control.clear_inputs(&run_id).await.unwrap();
    control.follow_up(&run_id, input("same")).await.unwrap();
    initial.notify_one();
    let token = CancellationToken::new();
    let cancel = async {
        wait_calls(&adapter, 2).await;
        token.cancel();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(session.run_accepted(run_id, token.clone()), cancel)
    })
    .await
    .unwrap();
    assert_eq!(result.unwrap().status, RunStatus::Cancelled);
    let log = records(root.path());
    assert_eq!(materialized(&log)[1], Some(queued(&log, false)[1].clone()));
    assert!(!materialized(&log).contains(&Some(queued(&log, false)[0].clone())));
    assert_eq!(session.pending_inputs().len(), 1);
    assert_plain(session.history());
}

#[tokio::test]
async fn hook_user_with_identical_text_never_materializes_a_queued_input() {
    let root = tempfile::tempdir().unwrap();
    let hook = Arc::new(Boundary {
        inject: true,
        ..Default::default()
    });
    let (mut session, adapter) =
        session(root.path(), vec![text(), blocked()], Some(hook.clone())).await;
    let run_id = session.accept(input("initial")).await.unwrap();
    let control = session.control_handle();
    let token = CancellationToken::new();
    let enqueue = async {
        hook.entered.notified().await;
        control.follow_up(&run_id, input("same")).await.unwrap();
        hook.release.notify_one();
        wait_calls(&adapter, 2).await;
        token.cancel();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(session.run_accepted(run_id.clone(), token.clone()), enqueue)
    })
    .await
    .unwrap();
    assert_eq!(result.unwrap().status, RunStatus::Cancelled);
    let log = records(root.path());
    assert_eq!(materialized(&log)[1], None);
    assert_eq!(session.pending_inputs(), [input("same")]);
    assert_plain(session.history());
}

#[tokio::test]
async fn generation_errors_and_failure_hooks_expose_plain_history() {
    let root = tempfile::tempdir().unwrap();
    let hook = Arc::new(Boundary::default());
    let scripts = vec![vec![ScriptStep::Error(
        rpi_ai::error::GenerationError::new(rpi_ai::StreamErrorKind::Truncated),
    )]];
    let (mut session, _) = session(root.path(), scripts, Some(hook)).await;
    let error = session
        .prompt(input("same"), CancellationToken::new())
        .await
        .unwrap_err();
    let rpi_harness::SessionError::Run { source, .. } = error.as_ref() else {
        panic!("expected failed generation");
    };
    assert_plain(source.new_messages());
    assert!(matches!(
        source.new_messages()[0],
        AgentMessage::Model(Message::User(_))
    ));
    assert_plain(session.history());
    assert!(session.pending_inputs().is_empty());
}

fn unrestricted_workspace(cwd: impl Into<std::path::PathBuf>) -> rpi_harness::WorkspaceOptions {
    let mut options = rpi_harness::WorkspaceOptions::new(cwd);
    options.permissions.mode = rpi_harness::ApprovalMode::FullAccess;
    options
}
