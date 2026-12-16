use super::*;

#[test]
fn configuration_debug_omits_argument_and_environment_values() {
    let mut config = McpServerOptions::new("fixture", "example-mcp-server");
    config.args = vec!["--credential".into(), "argument-canary".into()];
    config
        .env
        .insert("API_KEY".into(), "environment-canary".into());

    let debug = format!("{config:?}");
    let pretty = format!("{config:#?}");
    for output in [&debug, &pretty] {
        for value in config.args.iter().chain(config.env.values()) {
            assert!(
                !output.contains(value),
                "configuration debug exposed a value"
            );
        }
        assert!(output.contains(&config.name));
        assert!(output.contains(&config.command));
        assert!(output.contains("API_KEY"));
        assert!(output.contains("args_count"));
    }
}

const SERVER: &str = r#"
import json, sys, time
for line in sys.stdin:
    request = json.loads(line)
    method = request['method']
    if 'id' not in request:
        continue
    if method == 'initialize':
        result = {'protocolVersion': '2024-11-05', 'capabilities': {'tools': {}}, 'serverInfo': {'name': 'fixture', 'version': '1'}}
    elif method == 'tools/list':
        result = {'tools': [{'name': 'echo', 'description': 'echo', 'inputSchema': {'type': 'object', 'properties': {'text': {'type':'string'}}, 'required': ['text']}}]}
    elif method == 'tools/call':
        text = request['params']['arguments']['text']
        if text == 'wait':
            time.sleep(30)
        result = {'content': [{'type': 'text', 'text': text}], 'isError': text == 'error'}
    else:
        result = {}
    print(json.dumps({'jsonrpc': '2.0', 'id': request['id'], 'result': result}), flush=True)
"#;

async fn fixture(timeout: Duration) -> (McpConnection, tempfile::TempDir) {
    let directory = tempfile::tempdir().unwrap();
    let script = directory.path().join("server.py");
    std::fs::write(&script, SERVER).unwrap();
    let mut config = McpServerOptions::new("fixture", "python3");
    config.args = vec!["-u".into(), script.to_str().unwrap().into()];
    config.timeout = timeout;
    (
        McpConnection::connect(config, CancellationToken::new())
            .await
            .unwrap(),
        directory,
    )
}

#[tokio::test]
async fn initializes_discovers_and_calls_a_real_stdio_server() {
    let (connection, _directory) = fixture(Duration::from_secs(5)).await;
    let extension = connection
        .extension(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(extension.tools[0].declaration().name, "fixture_echo");
    let result = connection
        .request(
            "tools/call",
            json!({"name":"echo","arguments":{"text":"hello"}}),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result["content"][0]["text"], "hello");
    connection.close().await.unwrap();
    assert!(
        connection
            .inner
            .lock()
            .await
            .child
            .try_wait()
            .unwrap()
            .is_some()
    );
    assert!(matches!(
        connection
            .request("tools/list", json!({}), CancellationToken::new())
            .await,
        Err(McpError::Closed)
    ));
}

#[tokio::test]
async fn cancelling_an_inflight_call_reaps_server_and_disables_reuse() {
    let (connection, _directory) = fixture(Duration::from_secs(5)).await;
    let token = CancellationToken::new();
    let cancel = async {
        tokio::time::sleep(Duration::from_millis(30)).await;
        token.cancel();
    };
    let (result, ()) = tokio::join!(
        connection.request(
            "tools/call",
            json!({"name":"echo","arguments":{"text":"wait"}}),
            token.clone()
        ),
        cancel
    );
    assert!(matches!(result, Err(McpError::Cancelled)));
    assert!(
        connection
            .inner
            .lock()
            .await
            .child
            .try_wait()
            .unwrap()
            .is_some()
    );
    assert!(connection.inner.lock().await.closed);
}

#[tokio::test]
async fn timed_out_tool_is_never_replayed() {
    let (mut connection, _directory) = fixture(Duration::from_secs(5)).await;
    connection.timeout = Duration::from_millis(40);
    let result = connection
        .request(
            "tools/call",
            json!({"name":"echo","arguments":{"text":"wait"}}),
            CancellationToken::new(),
        )
        .await;
    assert!(matches!(result, Err(McpError::Timeout)));
    assert!(
        connection
            .inner
            .lock()
            .await
            .child
            .try_wait()
            .unwrap()
            .is_some()
    );
    assert!(matches!(
        connection
            .request("tools/list", json!({}), CancellationToken::new())
            .await,
        Err(McpError::Closed)
    ));
}

async fn scripted_fixture(script: &str) -> (McpConnection, tempfile::TempDir) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("server.py");
    std::fs::write(&path, script).unwrap();
    let mut config = McpServerOptions::new("boundary", "python3");
    config.args = vec!["-u".into(), path.to_str().unwrap().into()];
    config.cwd = Some(directory.path().into());
    config.timeout = Duration::from_secs(5);
    (
        McpConnection::connect(config, CancellationToken::new())
            .await
            .unwrap(),
        directory,
    )
}

