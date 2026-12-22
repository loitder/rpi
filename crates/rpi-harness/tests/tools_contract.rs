//! Public typed tools, selection, and Stage A output offloading contracts.
mod common;
use common::Fixture;
use rpi_agent::{
    AgentToolResult, BoxFuture, CancellationToken, RegisteredTool, Tool, ToolContext, ToolError,
};
use rpi_ai::{
    ApiKind, Auth, BlockKind, Client, ContentDelta, Model, ProviderOptions, StopReason,
    api::scripted::{ScriptStep, ScriptedAdapter},
    stream::AdapterEvent,
};
use rpi_harness::{Extension, RuntimeError, SessionError, tools::BuiltinTool};
use rpi_protocol::Input;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

fn response(blocks: &[(&str, &str, Value)]) -> Vec<ScriptStep> {
    let mut events = Vec::new();
    for (index, (id, name, arguments)) in blocks.iter().enumerate() {
        events.extend([
            AdapterEvent::BlockStart {
                index,
                kind: BlockKind::ToolCall,
            },
            AdapterEvent::BlockDelta {
                index,
                delta: ContentDelta::ToolCall {
                    id: (*id).into(),
                    name: (*name).into(),
                    arguments: arguments.to_string(),
                },
            },
            AdapterEvent::BlockEnd {
                index,
                replay: None,
            },
        ]);
    }
    events.push(AdapterEvent::Done {
        reason: StopReason::ToolUse,
    });
    events.into_iter().map(ScriptStep::Event).collect()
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

fn scripted_client(scripts: Vec<Vec<ScriptStep>>) -> (Client, Model, ScriptedAdapter) {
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

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Target {
    #[serde(deserialize_with = "decode_message")]
    message: String,
}
fn decode_message<'de, D: Deserializer<'de>>(input: D) -> Result<String, D::Error> {
    let text = String::deserialize(input)?;
    if text == "reject" {
        return Err(serde::de::Error::custom("reserved message"));
    }
    Ok(text)
}
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EchoParams {
    target: Target,
    #[serde(default)]
    prefix: Option<String>,
}
#[derive(Debug)]
struct Echo {
    name: &'static str,
    executed: Arc<AtomicUsize>,
}
impl Tool for Echo {
    type Params = EchoParams;
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        "Echo a message with an optional prefix."
    }
    fn execute(
        &self,
        params: EchoParams,
        _: ToolContext,
    ) -> BoxFuture<'_, Result<AgentToolResult, ToolError>> {
        Box::pin(async move {
            self.executed.fetch_add(1, Ordering::SeqCst);
            let out = format!(
                "{}{}",
                params.prefix.unwrap_or_default(),
                params.target.message
            );
            Ok(AgentToolResult {
                details: Some(json!({ "bytes": out.len() })),
                content: out,
                ..Default::default()
            })
        })
    }
}

#[tokio::test]
async fn typed_extension_validates_nested_schema_decodes_defaults_and_offloads_via_stage_a() {
    let root = tempfile::tempdir().unwrap();
    let executed = Arc::new(AtomicUsize::new(0));
    let mut extension = Extension::new("typed");
    extension.add_tool(Echo {
        name: "echo",
        executed: executed.clone(),
    });
    let declaration = extension.tools[0].declaration();
    assert_eq!(declaration.parameters["additionalProperties"], false);
    assert!(declaration.parameters["$defs"]["Target"].is_object());
    let mut settings = unrestricted_workspace(root.path());
    settings.builtin_tools.clear();
    settings.context.tool_output_max_bytes = 512;
    settings.extensions.push(extension);
    let large_msg = "汉字-line\n".repeat(120);
    let (client, model, adapter) = scripted_client(vec![
        response(&[
            ("1", "echo", json!({"target":{"message":"hi"}})),
            (
                "2",
                "echo",
                json!({"target":{"message":"hi"},"prefix":"pre "}),
            ),
            ("3", "echo", json!({"target":{"message":"reject"}})),
            ("4", "echo", json!({"target":{"message":42}})),
            ("5", "echo", json!({"target":{"message":large_msg}})),
        ]),
        text("done"),
    ]);
    let mut session = Fixture::new(client, model, settings).await.unwrap();
    session
        .prompt(Input::from("run"), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        executed.load(Ordering::SeqCst),
        3,
        "invalid inputs must not execute"
    );
    let results = session.tool_results();
    assert_eq!(results[0].content, "hi");
    assert_eq!(results[1].content, "pre hi");
    assert!(results[2].is_error && results[2].content.contains("reserved message"));
    assert!(results[3].is_error && results[3].content.contains("invalid tool arguments"));
    assert!(results[4].content.contains("truncated:"));
    assert!(results[4].content.len() <= 512);
    assert_eq!(adapter.requests()[0].context.tools.len(), 1);
    let art_id = results[4]
        .artifact_id
        .clone()
        .expect("Stage A stored full extension output in ArtifactStore");
    let blob = session.handle().read_artifact_bytes(&art_id).await.unwrap();
    assert_eq!(String::from_utf8(blob.bytes).unwrap(), large_msg);
    session.close().await.unwrap();
}

