//! Resource precedence and extension behavior through the real harness loop.
mod common;
use common::Fixture;
use rpi_agent::{
    AgentHooks, BoxFuture, CancellationToken, HookError, RequestContext, RequestUpdate,
};
use rpi_ai::{
    ApiKind, Auth, BlockKind, Client, ContentDelta, Model, ProviderOptions, RequestOptions,
    StopReason, SystemBlock,
    api::scripted::{ScriptStep, ScriptedAdapter},
    stream::AdapterEvent,
};
use rpi_harness::{
    Extension, ResourceCatalog, Runtime, SessionError, SessionOptions, SessionPersistence,
    WorkspaceOptions,
};
use rpi_protocol::{
    ContextNodeStatus, Input, Item, RunStatus, SystemBlockKind, UpdateSessionRequest,
};
use std::sync::{Arc, Mutex};

fn text_script(text: &str, reason: StopReason) -> Vec<ScriptStep> {
    vec![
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
        AdapterEvent::Done { reason },
    ]
    .into_iter()
    .map(ScriptStep::Event)
    .collect()
}

async fn session(settings: WorkspaceOptions) -> (Fixture, ScriptedAdapter) {
    session_with_window(settings, None, vec![text_script("done", StopReason::Stop)]).await
}

async fn session_with_window(
    settings: WorkspaceOptions,
    context_window: Option<u64>,
    scripts: Vec<Vec<ScriptStep>>,
) -> (Fixture, ScriptedAdapter) {
    let adapter = ScriptedAdapter::new(ApiKind::OpenAiChat, scripts);
    let mut model = Model::new("offline", "test", ApiKind::OpenAiChat);
    model.capabilities.tool_calling = true;
    model.context_window = context_window;
    model.max_output_tokens = context_window.map(|_| 512);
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

fn compacting_workspace(cwd: impl Into<std::path::PathBuf>) -> WorkspaceOptions {
    let mut settings = unrestricted_workspace(cwd);
    settings.builtin_tools.clear();
    settings.context.auto_prune = false;
    settings.context.auto_compact = true;
    settings.context.safety_reserve_tokens = Some(200);
    settings.context.compact_keep_recent_tokens = Some(100);
    settings
}

#[tokio::test]
async fn automatic_compaction_commits_summary_preserves_sources_and_original_tree() {
    let root = tempfile::tempdir().unwrap();
    let settings = compacting_workspace(root.path());
    let (mut session, adapter) = session_with_window(
        settings,
        Some(1_500),
        vec![
            text_script(&"details ".repeat(450), StopReason::Stop),
            text_script(
                "### 1. Goal & User Constraints\n- First task completed; continue verification.",
                StopReason::Stop,
            ),
            text_script("verified", StopReason::Stop),
        ],
    )
    .await;
    session
        .prompt(Input::from("first task"), CancellationToken::new())
        .await
        .unwrap();
    let result = session
        .prompt(Input::from("verify next"), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result.step_count, 1);
    assert_eq!(adapter.calls(), 3);
    assert_eq!(
        session.tree().nodes.len(),
        5,
        "originals, summary and new answer remain stored"
    );
    let non_compacted = session
        .context_view()
        .nodes
        .iter()
        .filter(|n| n.status != ContextNodeStatus::Compacted)
        .count();
    assert_eq!(non_compacted, 3);
    assert!(matches!(
        session.tree().nodes[3].items.first(),
        Some(Item::Compaction { .. })
    ));
    let sent = serde_json::to_string(&adapter.requests()[2].context.messages).unwrap();
    assert!(sent.contains("First task completed"));
    assert!(!sent.contains("details details"));
}

#[tokio::test]
async fn incomplete_automatic_summary_does_not_change_authoritative_history() {
    let root = tempfile::tempdir().unwrap();
    let settings = compacting_workspace(root.path());
    let (mut session, adapter) = session_with_window(
        settings,
        Some(1_500),
        vec![
            text_script(&"details ".repeat(450), StopReason::Stop),
            text_script("incomplete summary", StopReason::Length),
        ],
    )
    .await;
    session
        .prompt(Input::from("first"), CancellationToken::new())
        .await
        .unwrap();
    let error = session
        .prompt(Input::from("next"), CancellationToken::new())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("complete summary"));
    assert_eq!(adapter.calls(), 2);
    assert_eq!(
        session.tree().nodes.len(),
        3,
        "only the newly accepted user is appended"
    );
    assert!(session.tree().nodes.iter().all(|node| {
        !node
            .items
            .iter()
            .any(|item| matches!(item, Item::Compaction { .. }))
    }));
}

