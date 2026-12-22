//! Runtime ownership, live controls, observer isolation, and shutdown contracts.
use rpi_ai::{
    ApiKind, Auth, BlockKind, Client, ContentDelta, Message, Model, ProviderOptions,
    RequestOptions, StopReason,
    api::scripted::{ScriptStep, ScriptedAdapter},
    stream::AdapterEvent,
};
use rpi_harness::{
    Runtime, SessionError, SessionHandle, SessionOptions, SessionPersistence, SessionStatus,
    WorkspaceOptions,
};
use rpi_protocol::{Input, Item, ItemStatus, RunId, RunStatus, Sequence};
use std::{path::Path, sync::Arc, time::Duration};
use tokio::sync::Notify;

fn input(text: &str) -> Input {
    Input::from(text)
}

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

fn gated(text_value: &str, release: Arc<Notify>) -> Vec<ScriptStep> {
    let mut response = text(text_value);
    response.insert(0, ScriptStep::Barrier(release));
    response
}

async fn add(
    runtime: &Runtime,
    cwd: &Path,
    scripts: Vec<Vec<ScriptStep>>,
) -> (SessionHandle, ScriptedAdapter) {
    let (client, model, adapter) = client(scripts);
    (
        runtime
            .create_session(SessionOptions {
                workspace: unrestricted_workspace(cwd),
                ..SessionOptions::new(client, model)
            })
            .await
            .unwrap(),
        adapter,
    )
}

fn client(scripts: Vec<Vec<ScriptStep>>) -> (Client, Model, ScriptedAdapter) {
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
    (client, model, adapter)
}

async fn requests(adapter: &ScriptedAdapter, count: usize) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while adapter.calls() < count {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("runner must start the model request without waiting for its client");
}

#[tokio::test]
async fn session_options_apply_workspace_and_initial_request_overrides() {
    for requested_tokens in [None, Some(Some(37)), Some(None)] {
        let root = tempfile::tempdir().unwrap();
        let runtime = Runtime::new();
        let (client, mut model, adapter) = client(vec![text("configured")]);
        model.max_output_tokens = Some(128);
        let mut options = SessionOptions {
            workspace: WorkspaceOptions {
                cwd: root.path().into(),
                builtin_tools: Vec::new(),
                max_steps: 1,
                ..Default::default()
            },
            ..SessionOptions::new(client, model)
        };
        if let Some(max_tokens) = requested_tokens {
            options.request_options = RequestOptions {
                max_tokens,
                ..Default::default()
            };
        }
        let session = runtime.create_session(options).await.unwrap();
        assert_eq!(
            session.snapshot().session.cwd,
            root.path().canonicalize().unwrap().display().to_string()
        );
        let run = session
            .submit(input("use configured options"))
            .await
            .unwrap();
        assert_eq!(
            session.wait(&run.id).await.unwrap().status,
            RunStatus::Completed
        );
        let requests = adapter.requests();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].context.tools.is_empty());
        assert_eq!(
            requests[0].options.max_tokens,
            requested_tokens.unwrap_or(Some(128))
        );
        runtime.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn independent_sessions_have_live_snapshots_and_cancel_without_blocking_each_other() {
    let left = tempfile::tempdir().unwrap();
    let right = tempfile::tempdir().unwrap();
    let runtime = Runtime::new();
    let right_release = Arc::new(Notify::new());
    let (a, aa) = add(
        &runtime,
        left.path(),
        vec![gated("a", Arc::new(Notify::new()))],
    )
    .await;
    let (b, ba) = add(
        &runtime,
        right.path(),
        vec![gated("b", right_release.clone())],
    )
    .await;
    let ar = a.submit(input("left task")).await.unwrap();
    let br = b.submit(input("right task")).await.unwrap();
    requests(&aa, 1).await;
    requests(&ba, 1).await;
    assert_eq!(a.snapshot().session.status, SessionStatus::Busy);
    assert_eq!(b.snapshot().session.status, SessionStatus::Busy);
    assert_eq!(
        a.snapshot().session.cwd,
        left.path().canonicalize().unwrap().display().to_string()
    );
    assert_eq!(
        b.snapshot().session.cwd,
        right.path().canonicalize().unwrap().display().to_string()
    );
    assert_ne!(a.session_id(), b.session_id());
    assert_eq!(runtime.list().await.len(), 2);
    assert!(matches!(
        a.submit(input("busy")).await,
        Err(SessionError::Store(rpi_harness::StoreError::Busy { .. }))
    ));
    let wrong_run = RunId::try_new("run_999999").unwrap();
    assert!(matches!(
        a.cancel(&wrong_run).await,
        Err(SessionError::Store(
            rpi_harness::StoreError::StaleRun { .. }
        ))
    ));
    a.cancel(&ar.id).await.unwrap();
    assert_eq!(a.wait(&ar.id).await.unwrap().status, RunStatus::Cancelled);
    assert_eq!(b.snapshot().session.status, SessionStatus::Busy);
    right_release.notify_one();
    assert_eq!(
        b.wait(&br.id).await.unwrap().output_text.as_deref(),
        Some("b")
    );
    runtime.shutdown().await.unwrap();
    assert_eq!(a.snapshot().session.status, SessionStatus::Closed);
    assert_eq!(b.snapshot().session.status, SessionStatus::Closed);
}