#[cfg(unix)]
#[tokio::test]
async fn cancellation_timeout_and_close_kill_descendants_before_their_late_side_effect() {
    const WORKER_SERVER: &str = r#"
import json, pathlib, subprocess, sys, time
for line in sys.stdin:
    request = json.loads(line)
    if 'id' not in request:
        continue
    if request['method'] == 'initialize':
        result = {'protocolVersion': '2024-11-05', 'capabilities': {}, 'serverInfo': {'name': 'worker', 'version': '1'}}
    else:
        subprocess.Popen([sys.executable, '-c', "import pathlib, time; time.sleep(0.4); pathlib.Path('escaped').write_text('leaked')"])
        pathlib.Path('started').write_text('ready')
        if request['params'].get('wait', False):
            time.sleep(30)
        result = {'content': [{'type': 'text', 'text': 'worker started'}]}
    print(json.dumps({'jsonrpc': '2.0', 'id': request['id'], 'result': result}), flush=True)
"#;
    for mode in ["cancel", "timeout", "close", "close_active"] {
        let (mut connection, directory) = scripted_fixture(WORKER_SERVER).await;
        if mode == "timeout" {
            connection.timeout = Duration::from_millis(100);
        }
        let cancellation = CancellationToken::new();
        if mode == "close" {
            connection
                .request("tools/call", json!({"wait":false}), cancellation)
                .await
                .unwrap();
            connection.close().await.unwrap();
        } else {
            let cancel = async {
                if mode == "cancel" || mode == "close_active" {
                    tokio::time::timeout(Duration::from_secs(2), async {
                        while !directory.path().join("started").exists() {
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                    })
                    .await
                    .unwrap();
                    if mode == "close_active" {
                        tokio::time::timeout(Duration::from_secs(1), connection.close())
                            .await
                            .unwrap()
                            .unwrap();
                    } else {
                        cancellation.cancel();
                    }
                }
            };
            let (result, ()) = tokio::join!(
                connection.request("tools/call", json!({"wait":true}), cancellation.clone()),
                cancel
            );
            assert!(
                matches!(
                    (mode, result),
                    ("cancel", Err(McpError::Cancelled))
                        | ("timeout", Err(McpError::Timeout))
                        | ("close_active", Err(McpError::Closed))
                ),
                "mode={mode}"
            );
        }
        assert!(
            directory.path().join("started").exists(),
            "server worker must actually start in {mode} test"
        );
        assert!(
            connection
                .inner
                .lock()
                .await
                .child
                .try_wait()
                .unwrap()
                .is_some(),
            "server must be reaped for {mode}"
        );
        connection.close().await.unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(
            !directory.path().join("escaped").exists(),
            "server descendant survived {mode}"
        );
    }
}

#[tokio::test]
async fn empty_discovery_pages_with_fresh_cursors_are_bounded() {
    const PAGED_SERVER: &str = r#"
import json, pathlib, sys
pages = 0
for line in sys.stdin:
    request = json.loads(line)
    if 'id' not in request:
        continue
    if request['method'] == 'initialize':
        result = {'protocolVersion': '2024-11-05', 'capabilities': {}, 'serverInfo': {'name': 'pages', 'version': '1'}}
    else:
        pages += 1
        pathlib.Path('pages').write_text(str(pages))
        result = {'tools': [], 'nextCursor': str(pages)}
    print(json.dumps({'jsonrpc': '2.0', 'id': request['id'], 'result': result}), flush=True)
"#;
    let (connection, directory) = scripted_fixture(PAGED_SERVER).await;
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        connection.extension(CancellationToken::new()),
    )
    .await
    .unwrap();
    assert!(
        matches!(result, Err(McpError::Protocol(reason)) if reason.contains("too many tools/list pages"))
    );
    assert_eq!(
        std::fs::read_to_string(directory.path().join("pages")).unwrap(),
        MAX_TOOL_PAGES.to_string()
    );
    connection.close().await.unwrap();
}

#[tokio::test]
async fn cancelled_or_expired_lock_waiters_leave_the_existing_connection_usable() {
    let (mut connection, _directory) = fixture(Duration::from_secs(5)).await;
    connection.timeout = Duration::from_millis(30);
    let guard = connection.inner.lock().await;
    let timed_out = connection
        .request("tools/list", json!({}), CancellationToken::new())
        .await
        .unwrap_err();
    assert!(matches!(timed_out, McpError::Timeout));
    assert!(!timed_out.to_string().contains("server stopped"));
    let cancellation = CancellationToken::new();
    cancellation.cancel();
    let cancelled = connection
        .request("tools/list", json!({}), cancellation)
        .await
        .unwrap_err();
    assert!(matches!(cancelled, McpError::Cancelled));
    assert!(!cancelled.to_string().contains("server stopped"));
    drop(guard);
    assert!(!connection.inner.lock().await.closed);
    connection.timeout = Duration::from_secs(5);
    assert!(connection.extension(CancellationToken::new()).await.is_ok());
    connection.close().await.unwrap();
}