#[tokio::test]
async fn automatic_summary_prepares_step_within_single_step_budget() {
    let root = tempfile::tempdir().unwrap();
    let mut settings = compacting_workspace(root.path());
    settings.max_steps = 1;
    let (mut session, adapter) = session_with_window(
        settings,
        Some(1_500),
        vec![
            text_script(&"details ".repeat(450), StopReason::Stop),
            text_script(
                "### 1. Goal & User Constraints\n- Summarized prior work.",
                StopReason::Stop,
            ),
            text_script("completed step 1", StopReason::Stop),
        ],
    )
    .await;
    session
        .prompt(Input::from("first"), CancellationToken::new())
        .await
        .unwrap();
    let result = session
        .prompt(Input::from("next"), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(result.step_count, 1);
    assert_eq!(adapter.calls(), 3);
    assert_eq!(session.tree().nodes.len(), 5);
}

#[tokio::test]
async fn cancelling_automatic_summary_never_commits_its_draft() {
    let root = tempfile::tempdir().unwrap();
    let settings = compacting_workspace(root.path());
    let barrier = Arc::new(tokio::sync::Notify::new());
    let (mut session, adapter) = session_with_window(
        settings,
        Some(1_500),
        vec![
            text_script(&"details ".repeat(450), StopReason::Stop),
            vec![ScriptStep::Barrier(barrier)],
        ],
    )
    .await;
    session
        .prompt(Input::from("first"), CancellationToken::new())
        .await
        .unwrap();
    let token = CancellationToken::new();
    let cancel = async {
        while adapter.calls() < 2 {
            tokio::task::yield_now().await;
        }
        token.cancel();
    };
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(session.prompt(Input::from("next"), token.clone()), cancel)
    })
    .await
    .unwrap();
    assert_eq!(result.unwrap().status, RunStatus::Cancelled);
    assert_eq!(session.tree().nodes.len(), 3);
    assert!(session.tree().nodes.iter().all(|node| {
        !node
            .items
            .iter()
            .any(|item| matches!(item, Item::Compaction { .. }))
    }));
}