#[tokio::test]
async fn steering_is_consumed_in_the_same_run_and_stale_controls_are_rejected() {
    let root = tempfile::tempdir().unwrap();
    let runtime = Runtime::new();
    let release = Arc::new(Notify::new());
    let (session, adapter) = add(
        &runtime,
        root.path(),
        vec![gated("initial", release.clone()), text("revised")],
    )
    .await;
    let run = session.submit(input("first")).await.unwrap();
    requests(&adapter, 1).await;
    session
        .steer(&run.id, input("change direction"))
        .await
        .unwrap();
    release.notify_one();
    let (a, b) = tokio::join!(session.wait(&run.id), session.wait(&run.id));
    assert_eq!(a.unwrap().output_text.as_deref(), Some("revised"));
    assert_eq!(b.unwrap().output_text.as_deref(), Some("revised"));
    assert_eq!(adapter.calls(), 2);
    let requests = adapter.requests();
    assert!(requests[1].context.messages.iter().any(|message| {
        matches!(message, Message::User(user) if format!("{user:?}").contains("change direction"))
    }));
    assert!(matches!(
        session.steer(&run.id, input("too late")).await,
        Err(SessionError::Store(rpi_harness::StoreError::StaleRun {
            expected: None,
            ..
        }))
    ));
    let unknown = RunId::try_new("run_000099").unwrap();
    assert!(matches!(
        session.wait(&unknown).await,
        Err(SessionError::Store(rpi_harness::StoreError::UnknownRun(_)))
    ));
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancellation_clears_unconsumed_followups_before_the_next_run() {
    let root = tempfile::tempdir().unwrap();
    let runtime = Runtime::new();
    let (session, adapter) = add(
        &runtime,
        root.path(),
        vec![gated("cancelled", Arc::new(Notify::new())), text("next")],
    )
    .await;
    let run = session.submit(input("initial")).await.unwrap();
    requests(&adapter, 1).await;
    session
        .follow_up(&run.id, input("must not leak into next run"))
        .await
        .unwrap();
    session.cancel(&run.id).await.unwrap();
    assert_eq!(
        session.wait(&run.id).await.unwrap().status,
        RunStatus::Cancelled
    );
    let next = session.submit(input("new task")).await.unwrap();
    assert_eq!(
        session.wait(&next.id).await.unwrap().output_text.as_deref(),
        Some("next")
    );
    assert_eq!(adapter.calls(), 2);
    assert!(!format!("{:?}", adapter.requests()[1].context.messages).contains("must not leak"));
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn slow_observers_can_resynchronize_after_display_lag() {
    let root = tempfile::tempdir().unwrap();
    let runtime = Runtime::new();
    let mut response = vec![ScriptStep::Event(AdapterEvent::BlockStart {
        index: 0,
        kind: BlockKind::Text,
    })];
    response.extend((0..400).map(|_| {
        ScriptStep::Event(AdapterEvent::BlockDelta {
            index: 0,
            delta: ContentDelta::Text("x".into()),
        })
    }));
    response.extend([
        ScriptStep::Event(AdapterEvent::BlockEnd {
            index: 0,
            replay: None,
        }),
        ScriptStep::Event(AdapterEvent::Done {
            reason: StopReason::Stop,
        }),
    ]);
    let (session, _) = add(&runtime, root.path(), vec![response]).await;
    let mut observer = session.subscribe();
    let run = session.submit(input("many tokens")).await.unwrap();
    let result = tokio::time::timeout(Duration::from_secs(3), session.wait(&run.id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.output_text.as_deref().unwrap().len(), 400);
    match observer.recv().await {
        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
        Ok(event) => assert!(
            event.event_seq > Sequence::new(1),
            "a skipped display interval must be visible in the cursor"
        ),
        Err(error) => panic!("unexpected observer failure: {error}"),
    }
    let snapshot = session.snapshot();
    assert_eq!(snapshot.session.status, SessionStatus::Idle);
    assert_eq!(snapshot.latest_run.as_ref(), Some(&result));
    assert_eq!(snapshot.items.len(), 2);
    assert!(snapshot.session.event_seq.unwrap() > Sequence::new(128));
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn host_shutdown_cancels_and_reaps_started_shell_work() {
    let root = tempfile::tempdir().unwrap();
    let runtime = Runtime::new();
    let call = serde_json::json!({"command":"printf started > started; sleep 30; printf escaped > escaped"});
    let response = [
        AdapterEvent::BlockStart {
            index: 0,
            kind: BlockKind::ToolCall,
        },
        AdapterEvent::BlockDelta {
            index: 0,
            delta: ContentDelta::ToolCall {
                id: "shell".into(),
                name: "bash".into(),
                arguments: call.to_string(),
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
    .collect();
    let (session, _) = add(&runtime, root.path(), vec![response]).await;
    session.submit(input("start shell")).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while !root.path().join("started").exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), runtime.shutdown())
        .await
        .unwrap()
        .unwrap();
    let snapshot = session.snapshot();
    assert_eq!(snapshot.session.status, SessionStatus::Closed);
    assert_eq!(snapshot.session.active_run_id, None);
    assert_eq!(snapshot.latest_run.unwrap().status, RunStatus::Cancelled);
    assert!(!root.path().join("escaped").exists());
    assert!(snapshot.items.iter().any(|item| matches!(
        item,
        Item::ToolCall {
            status: ItemStatus::Failed | ItemStatus::Cancelled,
            is_error: Some(true),
            ..
        }
    )));
}

#[tokio::test]
async fn detaching_clients_does_not_cancel_work_and_close_does() {
    let root = tempfile::tempdir().unwrap();
    let runtime = Runtime::new();
    let (session, adapter) = add(
        &runtime,
        root.path(),
        vec![gated("pending", Arc::new(Notify::new()))],
    )
    .await;
    let id = session.session_id().clone();
    let run = session.submit(input("task")).await.unwrap();
    requests(&adapter, 1).await;
    drop(session);
    let attached = runtime.session(&id).await.unwrap();
    assert_eq!(
        attached.snapshot().session.active_run_id,
        Some(run.id.clone())
    );
    let waiter = attached.wait(&run.id);
    let close = attached.close();
    let (result, closed) = tokio::join!(waiter, close);
    assert_eq!(result.unwrap().status, RunStatus::Cancelled);
    closed.unwrap();
    assert_eq!(attached.snapshot().session.status, SessionStatus::Closed);
    assert_eq!(
        attached.wait(&run.id).await.unwrap().status,
        RunStatus::Cancelled
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn acceptance_is_durable_and_close_releases_ownership_with_clients_attached() {
    let root = tempfile::tempdir().unwrap();
    let store_root = root.path().join("sessions");
    let sid = rpi_protocol::SessionId::try_new("ses_durable").unwrap();
    let session_dir = store_root.join(sid.as_str());
    let events_path = session_dir.join("events.jsonl");
    let runtime = Runtime::new();
    let (client, model, adapter) = client(vec![gated("pending", Arc::new(Notify::new()))]);
    let handle = runtime
        .create_session(SessionOptions {
            session_id: Some(sid),
            persistence: SessionPersistence::Persisted {
                store_root: store_root.clone(),
            },
            workspace: unrestricted_workspace(root.path()),
            ..SessionOptions::new(client.clone(), model.clone())
        })
        .await
        .unwrap();
    let run = handle.submit(input("durable accepted text")).await.unwrap();
    // No event-stream delivery is needed to establish acceptance durability.
    let journal = std::fs::read_to_string(&events_path).unwrap();
    assert!(journal.contains("durable accepted text"));
    assert!(
        journal
            .lines()
            .all(|line| serde_json::from_str::<serde_json::Value>(line).is_ok())
    );
    requests(&adapter, 1).await;
    let snapshot = handle.snapshot();
    assert!(snapshot.session.record_seq > Sequence::ZERO);
    assert_eq!(snapshot.session.active_run_id, Some(run.id));
    assert_eq!(snapshot.items.len(), 1);
    assert!(!handle.tree(false).await.unwrap().nodes.is_empty());
    handle.close().await.unwrap();
    // The handle still owns its final projection, but no longer holds the file lock.
    let reopened = runtime
        .open_session(
            SessionOptions {
                workspace: unrestricted_workspace(root.path()),
                ..SessionOptions::new(client, model)
            },
            &session_dir,
        )
        .await
        .unwrap();
    assert_eq!(reopened.session_id(), handle.session_id());
    assert_eq!(
        reopened.snapshot().latest_run.unwrap().status,
        RunStatus::Cancelled
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn checkout_and_compaction_update_the_active_projection_and_preserve_branches() {
    let root = tempfile::tempdir().unwrap();
    let runtime = Runtime::new();
    let (session, adapter) = add(
        &runtime,
        root.path(),
        vec![
            text("first answer"),
            text("second answer"),
            text("alternate answer"),
        ],
    )
    .await;
    let first = session.submit(input("first task")).await.unwrap();
    session.wait(&first.id).await.unwrap();
    let first_cursor = session.tree(false).await.unwrap().head_item_id.unwrap();
    let second = session.submit(input("second task")).await.unwrap();
    session.wait(&second.id).await.unwrap();
    session.checkout(Some(first_cursor.clone())).await.unwrap();
    assert_eq!(session.snapshot().items.len(), 2);
    let alternate = session.submit(input("alternate task")).await.unwrap();
    session.wait(&alternate.id).await.unwrap();
    let tree = session.tree(false).await.unwrap();
    assert_eq!(tree.nodes.len(), 6);
    let requested = format!("{:?}", adapter.requests()[2].context.messages);
    assert!(requested.contains("first task"));
    assert!(requested.contains("alternate task"));
    assert!(!requested.contains("second task"));
    let retained = tree.nodes[4].item_id.clone();
    let (compaction_item, _) = session
        .compact(
            None,
            Some("completed the first task".into()),
            Some(retained),
        )
        .await
        .unwrap();
    assert!(matches!(compaction_item, Item::Compaction { .. }));
    let ctx = session.context_view().await.unwrap();
    let non_compacted = ctx
        .nodes
        .iter()
        .filter(|n| n.status != rpi_protocol::ContextNodeStatus::Compacted)
        .count();
    assert_eq!(non_compacted, 3);
    assert_eq!(session.tree(false).await.unwrap().nodes.len(), 7);
    session.checkout(Some(first_cursor)).await.unwrap();
    assert_eq!(session.snapshot().items.len(), 2);
    runtime.shutdown().await.unwrap();
}

#[derive(Debug, Default)]
struct PersistEnvironment(std::sync::atomic::AtomicBool);

impl rpi_agent::AgentHooks for PersistEnvironment {
    fn prepare_request(
        &self,
        mut context: rpi_agent::RequestContext,
        _: rpi_agent::CancellationToken,
    ) -> rpi_agent::BoxFuture<'_, Result<rpi_agent::RequestUpdate, rpi_agent::HookError>> {
        Box::pin(async move {
            if self.0.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return Ok(rpi_agent::RequestUpdate::default());
            }
            context.model.key.id = "persisted".into();
            context.options.max_tokens = Some(37);
            Ok(rpi_agent::RequestUpdate {
                context: Some(
                    context
                        .context
                        .with_tools(Vec::new())
                        .unwrap()
                        .with_system(vec![rpi_ai::SystemBlock::new("persistent system")]),
                ),
                model: Some(context.model),
                options: Some(context.options),
            })
        })
    }
}

#[tokio::test]
async fn accepted_hook_environment_changes_persist_into_the_next_run() {
    let root = tempfile::tempdir().unwrap();
    let runtime = Runtime::new();
    let (client, model, adapter) = client(vec![text("first"), text("second")]);
    let mut settings = unrestricted_workspace(root.path());
    let mut extension = rpi_harness::Extension::new("persistent environment");
    extension.hooks = Some(Arc::new(PersistEnvironment::default()));
    settings.extensions.push(extension);
    let session = runtime
        .create_session(SessionOptions {
            workspace: settings,
            ..SessionOptions::new(client, model)
        })
        .await
        .unwrap();
    for task in ["first", "second"] {
        let run = session.submit(input(task)).await.unwrap();
        assert_eq!(
            session.wait(&run.id).await.unwrap().status,
            RunStatus::Completed
        );
    }
    let requests = adapter.requests();
    assert_eq!(requests.len(), 2);
    for request in requests {
        assert_eq!(request.model.key.id, "persisted");
        assert_eq!(request.options.max_tokens, Some(37));
        assert_eq!(
            request
                .context
                .system
                .iter()
                .map(|b| b.text.as_str())
                .collect::<Vec<_>>(),
            ["persistent system"]
        );
        assert!(request.context.tools.is_empty());
    }
    assert_eq!(session.context_view().await.unwrap().tools.total_count, 0);
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn token_traffic_cannot_starve_cancellation_or_reliable_settlement() {
    let root = tempfile::tempdir().unwrap();
    let runtime = Runtime::new();
    let mut response = vec![ScriptStep::Event(AdapterEvent::BlockStart {
        index: 0,
        kind: BlockKind::Text,
    })];
    response.extend((0..20_000).map(|_| {
        ScriptStep::Event(AdapterEvent::BlockDelta {
            index: 0,
            delta: ContentDelta::Text("x".into()),
        })
    }));
    response.push(ScriptStep::Barrier(Arc::new(Notify::new())));
    let (session, adapter) = add(&runtime, root.path(), vec![response]).await;
    let run = session.submit(input("many tokens")).await.unwrap();
    requests(&adapter, 1).await;
    tokio::time::timeout(Duration::from_secs(3), session.cancel(&run.id))
        .await
        .unwrap()
        .unwrap();
    // Settlement may already have published before this client resumes.
    let snapshot = session.snapshot();
    assert!(
        snapshot.session.status == SessionStatus::Cancelling
            || snapshot.latest_run.as_ref().is_some_and(|result| {
                result.id == run.id && result.status == RunStatus::Cancelled
            })
    );
    let result = tokio::time::timeout(Duration::from_secs(3), session.wait(&run.id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.status, RunStatus::Cancelled);
    assert_eq!(session.snapshot().latest_run, Some(result));
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn concurrent_close_and_shutdown_join_before_releasing_the_writer() {
    let root = tempfile::tempdir().unwrap();
    let store_root = root.path().join("sessions");
    let sid = rpi_protocol::SessionId::try_new("ses_joined").unwrap();
    let session_dir = store_root.join(sid.as_str());
    let runtime = Runtime::new();
    let (client, model, adapter) = client(vec![gated("pending", Arc::new(Notify::new()))]);
    let options = SessionOptions {
        workspace: unrestricted_workspace(root.path()),
        ..SessionOptions::new(client, model)
    };
    let session = runtime
        .create_session(SessionOptions {
            session_id: Some(sid),
            persistence: SessionPersistence::Persisted {
                store_root: store_root.clone(),
            },
            ..options.clone()
        })
        .await
        .unwrap();
    let run = session.submit(input("pending")).await.unwrap();
    requests(&adapter, 1).await;
    let (left, right, shutdown) = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(session.close(), session.close(), runtime.shutdown())
    })
    .await
    .unwrap();
    left.unwrap();
    right.unwrap();
    shutdown.unwrap();
    assert_eq!(
        session.wait(&run.id).await.unwrap().status,
        RunStatus::Cancelled
    );
    let next_runtime = Runtime::new();
    let reopened = next_runtime
        .open_session(options, &session_dir)
        .await
        .unwrap();
    assert_eq!(reopened.session_id(), session.session_id());
    assert_eq!(session.snapshot().session.status, SessionStatus::Closed);
    next_runtime.shutdown().await.unwrap();
}

fn unrestricted_workspace(cwd: impl Into<std::path::PathBuf>) -> rpi_harness::WorkspaceOptions {
    let mut options = rpi_harness::WorkspaceOptions::new(cwd);
    options.permissions.mode = rpi_harness::ApprovalMode::FullAccess;
    options
}
