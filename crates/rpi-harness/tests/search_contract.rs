//! Pi-compatible read-only exploration through real rg/fd processes.
mod common;
use common::Fixture;
use rpi_agent::{AgentMessage, CancellationToken, RegisteredTool};
use rpi_ai::{
    ApiKind, Auth, BlockKind, Client, ContentDelta, Message, Model, ProviderOptions, StopReason,
    ToolResultMessage,
    api::scripted::{ScriptStep, ScriptedAdapter},
    stream::AdapterEvent,
};
use rpi_harness::{
    Extension, WorkspaceOptions,
    tools::{BuiltinTool, FindTool, GrepTool},
};
use rpi_protocol::{DisplayEvent, PromptInput, RunOutcome};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path, time::Duration};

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

struct SearchResult {
    results: Vec<ToolResultMessage>,
    details: BTreeMap<String, Value>,
}
fn readonly(root: &Path) -> WorkspaceOptions {
    let mut settings = unrestricted_workspace(root);
    settings.builtin_tools = BuiltinTool::read_only();
    settings
}
async fn run(settings: WorkspaceOptions, calls: &[(&str, &str, Value)]) -> SearchResult {
    let (client, model, adapter) = scripted_client(vec![response(calls), text("done")]);
    let mut session = Fixture::new(client, model, settings).await.unwrap();
    let expected = session.projection().tools.clone();
    let mut events = session.subscribe();
    session
        .prompt(
            PromptInput {
                text: "inspect".into(),
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(adapter.requests()[0].context.tools, expected);
    let results = session
        .history()
        .iter()
        .filter_map(|entry| match entry {
            AgentMessage::Model(Message::ToolResult(result)) => Some(result.clone()),
            _ => None,
        })
        .collect();
    let mut details = BTreeMap::new();
    while let Ok(event) = events.try_recv() {
        if let DisplayEvent::ToolSettled {
            call_id,
            details: Some(value),
            ..
        } = event
        {
            details.insert(call_id, value);
        }
    }
    session.close().await.unwrap();
    SearchResult { results, details }
}
fn lines(text: &str) -> Vec<&str> {
    let mut rows: Vec<_> = text.lines().collect();
    rows.sort_unstable();
    rows
}

#[tokio::test]
async fn readonly_preset_supports_discovery_but_rejects_shell_and_write_calls() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("hello.rs"), "needle\n").unwrap();
    let selected = BuiltinTool::read_only();
    assert_eq!(
        selected,
        [
            BuiltinTool::Read,
            BuiltinTool::Grep,
            BuiltinTool::Find,
            BuiltinTool::Ls
        ]
    );
    let output = run(
        readonly(root.path()),
        &[
            ("g", "grep", json!({"pattern":"needle"})),
            ("f", "find", json!({"pattern":"*.rs"})),
            ("l", "ls", json!({})),
            ("r", "read", json!({"path":"hello.rs"})),
            ("b", "bash", json!({"command":"touch never"})),
            ("w", "write", json!({"path":"never","content":"bad"})),
        ],
    )
    .await;
    assert_eq!(output.results[0].content, "hello.rs:1: needle");
    assert_eq!(output.results[1].content, "hello.rs");
    assert_eq!(output.results[2].content, "hello.rs");
    assert_eq!(output.results[3].content, "needle\n");
    assert!(
        output.results[4..]
            .iter()
            .all(|r| r.is_error && r.content.contains("unknown tool"))
    );
    assert!(!root.path().join("never").exists());
}