#[tokio::test]
async fn nearest_resources_override_ancestors_and_load_on_demand() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("project");
    for (directory, description) in [
        (root.path().join(".agents/skills/review"), "parent"),
        (cwd.join(".rpi/skills/review"), "child"),
    ] {
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("SKILL.md"),
            format!("---\ndescription: >-\n  {description} instructions\n---\n\nUse tests.\n"),
        )
        .unwrap();
    }
    std::fs::write(cwd.join(".rpi/skills/README.md"), "skill directory notes").unwrap();
    let settings = unrestricted_workspace(cwd.canonicalize().unwrap());
    let catalog = ResourceCatalog::discover(&settings).await.unwrap();
    let skill = catalog
        .skills
        .iter()
        .find(|skill| skill.name == "review")
        .unwrap();
    assert_eq!(skill.description, "child instructions");
    assert!(skill.load().await.unwrap().contains("Use tests."));

    let expanded_no_args = skill.expand(None).await.unwrap();
    assert!(
        expanded_no_args.starts_with(&format!("Use skill review from {}:", skill.path.display()))
    );
    assert!(expanded_no_args.contains("Use tests."));
    assert!(!expanded_no_args.ends_with("\n\n"));

    let expanded_with_args = skill.expand(Some("src/main.rs")).await.unwrap();
    assert!(expanded_with_args.ends_with("\n\nsrc/main.rs"));

    let (mut session, adapter) = session(settings).await;
    let handle = session.handle();
    let expanded_resp = handle
        .expand_skill("review", Some("src/lib.rs"))
        .await
        .unwrap();
    assert_eq!(expanded_resp.name, "review");
    assert_eq!(expanded_resp.path, skill.path.display().to_string());
    assert!(expanded_resp.expanded_text.contains("Use tests."));
    assert!(expanded_resp.expanded_text.ends_with("\n\nsrc/lib.rs"));

    let missing_err = handle.expand_skill("nonexistent", None).await.unwrap_err();
    assert!(matches!(missing_err, SessionError::UnknownSkill(ref name) if name == "nonexistent"));

    assert!(
        session
            .context_view()
            .system
            .iter()
            .any(|b| b.kind == SystemBlockKind::SkillsCatalog && b.count == Some(1))
    );
    session
        .prompt(Input::from("check"), CancellationToken::new())
        .await
        .unwrap();
    let system_joined = adapter.requests()[0]
        .context
        .system
        .iter()
        .map(|b| b.text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    assert!(system_joined.contains("child instructions"));
    assert!(
        !system_joined.contains("Use tests."),
        "skill body must remain lazy"
    );
}

#[tokio::test]
async fn update_session_switches_model_atomically_when_idle_and_rejects_when_busy() {
    let root = tempfile::tempdir().unwrap();

    let adapter_a = ScriptedAdapter::new(
        ApiKind::OpenAiChat,
        vec![text_script("from model A", StopReason::Stop)],
    );
    let mut model_a = Model::new("provider-a", "model-a", ApiKind::OpenAiChat);
    model_a.capabilities.tool_calling = true;
    let client_a = Client::builder()
        .provider(ProviderOptions::new(
            "provider-a",
            "http://localhost/v1",
            Auth::None,
        ))
        .model(model_a.clone())
        .adapter(adapter_a.clone())
        .build()
        .unwrap();

    let barrier = Arc::new(tokio::sync::Notify::new());
    let adapter_b = ScriptedAdapter::new(
        ApiKind::OpenAiChat,
        vec![
            text_script("from model B", StopReason::Stop),
            vec![ScriptStep::Barrier(barrier.clone())],
        ],
    );
    let mut model_b = Model::new("provider-b", "model-b", ApiKind::OpenAiChat);
    model_b.capabilities.tool_calling = true;
    let client_b = Client::builder()
        .provider(ProviderOptions::new(
            "provider-b",
            "http://localhost/v1",
            Auth::None,
        ))
        .model(model_b.clone())
        .adapter(adapter_b.clone())
        .build()
        .unwrap();

    let store_root = root.path().join("sessions");
    let sid = rpi_protocol::SessionId::try_new("ses_model_switch").unwrap();
    let session_dir = store_root.join(sid.as_str());
    let runtime = Runtime::new();
    let mut options = SessionOptions::new(client_a.clone(), model_a.clone());
    options.session_id = Some(sid);
    options.workspace = unrestricted_workspace(root.path());
    options.persistence = SessionPersistence::Persisted {
        store_root: store_root.clone(),
    };
    let handle = runtime.create_session(options).await.unwrap();
    assert_eq!(handle.session_snapshot().model.id, "model-a");

    // Idle switch to model B
    let updated = handle
        .update_session(
            UpdateSessionRequest {
                model_id: Some("model-b".into()),
                ..Default::default()
            },
            Some((client_b.clone(), model_b.clone(), RequestOptions::default())),
        )
        .await
        .unwrap();
    assert_eq!(updated.model.id, "model-b");
    assert_eq!(updated.model.provider.as_deref(), Some("provider-b"));

    // Next run goes to model B
    let run1 = handle.submit(Input::from("hello")).await.unwrap();
    let settled = handle.wait(&run1.id).await.unwrap();
    assert_eq!(settled.status, RunStatus::Completed);
    assert_eq!(settled.output_text.as_deref(), Some("from model B"));
    assert_eq!(adapter_a.calls(), 0);
    assert_eq!(adapter_b.calls(), 1);

    // Busy rejection when attempting to switch back to model A
    let run2 = handle.submit(Input::from("blocking")).await.unwrap();
    while adapter_b.calls() < 2 {
        tokio::task::yield_now().await;
    }
    let busy_err = handle
        .update_session(
            UpdateSessionRequest {
                model_id: Some("model-a".into()),
                ..Default::default()
            },
            Some((client_a.clone(), model_a.clone(), RequestOptions::default())),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        busy_err,
        SessionError::Store(rpi_harness::StoreError::Busy { .. })
    ));

    handle.cancel(&run2.id).await.unwrap();
    let _ = handle.wait(&run2.id).await;
    handle.close().await.unwrap();

    // Reopen from JSONL log and verify switched model persisted
    let mut reopen_options = SessionOptions::new(client_a, model_a);
    reopen_options.workspace = unrestricted_workspace(root.path());
    let reopened = runtime
        .open_session(reopen_options, &session_dir)
        .await
        .unwrap();
    assert_eq!(reopened.session_snapshot().model.id, "model-b");
    assert_eq!(
        reopened.session_snapshot().model.provider.as_deref(),
        Some("provider-b")
    );
    reopened.close().await.unwrap();
    runtime.shutdown().await.unwrap();
}

