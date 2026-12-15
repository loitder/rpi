//! Public typed tools, selection and raw output capture contracts.
mod common;
use common::Fixture;
use rpi_agent::{
    AgentToolResult, BoxFuture, CancellationToken, RegisteredTool, Tool, ToolContext, ToolError,
};
use rpi_ai::{
    ApiKind, Auth, BlockKind, Client, ContentDelta, Message, Model, ProviderOptions, StopReason,
    api::scripted::{ScriptStep, ScriptedAdapter},
    stream::AdapterEvent,
};
use rpi_harness::{
    Extension, RuntimeError, SessionError,
    tools::{BuiltinTool, CapturedOutput, OutputCapture},
};
use rpi_protocol::{Input, Item, ServerEventPayload};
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
            let output = CapturedOutput::text(
                &format!(
                    "{}{}",
                    params.prefix.unwrap_or_default(),
                    params.target.message
                ),
                8,
            )
            .await?;
            Ok(AgentToolResult {
                content: output.display(),
                details: Some(json!({"bytes":output.bytes(),"artifact":output.artifact()})),
                ..Default::default()
            })
        })
    }
}

#[tokio::test]
async fn typed_extension_validates_nested_schema_and_decodes_defaults() {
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
    settings.extensions.push(extension);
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
            ("5", "echo", json!({"target":{"message":"abcdefghijk"}})),
        ]),
        text("done"),
    ]);
    let mut session = Fixture::new(client, model, settings).await.unwrap();
    let mut display = session.subscribe();
    session
        .prompt(Input::from("run"), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        executed.load(Ordering::SeqCst),
        3,
        "invalid inputs must not execute"
    );
    let results: Vec<_> = session
        .history()
        .iter()
        .filter_map(|entry| match entry {
            rpi_agent::AgentMessage::Model(Message::ToolResult(result)) => Some(result),
            _ => None,
        })
        .collect();
    assert_eq!(results[0].content, "hi");
    assert_eq!(results[1].content, "pre hi");
    assert!(results[2].is_error && results[2].content.contains("reserved message"));
    assert!(results[3].is_error && results[3].content.contains("invalid tool arguments"));
    assert!(results[4].content.starts_with("abcdefgh\n[truncated;"));
    assert_eq!(adapter.requests()[0].context.tools.len(), 1);
    let mut artifacts = 0;
    while let Ok(event) = display.try_recv() {
        if let ServerEventPayload::ItemCompleted { item, .. } = event
            && let Item::ToolCall {
                metadata: Some(details),
                ..
            } = *item
            && let Some(path) = details.get("artifact").and_then(|value| value.as_str())
        {
            assert_eq!(std::fs::read_to_string(path).unwrap(), "abcdefghijk");
            std::fs::remove_file(path).unwrap();
            artifacts += 1;
        }
    }
    assert_eq!(artifacts, 1);
    session.close().await.unwrap();
}

#[tokio::test]
async fn builtin_selection_matches_projection_requests_and_generic_prompt() {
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
            vec!["read", "edit", "write", "bash"],
        ),
        (
            vec![BuiltinTool::Bash, BuiltinTool::Read],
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
        assert_eq!(
            session
                .projection()
                .tools
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            expected
        );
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
        let prompt = requests[0].context.system_prompt.as_deref().unwrap();
        assert!(!prompt.contains("Use read for"));
        assert!(!prompt.contains("use read on"));
        assert!(prompt.contains("example skill"));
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
    let results: Vec<_> = session
        .history()
        .iter()
        .filter_map(|entry| match entry {
            rpi_agent::AgentMessage::Model(Message::ToolResult(result)) => Some(result),
            _ => None,
        })
        .collect();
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
async fn output_capture_preserves_raw_bytes_and_utf8_across_every_chunk_boundary() {
    for (raw, limit, preview, truncated) in [
        (b"".as_slice(), 0, "", false),
        (b"abc".as_slice(), 3, "abc", false),
        (b"abc".as_slice(), 2, "ab", true),
        (b"a".as_slice(), 0, "", true),
        ("汉字!".as_bytes(), 6, "汉字", true),
        ("汉字".as_bytes(), 4, "汉", true),
        ("汉字".as_bytes(), 6, "汉字", false),
        (b"a\xffb".as_slice(), 8, "a�b", false),
        (b"\xff\xfe".as_slice(), 3, "�", true),
        (b"\xff\xe6\xb1\x89".as_slice(), 3, "�", true),
    ] {
        for chunk_size in 1..=raw.len().max(1) {
            let mut capture = OutputCapture::new(limit);
            for chunk in raw.chunks(chunk_size) {
                capture.push(chunk).await.unwrap();
            }
            let output = capture.finish().await.unwrap();
            assert_eq!(output.bytes(), raw.len());
            assert_eq!(
                output.preview(),
                preview,
                "raw {raw:?}, limit {limit}, chunks {chunk_size}"
            );
            assert_eq!(output.is_truncated(), truncated);
            assert!(output.preview().len() <= limit);
            if let Some(path) = output.artifact() {
                assert_eq!(std::fs::read(path).unwrap(), raw);
                assert!(output.display().contains(&path.display().to_string()));
                std::fs::remove_file(path).unwrap();
            }
        }
    }
    let output = CapturedOutput::text("汉字", 4).await.unwrap();
    assert_eq!(output.preview(), "汉");
    let path = output.artifact().unwrap();
    assert_eq!(std::fs::read_to_string(path).unwrap(), "汉字");
    std::fs::remove_file(path).unwrap();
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
    let results: Vec<_> = session
        .history()
        .iter()
        .filter_map(|entry| match entry {
            rpi_agent::AgentMessage::Model(Message::ToolResult(result)) => Some(result),
            _ => None,
        })
        .collect();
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
    options.permissions.mode = rpi_harness::ApprovalMode::AutoApprove;
    options
}