#[tokio::test]
async fn grep_globs_hidden_files_ignore_rules_and_literal_case_match_pi() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join(".git")).unwrap();
    std::fs::create_dir_all(root.path().join("src")).unwrap();
    std::fs::create_dir_all(root.path().join("pkg/src")).unwrap();
    std::fs::write(root.path().join(".gitignore"), "ignored.rs\n").unwrap();
    for name in ["src/a.rs", "pkg/src/b.rs", ".hidden.rs", "ignored.rs"] {
        std::fs::write(root.path().join(name), "Needle[x]\n").unwrap();
    }
    let output = run(
        readonly(root.path()),
        &[
            (
                "1",
                "grep",
                json!({"pattern":"needle[x]","literal":true,"ignoreCase":true,"glob":"./src/*.rs"}),
            ),
            (
                "2",
                "grep",
                json!({"pattern":"Needle\\[x\\]","glob":"*.rs"}),
            ),
            ("3", "grep", json!({"pattern":"Needle","glob":"!./src/**"})),
            ("4", "grep", json!({"pattern":"missing"})),
            ("5", "grep", json!({"pattern":"Needle\\[x\\]"})),
        ],
    )
    .await;
    assert_eq!(output.results[0].content, "src/a.rs:1: Needle[x]");
    // Positive rg globs explicitly whitelist files, including gitignored names.
    // Pi delegates this precedence to rg instead of applying a second filter.
    assert_eq!(
        lines(&output.results[1].content),
        [
            ".hidden.rs:1: Needle[x]",
            "ignored.rs:1: Needle[x]",
            "pkg/src/b.rs:1: Needle[x]",
            "src/a.rs:1: Needle[x]"
        ]
    );
    assert!(output.results[2].content.contains(".hidden.rs"));
    assert!(!output.results[2].content.contains("src/a.rs"));
    assert_eq!(output.results[3].content, "No matches found");
    assert!(
        !output.results[3].is_error,
        "rg exit 1 must be a normal no-match result"
    );
    assert!(!output.results[4].content.contains("ignored.rs"));
}

#[tokio::test]
async fn grep_pages_preserve_trailing_context_and_only_report_a_proven_extra_match() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("multiple"),
        "before\nhit\nbetween\nhit\nafter\n",
    )
    .unwrap();
    std::fs::write(root.path().join("single"), "before\nhit\nafter\n").unwrap();
    std::fs::write(root.path().join("adjacent"), "hit\nhit\nafter\n").unwrap();
    let output = run(
        readonly(root.path()),
        &[
            (
                "more",
                "grep",
                json!({"pattern":"hit","path":"multiple","limit":1,"context":1}),
            ),
            (
                "exact",
                "grep",
                json!({"pattern":"hit","path":"single","limit":1,"context":1}),
            ),
            (
                "adjacent",
                "grep",
                json!({"pattern":"hit","path":"adjacent","limit":1,"context":1}),
            ),
            (
                "clamp",
                "grep",
                json!({"pattern":"hit","path":"single","limit":0,"context":-1}),
            ),
        ],
    )
    .await;
    assert!(
        output.results[0]
            .content
            .starts_with("multiple-1- before\nmultiple:2: hit\nmultiple-3- between")
    );
    assert_eq!(output.details["more"]["matchLimitReached"], 1);
    assert_eq!(
        output.results[1].content,
        "single-1- before\nsingle:2: hit\nsingle-3- after"
    );
    assert!(!output.details.contains_key("exact"));
    assert!(
        output.results[2]
            .content
            .starts_with("adjacent:1: hit\nadjacent-2- hit")
    );
    assert_eq!(output.details["adjacent"]["matchLimitReached"], 1);
    assert_eq!(output.results[3].content, "single:2: hit");
}

#[tokio::test]
async fn grep_streams_context_from_files_beyond_read_limit_and_caps_long_unicode_lines() {
    use std::io::Write;
    let root = tempfile::tempdir().unwrap();
    let mut file =
        std::io::BufWriter::new(std::fs::File::create(root.path().join("large")).unwrap());
    let filler = "x".repeat(1023) + "\n";
    for _ in 0..17000 {
        file.write_all(filler.as_bytes()).unwrap();
    }
    file.write_all(b"before\nneedle\nafter\n").unwrap();
    file.flush().unwrap();
    std::fs::write(root.path().join("unicode"), "😀".repeat(300)).unwrap();
    let output = run(
        readonly(root.path()),
        &[
            (
                "big",
                "grep",
                json!({"pattern":"needle","path":"large","context":1}),
            ),
            ("long", "grep", json!({"pattern":"😀","path":"unicode"})),
        ],
    )
    .await;
    assert_eq!(
        output.results[0].content,
        "large-17001- before\nlarge:17002: needle\nlarge-17003- after"
    );
    assert!(
        output.results[1]
            .content
            .starts_with(&format!("unicode:1: {}... [truncated]", "😀".repeat(250)))
    );
    assert_eq!(output.details["long"]["linesTruncated"], true);
}