#[derive(Debug)]
struct AppendHook {
    name: &'static str,
    seen: Arc<Mutex<Vec<String>>>,
}
impl AgentHooks for AppendHook {
    fn prepare_request(
        &self,
        context: RequestContext,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<RequestUpdate, HookError>> {
        Box::pin(async move {
            let joined = context
                .context
                .system()
                .iter()
                .map(|b| b.text.as_str())
                .collect::<Vec<_>>()
                .join("\n\n");
            self.seen.lock().unwrap().push(joined.clone());
            let mut next_blocks = context.context.system().to_vec();
            next_blocks.push(SystemBlock::new(self.name));
            Ok(RequestUpdate {
                context: Some(context.context.clone().with_system(next_blocks)),
                ..RequestUpdate::default()
            })
        })
    }
}

#[tokio::test]
async fn extension_hooks_observe_prior_updates_in_registration_order() {
    let root = tempfile::tempdir().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut settings = unrestricted_workspace(root.path());
    for name in ["first", "second"] {
        let mut extension = Extension::new(name);
        extension.hooks = Some(Arc::new(AppendHook {
            name,
            seen: seen.clone(),
        }));
        settings.extensions.push(extension);
    }
    let (mut session, adapter) = session(settings).await;
    session
        .prompt(Input::from("go"), CancellationToken::new())
        .await
        .unwrap();
    assert!(!seen.lock().unwrap()[0].ends_with("first"));
    assert!(seen.lock().unwrap()[1].ends_with("first"));
    let requests = adapter.requests();
    let texts: Vec<&str> = requests[0]
        .context
        .system
        .iter()
        .map(|b| b.text.as_str())
        .collect();
    assert!(texts.len() >= 3);
    assert_eq!(texts[texts.len() - 2], "first");
    assert_eq!(texts[texts.len() - 1], "second");
    assert!(matches!(session.items()[0], Item::UserMessage { .. }));
}

fn unrestricted_workspace(cwd: impl Into<std::path::PathBuf>) -> rpi_harness::WorkspaceOptions {
    let mut options = rpi_harness::WorkspaceOptions::new(cwd);
    options.permissions.mode = rpi_harness::ApprovalMode::FullAccess;
    options
}