#[tokio::test]
async fn builtin_selection_sorts_deterministically_and_omits_dynamic_cwd_from_base_prompt() {
    let root = tempfile::tempdir().unwrap();
    let skill = root.path().join(".rpi/skills/example");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: example\ndescription: example skill\n---\nInstructions",
    )
    .unwrap();
    for (selected, expected) in [
        (
            vec![
                BuiltinTool::Read,
                BuiltinTool::Edit,
                BuiltinTool::Write,
                BuiltinTool::Bash,
            ],
            vec!["bash", "edit", "read", "write"],
        ),
        (
            vec![BuiltinTool::Read, BuiltinTool::Bash],
            vec!["bash", "read"],
        ),
        (vec![], vec![]),
    ] {
        let mut settings = unrestricted_workspace(root.path());
        if expected.len() != 4 {
            settings.builtin_tools = selected;
        }
        let (client, model, adapter) = scripted_client(vec![text("done")]);
        let mut session = Fixture::new(client, model, settings).await.unwrap();
        let declared_names: Vec<&str> = session
            .resources()
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect();
        assert_eq!(declared_names, expected);
        session
            .prompt(Input::from("go"), CancellationToken::new())
            .await
            .unwrap();
        let requests = adapter.requests();
        assert_eq!(
            requests[0]
                .context
                .tools
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            expected
        );
        let base_block = &requests[0].context.system[0].text;
        assert!(!base_block.contains(&root.path().display().to_string()));
        assert!(!base_block.contains("cwd is not a sandbox"));
        let full_system = requests[0]
            .context
            .system
            .iter()
            .map(|b| b.text.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        assert!(full_system.contains("example skill"));
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn replacement_requires_deselecting_the_builtin_and_duplicates_fail_registration() {
    let root = tempfile::tempdir().unwrap();
    let executed = Arc::new(AtomicUsize::new(0));
    let mut extension = Extension::new("replacement");
    extension.tools.push(RegisteredTool::new(Echo {
        name: "read",
        executed: executed.clone(),
    }));
    let mut settings = unrestricted_workspace(root.path());
    settings.extensions.push(extension);
    let (client, model, _) = scripted_client(vec![]);
    let error = Fixture::new(client, model, settings.clone())
        .await
        .err()
        .unwrap();
    assert!(matches!(
        error,
        RuntimeError::Session(SessionError::Tools(_))
    ));
    settings
        .builtin_tools
        .retain(|tool| *tool != BuiltinTool::Read);
    let (client, model, _) = scripted_client(vec![
        response(&[("1", "read", json!({"target":{"message":"custom"}}))]),
        text("done"),
    ]);
    let mut session = Fixture::new(client, model, settings).await.unwrap();
    session
        .prompt(Input::from("go"), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(executed.load(Ordering::SeqCst), 1);
    session.close().await.unwrap();
    let mut settings = unrestricted_workspace(root.path());
    settings.builtin_tools = vec![BuiltinTool::Read, BuiltinTool::Read];
    let (client, model, _) = scripted_client(vec![]);
    assert!(matches!(
        Fixture::new(client, model, settings).await.err().unwrap(),
        RuntimeError::Session(SessionError::Tools(_))
    ));
}

#[tokio::test]
async fn builtin_schemas_reject_unknown_empty_and_nonpositive_arguments_without_side_effects() {
    let root = tempfile::tempdir().unwrap();
    let (client, model, _) = scripted_client(vec![
        response(&[
            (
                "1",
                "write",
                json!({"path":"never","content":"bad","extra":true}),
            ),
            ("2", "write", json!({"path":"","content":"bad"})),
            ("3", "read", json!({"path":"never","offset":0})),
            ("4", "read", json!({"path":"never","limit":-1})),
            (
                "5",
                "edit",
                json!({"path":"never","old_text":"","new_text":"bad"}),
            ),
            (
                "6",
                "bash",
                json!({"command":"touch never","timeout_seconds":0}),
            ),
            ("7", "bash", json!({"command":""})),
        ]),
        text("done"),
    ]);
    let mut session = Fixture::new(client, model, unrestricted_workspace(root.path()))
        .await
        .unwrap();
    session
        .prompt(Input::from("go"), CancellationToken::new())
        .await
        .unwrap();
    let results = session.tool_results();
    assert_eq!(results.len(), 7);
    assert!(
        results
            .iter()
            .all(|result| result.is_error && result.content.contains("invalid tool arguments"))
    );
    assert!(!root.path().join("never").exists());
    session.close().await.unwrap();
}

#[tokio::test]
async fn oversized_files_are_rejected_and_exact_edits_preserve_line_endings() {
    let root = tempfile::tempdir().unwrap();
    let oversized = root.path().join("large");
    let size = 16 * 1024 * 1024 + 1;
    std::fs::File::create(&oversized)
        .unwrap()
        .set_len(size)
        .unwrap();
    std::fs::write(root.path().join("crlf"), "first\r\nlast").unwrap();
    let (client, model, _) = scripted_client(vec![
        response(&[
            ("1", "read", json!({"path":"large"})),
            (
                "2",
                "edit",
                json!({"path":"large","old_text":"x","new_text":"y"}),
            ),
            (
                "3",
                "edit",
                json!({"path":"crlf","old_text":"first","new_text":"changed"}),
            ),
            ("4", "read", json!({"path":"crlf","offset":2,"limit":1})),
        ]),
        text("done"),
    ]);
    let mut session = Fixture::new(client, model, unrestricted_workspace(root.path()))
        .await
        .unwrap();
    session
        .prompt(Input::from("go"), CancellationToken::new())
        .await
        .unwrap();
    let results = session.tool_results();
    assert!(
        results[..2]
            .iter()
            .all(|result| result.is_error && result.content.contains("exceeds 16 MiB"))
    );
    assert!(!results[2].is_error);
    assert_eq!(results[3].content, "last");
    assert_eq!(std::fs::metadata(oversized).unwrap().len(), size);
    assert_eq!(
        std::fs::read(root.path().join("crlf")).unwrap(),
        b"changed\r\nlast"
    );
    session.close().await.unwrap();
}

fn unrestricted_workspace(cwd: impl Into<std::path::PathBuf>) -> rpi_harness::WorkspaceOptions {
    let mut options = rpi_harness::WorkspaceOptions::new(cwd);
    options.permissions.mode = rpi_harness::ApprovalMode::FullAccess;
    options
}