#[tokio::test]
async fn find_anchors_path_globs_preserves_smart_case_and_respects_ignores_outside_git() {
    let parent = tempfile::tempdir().unwrap();
    let root = parent.path().join("UPPER[workspace]");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("pkg/src")).unwrap();
    std::fs::write(root.join(".gitignore"), "ignored.rs\n").unwrap();
    for name in [
        "src/A.RS",
        "src/b.rs",
        "pkg/src/c.rs",
        ".hidden.rs",
        "ignored.rs",
    ] {
        std::fs::write(root.join(name), "").unwrap();
    }
    let output = run(
        readonly(&root),
        &[
            ("relative", "find", json!({"pattern":"./src/*.rs"})),
            ("recursive", "find", json!({"pattern":"**/src/*.rs"})),
            ("basename", "find", json!({"pattern":"*.rs"})),
            ("case", "find", json!({"pattern":"*.RS"})),
            ("none", "find", json!({"pattern":"*.nothing"})),
        ],
    )
    .await;
    assert_eq!(lines(&output.results[0].content), ["src/A.RS", "src/b.rs"]);
    assert_eq!(
        lines(&output.results[1].content),
        ["pkg/src/c.rs", "src/A.RS", "src/b.rs"]
    );
    assert_eq!(
        lines(&output.results[2].content),
        [".hidden.rs", "pkg/src/c.rs", "src/A.RS", "src/b.rs"]
    );
    assert_eq!(output.results[3].content, "src/A.RS");
    assert_eq!(output.results[4].content, "No files found matching pattern");
}

#[tokio::test]
async fn find_and_ls_distinguish_exact_pages_from_more_results() {
    let root = tempfile::tempdir().unwrap();
    for name in ["a.rs", "B.rs", ".hidden"] {
        std::fs::write(root.path().join(name), "").unwrap();
    }
    std::fs::create_dir(root.path().join("sub")).unwrap();
    let output = run(
        readonly(root.path()),
        &[
            ("find_exact", "find", json!({"pattern":"*.rs","limit":2})),
            ("find_more", "find", json!({"pattern":"*.rs","limit":1.8})),
            ("ls_exact", "ls", json!({"limit":4})),
            ("ls_more", "ls", json!({"limit":0})),
            ("empty", "ls", json!({"path":"sub"})),
        ],
    )
    .await;
    assert_eq!(lines(&output.results[0].content), ["B.rs", "a.rs"]);
    assert!(!output.details.contains_key("find_exact"));
    assert_eq!(output.details["find_more"]["resultLimitReached"], 1);
    assert_eq!(output.results[2].content, ".hidden\na.rs\nB.rs\nsub/");
    assert!(!output.details.contains_key("ls_exact"));
    assert_eq!(output.details["ls_more"]["entryLimitReached"], 1);
    assert_eq!(output.results[4].content, "(empty directory)");
}

#[tokio::test]
async fn search_outputs_keep_complete_rows_under_the_configured_byte_budget() {
    let root = tempfile::tempdir().unwrap();
    for i in 0..20 {
        std::fs::write(
            root.path()
                .join(format!("file-{i:02}-{}.rs", "汉".repeat(10))),
            "needle\n",
        )
        .unwrap();
    }
    let mut settings = readonly(root.path());
    settings.max_output_bytes = 256;
    let output = run(
        settings,
        &[
            ("grep", "grep", json!({"pattern":"needle","limit":20})),
            ("find", "find", json!({"pattern":"*.rs","limit":20})),
            ("ls", "ls", json!({"limit":20})),
        ],
    )
    .await;
    for (name, result) in ["grep", "find", "ls"].into_iter().zip(&output.results) {
        assert!(!result.is_error);
        assert_eq!(output.details[name]["truncation"]["truncated"], true);
        assert_eq!(output.details[name]["truncation"]["totalLines"], 20);
        let prefix = result.content.split("\n\n[").next().unwrap();
        assert!(prefix.len() <= 256);
        assert!(
            prefix
                .lines()
                .all(|line| line.ends_with(".rs") || line.ends_with(": needle"))
        );
    }
}

