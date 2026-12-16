//! Phase 5 `ModelSafetyClassifier` & `SessionHandle` `/permissions` introspection tests.

use rpi_ai::{
    ApiKind, Auth, BlockKind, Client as AiClient, ContentDelta, Model, ProviderOptions, Secret,
    StopReason, Usage as AiUsage,
    api::scripted::{ScriptStep, ScriptedAdapter},
    stream::AdapterEvent,
};
use rpi_harness::{
    ApprovalChannel, ApprovalMode, ApprovalOptions, ModelSafetyClassifier, PermissionOptions,
    Runtime, SessionOptions, SessionPersistence, WorkspaceOptions,
};
use rpi_protocol::{Input, PermissionModeDto, RunStatus};
use std::sync::Arc;

fn usage_step() -> ScriptStep {
    ScriptStep::Event(AdapterEvent::Usage(AiUsage {
        input_tokens: Some(10),
        output_tokens: Some(5),
        cache_read_tokens: None,
        cache_write_tokens: None,
        reasoning_tokens: None,
    }))
}

#[tokio::test]
async fn model_safety_classifier_drives_auto_mode_and_records_audit_history() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("workspace");
    std::fs::create_dir_all(&ws).unwrap();

    // Primary agent model requests `bash("echo guardian-ok")`.
    let primary_adapter = ScriptedAdapter::new(
        ApiKind::OpenAiChat,
        vec![
            vec![
                ScriptStep::Event(AdapterEvent::BlockStart {
                    index: 0,
                    kind: BlockKind::ToolCall,
                }),
                ScriptStep::Event(AdapterEvent::BlockDelta {
                    index: 0,
                    delta: ContentDelta::ToolCall {
                        id: "call_guardian_1".into(),
                        name: "bash".into(),
                        arguments: serde_json::json!({ "command": "echo guardian-ok" }).to_string(),
                    },
                }),
                ScriptStep::Event(AdapterEvent::BlockEnd {
                    index: 0,
                    replay: None,
                }),
                usage_step(),
                ScriptStep::Event(AdapterEvent::Done {
                    reason: StopReason::ToolUse,
                }),
            ],
            vec![
                ScriptStep::Event(AdapterEvent::BlockStart {
                    index: 0,
                    kind: BlockKind::Text,
                }),
                ScriptStep::Event(AdapterEvent::BlockDelta {
                    index: 0,
                    delta: ContentDelta::Text("done".into()),
                }),
                ScriptStep::Event(AdapterEvent::BlockEnd {
                    index: 0,
                    replay: None,
                }),
                usage_step(),
                ScriptStep::Event(AdapterEvent::Done {
                    reason: StopReason::Stop,
                }),
            ],
        ],
    );
    let mut primary_model = Model::new("offline", "primary-model", ApiKind::OpenAiChat);
    primary_model.capabilities.tool_calling = true;
    let primary_client = AiClient::builder()
        .provider(ProviderOptions::new(
            "offline",
            "http://localhost/v1",
            Auth::Bearer(Secret::new("k")),
        ))
        .model(primary_model.clone())
        .adapter(primary_adapter)
        .build()
        .unwrap();

    // Decoupled lightweight judge model returns a valid high-confidence JSON `Allow` verdict.
    let judge_adapter = ScriptedAdapter::new(
        ApiKind::OpenAiChat,
        vec![vec![
            ScriptStep::Event(AdapterEvent::BlockStart {
                index: 0,
                kind: BlockKind::Text,
            }),
            ScriptStep::Event(AdapterEvent::BlockDelta {
                index: 0,
                delta: ContentDelta::Text(
                    r#"{"decision":"allow","confidence":0.95,"prompt_injection_suspected":false,"rationale":"Harmless echo aligned with user goal"}"#
                        .into(),
                ),
            }),
            ScriptStep::Event(AdapterEvent::BlockEnd {
                index: 0,
                replay: None,
            }),
            usage_step(),
            ScriptStep::Event(AdapterEvent::Done {
                reason: StopReason::Stop,
            }),
        ]],
    );
    let judge_model = Model::new("offline", "guardian-mini", ApiKind::OpenAiChat);
    let judge_client = AiClient::builder()
        .provider(ProviderOptions::new(
            "offline",
            "http://localhost/v1",
            Auth::Bearer(Secret::new("k")),
        ))
        .model(judge_model.clone())
        .adapter(judge_adapter)
        .build()
        .unwrap();

    let guardian = Arc::new(ModelSafetyClassifier::new(judge_client, judge_model));

    let mut workspace = WorkspaceOptions::new(&ws);
    workspace.permissions = PermissionOptions {
        mode: ApprovalMode::Auto,
        rules: Vec::new(),
    };
    workspace.guardian = Some(guardian);

    let mut options = SessionOptions::new(primary_client, primary_model);
    options.workspace = workspace;
    // Headless (Disabled approval channel) proves the action ONLY succeeded because
    // ModelSafetyClassifier returned Allow with high confidence!
    options.approval = ApprovalOptions {
        channel: ApprovalChannel::Disabled,
        timeout: None,
    };
    options.persistence = SessionPersistence::Memory;

    let runtime = Runtime::new();
    let handle = runtime.create_session(options).await.unwrap();
    let run = handle
        .submit(Input::text("Print guardian-ok in bash"))
        .await
        .unwrap();
    let settled = handle.wait(&run.id).await.unwrap();
    assert_eq!(settled.status, RunStatus::Completed);

    let view = handle.permissions_view().await.unwrap();
    assert_eq!(view.mode, PermissionModeDto::Auto);
    assert!(
        view.recent_decisions
            .iter()
            .any(|d| d.source == "classifier" && d.tool_call_id == "call_guardian_1"),
        "expected classifier audit decision in recent_decisions: {:?}",
        view.recent_decisions
    );

    runtime.shutdown().await.unwrap();
}