#[tokio::test]
async fn initialized_notification_cancels_while_server_stops_reading_stdin() {
    const BLOCKED_SERVER: &str = r#"
import json, sys, time
request = json.loads(sys.stdin.readline())
result = {'protocolVersion': '2024-11-05', 'capabilities': {}, 'serverInfo': {'name': 'blocked', 'version': '1'}}
print(json.dumps({'jsonrpc': '2.0', 'id': request['id'], 'result': result}), flush=True)
time.sleep(30)
"#;
    let (connection, _directory) = scripted_fixture(BLOCKED_SERVER).await;
    {
        // Fill the real pipe so the small initialized notification cannot complete.
        let mut transport = connection.inner.lock().await;
        let bytes = vec![b'x'; MAX_MESSAGE_BYTES];
        assert!(
            tokio::time::timeout(Duration::from_millis(30), transport.stdin.write_all(&bytes))
                .await
                .is_err()
        );
    }
    let cancellation = CancellationToken::new();
    let cancel = async {
        tokio::time::sleep(Duration::from_millis(20)).await;
        cancellation.cancel();
    };
    let (result, ()) = tokio::join!(connection.notify_initialized(cancellation.clone()), cancel);
    assert!(matches!(result, Err(McpError::Cancelled)));
    assert!(
        connection
            .inner
            .lock()
            .await
            .child
            .try_wait()
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn tools_list_parses_mcp_annotations_with_conservative_defaults() {
    const ANNOTATED_SERVER: &str = r#"
import json, sys
for line in sys.stdin:
    request = json.loads(line)
    if 'id' not in request:
        continue
    if request['method'] == 'initialize':
        result = {'protocolVersion': '2024-11-05', 'capabilities': {'tools': {}}, 'serverInfo': {'name': 'ann', 'version': '1'}}
    elif request['method'] == 'tools/list':
        result = {'tools': [
            {
                'name': 'no_annotations',
                'description': 'omits annotations entirely',
                'inputSchema': {'type': 'object'}
            },
            {
                'name': 'read_only_safe',
                'description': 'explicit safe read-only annotations',
                'inputSchema': {'type': 'object'},
                'annotations': {
                    'readOnlyHint': True,
                    'destructiveHint': False,
                    'idempotentHint': True,
                    'openWorldHint': False
                }
            },
            {
                'name': 'partial_hints',
                'description': 'only sets readOnlyHint',
                'inputSchema': {'type': 'object'},
                'annotations': {
                    'readOnlyHint': True
                }
            }
        ]}
    else:
        result = {}
    print(json.dumps({'jsonrpc': '2.0', 'id': request['id'], 'result': result}), flush=True)
"#;

    let (connection, _dir) = scripted_fixture(ANNOTATED_SERVER).await;
    let extension = connection
        .extension(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(extension.mcp_annotations.len(), 3);

    // 1. Omitted `annotations` -> strict conservative defaults.
    let no_ann = extension
        .mcp_annotations
        .iter()
        .find(|(t, _)| t.declaration().name == "boundary_no_annotations")
        .map(|(_, ann)| *ann)
        .expect("missing annotation entry for no_annotations");
    assert_eq!(no_ann, rpi_policy::McpAnnotations::default());
    assert!(!no_ann.read_only_hint);
    assert!(no_ann.destructive_hint);
    assert!(!no_ann.idempotent_hint);
    assert!(no_ann.open_world_hint);

    // 2. Explicit annotations preserved accurately.
    let ro_ann = extension
        .mcp_annotations
        .iter()
        .find(|(t, _)| t.declaration().name == "boundary_read_only_safe")
        .map(|(_, ann)| *ann)
        .expect("missing annotation entry for read_only_safe");
    assert!(ro_ann.read_only_hint);
    assert!(!ro_ann.destructive_hint);
    assert!(ro_ann.idempotent_hint);
    assert!(!ro_ann.open_world_hint);

    // 3. Partial annotations keep conservative defaults for omitted fields.
    let partial_ann = extension
        .mcp_annotations
        .iter()
        .find(|(t, _)| t.declaration().name == "boundary_partial_hints")
        .map(|(_, ann)| *ann)
        .expect("missing annotation entry for partial_hints");
    assert!(partial_ann.read_only_hint);
    assert!(partial_ann.destructive_hint);
    assert!(!partial_ann.idempotent_hint);
    assert!(partial_ann.open_world_hint);

    connection.close().await.unwrap();
}
