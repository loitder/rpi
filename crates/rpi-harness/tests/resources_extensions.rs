//! Resource precedence and extension behavior through the real harness loop.
mod common;
use common::Fixture;
use rpi_agent::{
    AgentHooks, AgentMessage, BoxFuture, CancellationToken, HookError, RequestContext,
    RequestUpdate,
};
use rpi_ai::{
    ApiKind, Auth, BlockKind, Client, ContentDelta, Message, Model, ProviderOptions, StopReason,
    api::scripted::{ScriptStep, ScriptedAdapter},
    stream::AdapterEvent,
};
use rpi_harness::{Extension, ResourceCatalog, WorkspaceOptions};
use rpi_protocol::PromptInput;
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
    session_with_scripts(settings, vec![text_script("done", StopReason::Stop)]).await
}

async fn session_with_scripts(
    settings: WorkspaceOptions,
    scripts: Vec<Vec<ScriptStep>>,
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
    (
        Fixture::new(client, model, settings).await.unwrap(),
        adapter,
    )
}

#[tokio::test]
async fn automatic_compaction_commits_summary_preserves_sources_and_original_tree() {
    let root = tempfile::tempdir().unwrap();
    let mut settings = unrestricted_workspace(root.path());
    settings.context_budget = Some(1000);
    settings.auto_compact = true;
    let (mut session, adapter) = session_with_scripts(
        settings,
        vec![
            text_script(&"details ".repeat(400), StopReason::Stop),
            text_script(
                "First task completed; continue verification.",
                StopReason::Stop,
            ),
            text_script("verified", StopReason::Stop),
        ],
    )
    .await;
    session
        .prompt(
            PromptInput {
                text: "first task".into(),
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let result = session
        .prompt(
            PromptInput {
                text: "verify next".into(),
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        result.model_requests, 2,
        "summary and main request share the run budget"
    );
    assert_eq!(adapter.calls(), 3);
    assert!(adapter.requests()[1].context.tools.is_empty());
    assert_eq!(
        session.tree().entries.len(),
        5,
        "originals, summary and new answer remain stored"
    );
    assert_eq!(session.projection().messages.len(), 3);
    assert_eq!(session.history(), session.projection().messages);
    assert_eq!(session.projection().sources[0].0, 4);
    let sent = serde_json::to_string(&adapter.requests()[2].context.messages).unwrap();
    assert!(sent.contains("First task completed"));
    assert!(!sent.contains("details details"));
}

#[tokio::test]
async fn incomplete_automatic_summary_does_not_change_authoritative_history() {
    let root = tempfile::tempdir().unwrap();
    let mut settings = unrestricted_workspace(root.path());
    settings.context_budget = Some(1000);
    settings.auto_compact = true;
    let (mut session, adapter) = session_with_scripts(
        settings,
        vec![
            text_script(&"details ".repeat(400), StopReason::Stop),
            text_script("incomplete summary", StopReason::Length),
        ],
    )
    .await;
    session
        .prompt(
            PromptInput {
                text: "first".into(),
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let error = session
        .prompt(
            PromptInput {
                text: "next".into(),
            },
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("complete summary"));
    assert_eq!(adapter.calls(), 2);
    assert_eq!(
        session.tree().entries.len(),
        3,
        "only the newly accepted user is appended"
    );
    assert!(
        session
            .tree()
            .entries
            .iter()
            .all(|entry| !matches!(entry.message, AgentMessage::Custom { .. }))
    );
}

#[tokio::test]
async fn automatic_summary_cannot_exceed_the_total_model_request_budget() {
    let root = tempfile::tempdir().unwrap();
    let mut settings = unrestricted_workspace(root.path());
    settings.context_budget = Some(1000);
    settings.auto_compact = true;
    settings.max_model_requests = 1;
    let (mut session, adapter) = session_with_scripts(
        settings,
        vec![
            text_script(&"details ".repeat(400), StopReason::Stop),
            text_script("must not be requested", StopReason::Stop),
        ],
    )
    .await;
    session
        .prompt(
            PromptInput {
                text: "first".into(),
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let error = session
        .prompt(
            PromptInput {
                text: "next".into(),
            },
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("model request limit"));
    assert_eq!(adapter.calls(), 1);
    assert_eq!(session.last_run().unwrap().model_requests, 1);
    assert_eq!(session.tree().entries.len(), 3);
}

#[tokio::test]
async fn cancelling_automatic_summary_never_commits_its_draft() {
    let root = tempfile::tempdir().unwrap();
    let mut settings = unrestricted_workspace(root.path());
    settings.context_budget = Some(1000);
    settings.auto_compact = true;
    let barrier = Arc::new(tokio::sync::Notify::new());
    let (mut session, adapter) = session_with_scripts(
        settings,
        vec![
            text_script(&"details ".repeat(400), StopReason::Stop),
            vec![ScriptStep::Barrier(barrier)],
        ],
    )
    .await;
    session
        .prompt(
            PromptInput {
                text: "first".into(),
            },
            CancellationToken::new(),
        )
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
        tokio::join!(
            session.prompt(
                PromptInput {
                    text: "next".into()
                },
                token.clone()
            ),
            cancel
        )
    })
    .await
    .unwrap();
    assert_eq!(result.unwrap().outcome, rpi_protocol::RunOutcome::Cancelled);
    assert_eq!(session.tree().entries.len(), 3);
    assert!(
        session
            .tree()
            .entries
            .iter()
            .all(|entry| !matches!(entry.message, AgentMessage::Custom { .. }))
    );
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
    std::fs::create_dir_all(cwd.join(".rpi/prompts")).unwrap();
    std::fs::write(cwd.join(".rpi/skills/README.md"), "skill directory notes").unwrap();
    std::fs::create_dir(cwd.join(".rpi/prompts/not-a-template.md")).unwrap();
    std::fs::write(
        cwd.join(".rpi/prompts/fix.md"),
        "Fix {{arguments}}; then test.",
    )
    .unwrap();
    let settings = unrestricted_workspace(cwd.canonicalize().unwrap());
    let catalog = ResourceCatalog::discover(&settings).await.unwrap();
    let skill = catalog
        .skills
        .iter()
        .find(|skill| skill.name == "review")
        .unwrap();
    assert_eq!(skill.description, "child instructions");
    assert!(skill.load().await.unwrap().contains("Use tests."));
    assert_eq!(
        catalog
            .templates
            .iter()
            .find(|template| template.name == "fix")
            .unwrap()
            .expand("the parser"),
        "Fix the parser; then test."
    );
    let (session, _) = session(settings).await;
    assert!(
        session
            .prompt_snapshot()
            .system_prompt
            .contains("child instructions")
    );
    assert!(
        !session
            .prompt_snapshot()
            .system_prompt
            .contains("Use tests."),
        "skill body must remain lazy"
    );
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
            let system = context.context.system_prompt().unwrap_or_default();
            self.seen.lock().unwrap().push(system.to_owned());
            Ok(RequestUpdate {
                context: Some(
                    context
                        .context
                        .clone()
                        .with_system_prompt(format!("{system}\n{}", self.name)),
                ),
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
        .prompt(PromptInput { text: "go".into() }, CancellationToken::new())
        .await
        .unwrap();
    assert!(!seen.lock().unwrap()[0].ends_with("first"));
    assert!(seen.lock().unwrap()[1].ends_with("first"));
    assert!(
        adapter.requests()[0]
            .context
            .system_prompt
            .as_ref()
            .unwrap()
            .ends_with("first\nsecond")
    );
    assert!(matches!(
        session.history()[0],
        AgentMessage::Model(Message::User(_))
    ));
}

#[tokio::test]
async fn context_budget_rejects_before_provider_and_preserves_accepted_input() {
    let root = tempfile::tempdir().unwrap();
    let mut settings = unrestricted_workspace(root.path());
    settings.context_budget = Some(1);
    let (mut session, adapter) = session(settings).await;
    let error = session
        .prompt(
            PromptInput {
                text: "large request".into(),
            },
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("byte budget"));
    assert_eq!(adapter.calls(), 0);
    assert_eq!(session.history().len(), 1);
}

fn unrestricted_workspace(cwd: impl Into<std::path::PathBuf>) -> rpi_harness::WorkspaceOptions {
    let mut options = rpi_harness::WorkspaceOptions::new(cwd);
    options.permissions.mode = rpi_harness::ApprovalMode::AutoApprove;
    options
}