#[tokio::test]
async fn invalid_paths_patterns_and_missing_executables_become_tool_errors() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("file"), "needle\n").unwrap();
    let output = run(
        readonly(root.path()),
        &[
            ("regex", "grep", json!({"pattern":"["})),
            ("glob", "find", json!({"pattern":"["})),
            ("path", "grep", json!({"pattern":"needle","path":"missing"})),
            ("directory", "ls", json!({"path":"file"})),
            ("unknown", "ls", json!({"unexpected":true})),
        ],
    )
    .await;
    assert!(output.results.iter().all(|r| r.is_error));
    let mut settings = readonly(root.path());
    settings
        .builtin_tools
        .retain(|tool| !matches!(tool, BuiltinTool::Grep | BuiltinTool::Find));
    let mut extension = Extension::new("missing-executables");
    extension.tools.push(RegisteredTool::new(
        GrepTool::new(root.path().into(), 256).with_executable(root.path().join("no-rg")),
    ));
    extension.tools.push(RegisteredTool::new(
        FindTool::new(root.path().into(), 256).with_executable(root.path().join("no-fd")),
    ));
    settings.extensions.push(extension);
    let output = run(
        settings,
        &[
            ("rg", "grep", json!({"pattern":"needle"})),
            ("fd", "find", json!({"pattern":"*"})),
        ],
    )
    .await;
    assert!(
        output
            .results
            .iter()
            .all(|r| r.is_error && r.content.contains("install it"))
    );
}

#[cfg(unix)]
fn script(path: &Path, source: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, source).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn grep_and_find_reap_their_processes_before_a_cancelled_run_settles() {
    for name in ["grep", "find"] {
        let root = tempfile::tempdir().unwrap();
        let executable = root.path().join("slow-search");
        script(
            &executable,
            "#!/bin/sh\necho $$ > child.pid\nexec sleep 30\n",
        );
        let mut settings = readonly(root.path());
        settings.builtin_tools.clear();
        let mut extension = Extension::new("slow");
        let tool: RegisteredTool = if name == "grep" {
            RegisteredTool::new(GrepTool::new(root.path().into(), 256).with_executable(executable))
        } else {
            RegisteredTool::new(FindTool::new(root.path().into(), 256).with_executable(executable))
        };
        extension.tools.push(tool);
        settings.extensions.push(extension);
        let (client, model, _) =
            scripted_client(vec![response(&[("slow", name, json!({"pattern":"x"}))])]);
        let session = Fixture::new(client, model, settings).await.unwrap();
        let handle = session.control_handle();
        let run = handle
            .submit(PromptInput { text: "go".into() })
            .await
            .unwrap();
        let pid = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(pid) = tokio::fs::read_to_string(root.path().join("child.pid")).await {
                    break pid.trim().to_owned();
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        handle.cancel(run).await.unwrap();
        let result = tokio::time::timeout(Duration::from_secs(5), handle.wait(run))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result.outcome, RunOutcome::Cancelled);
        assert!(
            !std::process::Command::new("/bin/kill")
                .args(["-0", &pid])
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap()
                .success(),
            "{name} left its child alive"
        );
        session.close().await.unwrap();
    }
}

#[cfg(unix)]
#[tokio::test]
async fn grep_ignores_host_config_and_treats_shell_syntax_as_literal_data() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("input"), "$(touch injected)\n").unwrap();
    std::fs::write(
        root.path().join("rg-config"),
        "--glob\n!input\n--fixed-strings\n",
    )
    .unwrap();
    let real_rg = std::process::Command::new("/bin/sh")
        .args(["-c", "command -v rg"])
        .output()
        .unwrap();
    assert!(
        real_rg.status.success(),
        "install ripgrep before running search contracts"
    );
    let executable = root.path().join("configured-rg");
    // Set the environment only in this child, so concurrent tests are unaffected.
    script(
        &executable,
        &format!(
            "#!/usr/bin/env python3\nimport os,sys\nos.environ['RIPGREP_CONFIG_PATH']={}\nos.execv({},[{}]+sys.argv[1:])\n",
            serde_json::to_string(&root.path().join("rg-config")).unwrap(),
            serde_json::to_string(String::from_utf8_lossy(&real_rg.stdout).trim()).unwrap(),
            serde_json::to_string(String::from_utf8_lossy(&real_rg.stdout).trim()).unwrap()
        ),
    );
    let mut settings = readonly(root.path());
    settings.builtin_tools.retain(|t| *t != BuiltinTool::Grep);
    let mut extension = Extension::new("configured");
    extension.tools.push(RegisteredTool::new(
        GrepTool::new(root.path().into(), 4096).with_executable(executable),
    ));
    settings.extensions.push(extension);
    let output = run(
        settings,
        &[(
            "1",
            "grep",
            json!({"pattern":"$(touch injected)","literal":true,"path":"input"}),
        )],
    )
    .await;
    assert_eq!(output.results[0].content, "input:1: $(touch injected)");
    assert!(!root.path().join("injected").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn symlinked_search_roots_and_non_utf8_ripgrep_fields_are_readable() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("actual")).unwrap();
    std::fs::write(root.path().join("actual/input.rs"), b"needle\xff\n").unwrap();
    symlink(root.path().join("actual"), root.path().join("alias")).unwrap();
    symlink(root.path().join("missing"), root.path().join("broken")).unwrap();
    let output = run(
        readonly(root.path()),
        &[
            (
                "g",
                "grep",
                json!({"pattern":"needle","path":"alias","glob":"./*.rs"}),
            ),
            ("f", "find", json!({"pattern":"*.rs","path":"alias"})),
            ("l", "ls", json!({})),
        ],
    )
    .await;
    assert_eq!(output.results[0].content, "input.rs:1: needle�");
    assert_eq!(output.results[1].content, "input.rs");
    assert_eq!(output.results[2].content, "actual/\nalias/");
}

#[tokio::test]
async fn find_preserves_nested_repository_ignore_boundaries() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join(".git")).unwrap();
    std::fs::write(root.path().join(".gitignore"), "*.rs\n").unwrap();
    std::fs::write(root.path().join("ignored.rs"), "").unwrap();
    std::fs::create_dir_all(root.path().join("nested/.git")).unwrap();
    std::fs::write(root.path().join("nested/visible.rs"), "").unwrap();
    let output = run(
        readonly(root.path()),
        &[("1", "find", json!({"pattern":"*.rs"}))],
    )
    .await;
    assert_eq!(output.results[0].content, "nested/visible.rs");
}

#[tokio::test]
async fn oversized_ripgrep_records_fail_without_hanging_the_child() {
    use std::io::Write;
    let root = tempfile::tempdir().unwrap();
    let mut file = std::fs::File::create(root.path().join("huge-line")).unwrap();
    file.write_all(b"needle").unwrap();
    file.write_all(&vec![b'x'; 17 * 1024 * 1024]).unwrap();
    let output = tokio::time::timeout(
        Duration::from_secs(5),
        run(
            readonly(root.path()),
            &[("1", "grep", json!({"pattern":"needle","path":"huge-line"}))],
        ),
    )
    .await
    .unwrap();
    assert!(output.results[0].is_error);
    assert!(output.results[0].content.contains("record exceeds 16 MiB"));
}

fn unrestricted_workspace(cwd: impl Into<std::path::PathBuf>) -> rpi_harness::WorkspaceOptions {
    let mut options = rpi_harness::WorkspaceOptions::new(cwd);
    options.permissions.mode = rpi_harness::ApprovalMode::AutoApprove;
    options
}
