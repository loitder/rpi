//! Black-box integration tests for the orthogonal `rpi` CLI entrypoints.

use rpi_protocol::{
    CloseSessionResponse, DeleteSessionResponse, ListPage, ServerEvent, ServerEventPayload, Session,
};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::Duration,
};

fn binary() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rpi"));
    // Isolate tests from ambient developer environment variables and `~/.rpi/config.toml`.
    cmd.env_remove("RPI_SERVER")
        .env_remove("RPI_SERVER_TOKEN")
        .env_remove("RPI_CONFIG")
        .env("RPI_HOME", "/nonexistent-rpi-test-home");
    cmd
}

fn binary_with_home(rpi_home: &Path) -> Command {
    let mut cmd = binary();
    cmd.env("RPI_HOME", rpi_home);
    cmd
}

fn write_host_config_toml(rpi_home: &Path, base_url: &str) {
    std::fs::create_dir_all(rpi_home).unwrap();
    std::fs::write(
        rpi_home.join("config.toml"),
        format!(
            r#"
model = "local/fixture"

[providers.local]
api = "openai-chat"
base_url = "{base_url}"
models = ["fixture"]
max_tokens = 128

[permissions]
mode = "auto"
"#
        ),
    )
    .unwrap();
}

fn spawn_mock_llm(responses: Vec<Value>) -> (String, thread::JoinHandle<Vec<Value>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        for response in responses {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let mut bytes = Vec::new();
            loop {
                let mut chunk = [0; 4096];
                let n = socket.read(&mut chunk).unwrap();
                assert_ne!(n, 0, "client closed before sending request");
                bytes.extend_from_slice(&chunk[..n]);
                if let Some(end) = bytes.windows(4).position(|s| s == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&bytes[..end]).to_lowercase();
                    let size: usize = headers
                        .lines()
                        .find_map(|s| s.strip_prefix("content-length: "))
                        .unwrap()
                        .parse()
                        .unwrap();
                    if bytes.len() >= end + 4 + size {
                        requests
                            .push(serde_json::from_slice(&bytes[end + 4..end + 4 + size]).unwrap());
                        break;
                    }
                }
            }
            let body = format!("data: {response}\n\ndata: [DONE]\n\n");
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
        requests
    });
    (base_url, handle)
}

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_rpi_serve(
    root: &Path,
    rpi_home: &Path,
    listen: &str,
    token: &str,
) -> (ChildGuard, String) {
    let mut child = binary_with_home(rpi_home)
        .args([
            "serve",
            "--cwd",
            root.to_str().unwrap(),
            "--listen",
            listen,
            "--token",
            token,
            "--allow-full-access",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let stderr = child.stderr.take().unwrap();
    let mut reader = BufReader::new(stderr);
    let mut line = String::new();
    let addr = loop {
        line.clear();
        let n = reader.read_line(&mut line).unwrap();
        assert_ne!(n, 0, "rpi serve exited before printing listening address");
        if let Some(rest) = line.trim().strip_prefix("rpi-server listening on ") {
            break rest.to_owned();
        }
    };
    // Drain stderr on a background thread so the child never blocks on a full pipe.
    thread::spawn(move || {
        let mut sink = Vec::new();
        let _ = reader.read_to_end(&mut sink);
    });
    (ChildGuard(child), addr)
}

#[test]
fn help_version_legacy_flags_and_nonterminal_tui_behavior() {
    let root = tempfile::tempdir().unwrap();
    for flag in ["--help", "--version"] {
        let output = binary()
            .arg(flag)
            .current_dir(root.path())
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(output.stderr.is_empty());
    }

    for args in [
        vec!["--continue"],
        vec!["-r", "ses_01"],
        vec!["--server", "http://127.0.0.1:4096"],
        vec!["--approval", "auto"],
        vec!["--tui"],
        vec!["-p", "task"],
        vec!["--print", "task"],
        vec!["--api", "openai-chat"],
        vec!["--base-url", "http://127.0.0.1:8000/v1"],
        vec!["--max-tokens", "128"],
        vec!["--model-retries", "1"],
        vec!["--bash-timeout", "10"],
        vec!["--tools", "read"],
        vec!["run", "--continue", "hi"],
        vec!["run", "--server", "http://127.0.0.1:4096", "hi"],
        vec!["run", "--approval", "full-access", "hi"],
        vec!["attach", "http://127.0.0.1:4096", "ses_01", "--new"],
        vec!["config"],
        vec!["policy", "inspect"],
    ] {
        let output = binary()
            .args(&args)
            .current_dir(root.path())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "args: {args:?}");
        assert!(output.stdout.is_empty());
    }

    // Default `rpi` without a terminal fails cleanly without creating `.rpi/`.
    let output = binary().current_dir(root.path()).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("requires a terminal"));
    assert!(!root.path().join(".rpi").exists());
}

#[test]
fn serve_openapi_exports_valid_contract_offline() {
    let root = tempfile::tempdir().unwrap();
    let out_file = root.path().join("openapi.json");
    let output = binary()
        .args(["serve", "openapi", "--out", out_file.to_str().unwrap()])
        .current_dir(root.path())
        .output()
        .unwrap();
    assert!(output.status.success());
    let doc: Value = serde_json::from_str(&std::fs::read_to_string(&out_file).unwrap()).unwrap();
    assert_eq!(doc["openapi"], "3.1.0");
    assert!(doc["paths"]["/v1/sessions/{sessionId}/skills/{name}/expand"].is_object());
}

#[test]
fn embedded_run_supports_arg_piped_stdin_dash_json_and_approval_policies() {
    let root = tempfile::tempdir().unwrap();
    let (base_url, mock) = spawn_mock_llm(vec![
        // 1. Positional arg prompt
        json!({"choices":[{"index":0,"delta":{"content":"ARG_OK"},"finish_reason":"stop"}]}),
        // 2. Piped stdin prompt
        json!({"choices":[{"index":0,"delta":{"content":"PIPE_OK"},"finish_reason":"stop"}]}),
        // 3. Explicit `-` stdin prompt + `--json`
        json!({"choices":[{"index":0,"delta":{"content":"JSON_OK"},"finish_reason":"stop"}]}),
        // 4. Fail-closed write tool attempt (denied under default `read_only` for `rpi run`)
        json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"w1","type":"function","function":{"name":"write","arguments":"{\"path\":\"denied.txt\",\"content\":\"nope\"}"}}]},"finish_reason":"tool_calls"}]}),
        json!({"choices":[{"index":0,"delta":{"content":"WRITE_DENIED"},"finish_reason":"stop"}]}),
        // 5. `--approval full-access` allows write tool
        json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"w2","type":"function","function":{"name":"write","arguments":"{\"path\":\"allowed.txt\",\"content\":\"yes\"}"}}]},"finish_reason":"tool_calls"}]}),
        json!({"choices":[{"index":0,"delta":{"content":"WRITE_ALLOWED"},"finish_reason":"stop"}]}),
    ]);
    let rpi_home = tempfile::tempdir().unwrap();
    write_host_config_toml(rpi_home.path(), &base_url);

    // 1. Positional arg (`--embedded`)
    let out1 = binary_with_home(rpi_home.path())
        .args([
            "run",
            "--embedded",
            "-C",
            root.path().to_str().unwrap(),
            "say arg ok",
        ])
        .output()
        .unwrap();
    assert!(
        out1.status.success(),
        "{}",
        String::from_utf8_lossy(&out1.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out1.stdout).trim(), "ARG_OK");
    // Sessions must persist under `$RPI_HOME/sessions`, never inside the workspace `.rpi/sessions`,
    // and `--embedded` must not spawn a background daemon.
    assert!(!root.path().join(".rpi/sessions").exists());
    assert!(rpi_home.path().join("sessions").is_dir());
    assert!(!rpi_home.path().join("run/rpi.sock").exists());

    // 2. Piped stdin (`--embedded`)
    let mut child2 = binary_with_home(rpi_home.path())
        .args(["run", "--embedded", "-C", root.path().to_str().unwrap()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child2
        .stdin
        .take()
        .unwrap()
        .write_all(b"from piped stdin")
        .unwrap();
    let out2 = child2.wait_with_output().unwrap();
    assert!(
        out2.status.success(),
        "{}",
        String::from_utf8_lossy(&out2.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out2.stdout).trim(), "PIPE_OK");

    // 3. Explicit `-` + `--json` (every line must deserialize directly as `rpi_protocol::ServerEvent`)
    let mut child3 = binary_with_home(rpi_home.path())
        .args([
            "run",
            "--embedded",
            "-C",
            root.path().to_str().unwrap(),
            "--json",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child3
        .stdin
        .take()
        .unwrap()
        .write_all(b"from dash stdin")
        .unwrap();
    let out3 = child3.wait_with_output().unwrap();
    assert!(
        out3.status.success(),
        "{}",
        String::from_utf8_lossy(&out3.stderr)
    );
    let stdout3 = String::from_utf8_lossy(&out3.stdout);
    let events: Vec<ServerEvent> = stdout3
        .lines()
        .map(|line| {
            serde_json::from_str::<ServerEvent>(line)
                .unwrap_or_else(|err| panic!("line is not a valid raw ServerEvent: {err}\n{line}"))
        })
        .collect();
    assert!(
        events
            .iter()
            .any(|e| matches!(e.payload, ServerEventPayload::StreamConnected { .. })),
        "missing stream.connected"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e.payload, ServerEventPayload::RunCompleted { .. })),
        "missing run.completed"
    );

    // 4. Fail-closed write tool rejection
    let out4 = binary_with_home(rpi_home.path())
        .args([
            "run",
            "--embedded",
            "-C",
            root.path().to_str().unwrap(),
            "-v",
            "try writing denied.txt",
        ])
        .output()
        .unwrap();
    assert!(
        out4.status.success(),
        "{}",
        String::from_utf8_lossy(&out4.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out4.stdout).trim(), "WRITE_DENIED");
    assert!(!root.path().join("denied.txt").exists());
    assert!(String::from_utf8_lossy(&out4.stderr).contains("[write] failed"));

    // 5. Explicit `--mode full-access`
    let out5 = binary_with_home(rpi_home.path())
        .args([
            "run",
            "--embedded",
            "-C",
            root.path().to_str().unwrap(),
            "--mode",
            "full-access",
            "write allowed.txt",
        ])
        .output()
        .unwrap();
    assert!(
        out5.status.success(),
        "{}",
        String::from_utf8_lossy(&out5.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out5.stdout).trim(),
        "WRITE_ALLOWED"
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("allowed.txt")).unwrap(),
        "yes"
    );

    let requests = mock.join().unwrap();
    assert_eq!(requests.len(), 7);
}

fn exercise_remote_server_and_session_commands(root: &Path, listen: &str) {
    let token = "secret-bearer-token";
    let (base_url, mock) = spawn_mock_llm(vec![
        json!({"choices":[{"index":0,"delta":{"content":"FIRST_TURN"},"finish_reason":"stop"}]}),
        json!({"choices":[{"index":0,"delta":{"content":"CONTINUED_TURN"},"finish_reason":"stop"}]}),
    ]);
    let rpi_home = tempfile::tempdir().unwrap();
    write_host_config_toml(rpi_home.path(), &base_url);

    let (_server, endpoint) = spawn_rpi_serve(root, rpi_home.path(), listen, token);

    // 1. Missing token is rejected
    let unauth = binary()
        .args([
            "run",
            "--attach",
            &endpoint,
            "-C",
            root.to_str().unwrap(),
            "should fail",
        ])
        .output()
        .unwrap();
    assert_eq!(unauth.status.code(), Some(1));

    // 2. Authenticated `rpi run --attach` creates a session
    let first = binary()
        .args([
            "run",
            "--attach",
            &endpoint,
            "--token",
            token,
            "-C",
            root.to_str().unwrap(),
            "hello remote",
        ])
        .output()
        .unwrap();
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&first.stdout).trim(), "FIRST_TURN");

    // 3. `rpi session --attach ... ls --json` defaults to current cwd (empty when invoked from
    // another directory), whereas `-C <root>` or `-g/--global` returns the created session with
    // its auto-derived title.
    let ls_other_cwd = binary()
        .args([
            "session", "--attach", &endpoint, "--token", token, "ls", "--json",
        ])
        .output()
        .unwrap();
    assert!(ls_other_cwd.status.success());
    let other_page: ListPage<Session> = serde_json::from_slice(&ls_other_cwd.stdout).unwrap();
    assert!(other_page.data.is_empty());

    let ls = binary()
        .args([
            "session",
            "--attach",
            &endpoint,
            "--token",
            token,
            "-C",
            root.to_str().unwrap(),
            "ls",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        ls.status.success(),
        "{}",
        String::from_utf8_lossy(&ls.stderr)
    );
    let page: ListPage<Session> = serde_json::from_slice(&ls.stdout).unwrap();
    assert_eq!(page.data.len(), 1);
    assert_eq!(page.data[0].title.as_deref(), Some("hello remote"));
    let session_id = page.data[0].id.clone();

    let ls_global = binary()
        .args([
            "session", "--attach", &endpoint, "--token", token, "ls", "-g", "--json",
        ])
        .output()
        .unwrap();
    assert!(ls_global.status.success());
    let global_page: ListPage<Session> = serde_json::from_slice(&ls_global.stdout).unwrap();
    assert_eq!(global_page.data.len(), 1);
    assert_eq!(global_page.data[0].id, session_id);

    // 4. Explicit `--resume <SESSION_ID>` continues that exact session
    let second = binary()
        .args([
            "run",
            "--attach",
            &endpoint,
            "--token",
            token,
            "-C",
            root.to_str().unwrap(),
            "--resume",
            session_id.as_str(),
            "follow up remote",
        ])
        .output()
        .unwrap();
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&second.stdout).trim(),
        "CONTINUED_TURN"
    );

    // 5. `rpi session show <id> --json`
    let show = binary()
        .args([
            "session",
            "--attach",
            &endpoint,
            "--token",
            token,
            "show",
            session_id.as_str(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        show.status.success(),
        "{}",
        String::from_utf8_lossy(&show.stderr)
    );
    let shown: Session = serde_json::from_slice(&show.stdout).unwrap();
    assert_eq!(shown.id, session_id);

    // 6. `rpi session fork <id> --title branch-a --json`
    let fork = binary()
        .args([
            "session",
            "--attach",
            &endpoint,
            "--token",
            token,
            "fork",
            session_id.as_str(),
            "--title",
            "branch-a",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        fork.status.success(),
        "{}",
        String::from_utf8_lossy(&fork.stderr)
    );
    let forked: Session = serde_json::from_slice(&fork.stdout).unwrap();
    assert_ne!(forked.id, session_id);
    assert_eq!(forked.origin.parent_session_id(), Some(&session_id));
    assert_eq!(forked.title.as_deref(), Some("branch-a"));

    // 6b. Prefix resolution (`show <short-prefix>`), `export --format markdown`, `gc --dry-run`, `repair --all`
    let short_prefix = &session_id.as_str()[..session_id.as_str().len().saturating_sub(1)];
    let show_prefix = binary()
        .args([
            "session",
            "--attach",
            &endpoint,
            "--token",
            token,
            "show",
            short_prefix,
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        show_prefix.status.success(),
        "{}",
        String::from_utf8_lossy(&show_prefix.stderr)
    );
    let shown_prefix: Session = serde_json::from_slice(&show_prefix.stdout).unwrap();
    assert_eq!(shown_prefix.id, session_id);

    let export_out = binary()
        .args([
            "session",
            "--attach",
            &endpoint,
            "--token",
            token,
            "export",
            short_prefix,
            "--format",
            "markdown",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        export_out.status.success(),
        "{}",
        String::from_utf8_lossy(&export_out.stderr)
    );
    let exported: rpi_protocol::ExportedSession =
        serde_json::from_slice(&export_out.stdout).unwrap();
    assert_eq!(exported.session_id, session_id);
    assert!(exported.content.contains("hello remote"));

    let gc_out = binary()
        .args([
            "session",
            "--attach",
            &endpoint,
            "--token",
            token,
            "gc",
            "--dry-run",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        gc_out.status.success(),
        "{}",
        String::from_utf8_lossy(&gc_out.stderr)
    );
    let gc_report: rpi_protocol::GcReport = serde_json::from_slice(&gc_out.stdout).unwrap();
    assert!(gc_report.dry_run);

    let repair_out = binary()
        .args([
            "session", "--attach", &endpoint, "--token", token, "repair", "--all", "--json",
        ])
        .output()
        .unwrap();
    assert!(
        repair_out.status.success(),
        "{}",
        String::from_utf8_lossy(&repair_out.stderr)
    );
    let repair_report: rpi_protocol::RepairReport =
        serde_json::from_slice(&repair_out.stdout).unwrap();
    assert!(repair_report.scanned >= 2);

    // 7. `rpi session close <id> --json`
    let close = binary()
        .args([
            "session",
            "--attach",
            &endpoint,
            "--token",
            token,
            "close",
            session_id.as_str(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        close.status.success(),
        "{}",
        String::from_utf8_lossy(&close.stderr)
    );
    let closed: CloseSessionResponse = serde_json::from_slice(&close.stdout).unwrap();
    assert_eq!(closed.id, session_id);
    assert!(closed.closed);

    // 8. Offline `rename` / `archive` / `unarchive` work on unloaded sessions after close.
    let rename = binary()
        .args([
            "session",
            "--attach",
            &endpoint,
            "--token",
            token,
            "rename",
            session_id.as_str(),
            "Renamed Remote",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        rename.status.success(),
        "{}",
        String::from_utf8_lossy(&rename.stderr)
    );
    let renamed: Session = serde_json::from_slice(&rename.stdout).unwrap();
    assert_eq!(renamed.title.as_deref(), Some("Renamed Remote"));

    let archive = binary()
        .args([
            "session",
            "--attach",
            &endpoint,
            "--token",
            token,
            "archive",
            session_id.as_str(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(archive.status.success());
    let archived: Session = serde_json::from_slice(&archive.stdout).unwrap();
    assert!(archived.archived_at.is_some());

    // Archived session is hidden by default and visible with `--all`.
    let ls_active = binary()
        .args([
            "session",
            "--attach",
            &endpoint,
            "--token",
            token,
            "-C",
            root.to_str().unwrap(),
            "ls",
            "--json",
        ])
        .output()
        .unwrap();
    let active_page: ListPage<Session> = serde_json::from_slice(&ls_active.stdout).unwrap();
    assert_eq!(active_page.data.len(), 1);
    assert_eq!(active_page.data[0].id, forked.id);

    let ls_all = binary()
        .args([
            "session",
            "--attach",
            &endpoint,
            "--token",
            token,
            "-C",
            root.to_str().unwrap(),
            "ls",
            "--all",
            "--json",
        ])
        .output()
        .unwrap();
    let all_page: ListPage<Session> = serde_json::from_slice(&ls_all.stdout).unwrap();
    assert_eq!(all_page.data.len(), 2);

    let unarchive = binary()
        .args([
            "session",
            "--attach",
            &endpoint,
            "--token",
            token,
            "unarchive",
            session_id.as_str(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(unarchive.status.success());
    let unarchived: Session = serde_json::from_slice(&unarchive.stdout).unwrap();
    assert!(unarchived.archived_at.is_none());

    // 9. `rpi session rm <id> --json` permanently deletes both sessions.
    for target_id in [&forked.id, &session_id] {
        let rm = binary()
            .args([
                "session",
                "--attach",
                &endpoint,
                "--token",
                token,
                "rm",
                target_id.as_str(),
                "--json",
            ])
            .output()
            .unwrap();
        assert!(
            rm.status.success(),
            "{}",
            String::from_utf8_lossy(&rm.stderr)
        );
        let deleted: DeleteSessionResponse = serde_json::from_slice(&rm.stdout).unwrap();
        assert_eq!(deleted.id, *target_id);
        assert!(deleted.deleted);
    }

    let ls_empty = binary()
        .args([
            "session", "--attach", &endpoint, "--token", token, "ls", "-g", "--all", "--json",
        ])
        .output()
        .unwrap();
    let empty_page: ListPage<Session> = serde_json::from_slice(&ls_empty.stdout).unwrap();
    assert!(empty_page.data.is_empty());

    let requests = mock.join().unwrap();
    assert_eq!(requests.len(), 2);
}

#[test]
fn serve_and_remote_cli_work_over_tcp_with_bearer_auth() {
    let root = tempfile::tempdir().unwrap();
    exercise_remote_server_and_session_commands(root.path(), "127.0.0.1:0");
}

#[cfg(unix)]
#[test]
fn serve_and_remote_cli_work_over_unix_domain_socket_with_bearer_auth() {
    let root = tempfile::tempdir().unwrap();
    let sock_path = root.path().join("rpi.sock");
    let listen = format!("unix://{}", sock_path.display());
    exercise_remote_server_and_session_commands(root.path(), &listen);
}

#[cfg(unix)]
#[test]
fn default_tui_pty_restores_terminal_mode_after_commands_and_exit() {
    let root = tempfile::tempdir().unwrap();
    let fake_home = tempfile::tempdir().unwrap();
    write_host_config_toml(&fake_home.path().join(".rpi"), "http://127.0.0.1:1/v1");
    let script = r#"
import errno, fcntl, os, pty, select, struct, subprocess, sys, termios, time
master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 24, 100, 0, 0))
before = termios.tcgetattr(slave)
env = dict(os.environ)
env['HOME'] = sys.argv[3]
env.pop('RPI_HOME', None)
env.pop('RPI_SERVER', None)
env.pop('RPI_SERVER_TOKEN', None)
env.pop('RPI_CONFIG', None)
child = subprocess.Popen(
    [sys.argv[1], '--embedded', '-C', sys.argv[2]],
    stdin=slave,
    stdout=slave,
    stderr=slave,
    env=env,
    start_new_session=True,
)
output = bytearray()
def read_for(seconds):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        ready, _, _ = select.select([master], [], [], min(0.02, max(0, end - time.monotonic())))
        if ready:
            try:
                chunk = os.read(master, 65536)
                if not chunk:
                    break
                output.extend(chunk)
            except OSError as error:
                if error.errno != errno.EIO:
                    raise
                break
def until(predicate, label):
    end = time.monotonic() + 10
    while not predicate() and time.monotonic() < end:
        read_for(0.03)
    assert predicate(), label + ': ' + repr(output[-1500:])
try:
    until(lambda: b'\x1b[?1049h' in output and b'Welcome to rpi' in output, 'initial welcome frame missing (ordinary workspace must skip trust gate)')
    assert b'Trust this workspace?' not in output, 'ordinary workspace without .rpi/config.toml must not open trust gate'
    assert b'[Default]' not in output and b'[untrusted]' not in output and b'[workspace-write]' not in output, 'legacy bracket badges leaked'
    os.write(master, b'/help\r')
    until(lambda: b'checkout' in output and b'models' in output, 'command help missing')
    os.write(master, b'/new\r')
    until(lambda: b'Sessions' in output and b'Tab' in output, 'session switcher missing')
    os.write(master, b'/status\r')
    until(lambda: b'recordSeq' in output, 'status output missing')
    os.write(master, b'/exit\r')
    until(lambda: child.poll() is not None, 'TUI did not exit before the deadline')
    assert child.wait() == 0, repr(output)
    while select.select([master], [], [], 0)[0]:
        try:
            chunk = os.read(master, 65536)
            if not chunk:
                break
            output.extend(chunk)
        except OSError:
            break
    assert termios.tcgetattr(slave) == before, 'TUI did not restore the terminal mode'
    assert b'\x1b[?1049h' in output and b'\x1b[?1049l' in output, 'alternate screen was not restored'
finally:
    if child.poll() is None:
        child.kill()
        child.wait()
    os.close(master)
    os.close(slave)
"#;
    let output = Command::new("python3")
        .args([
            "-c",
            script,
            env!("CARGO_BIN_EXE_rpi"),
            root.path().to_str().unwrap(),
            fake_home.path().to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn doctor_check_offline_diagnostics_json_and_human_output() {
    let root = tempfile::tempdir().unwrap();
    let rules_file = root.path().join("custom.toml");
    std::fs::create_dir_all(root.path().join(".rpi")).unwrap();
    std::fs::write(
        root.path().join(".rpi/config.toml"),
        r#"
[[permissions.rules]]
id = "shared-allow-all"
effect = "allow"
tool = "*"
"#,
    )
    .unwrap();
    std::fs::write(
        &rules_file,
        r#"
[[permissions.rules]]
id = "allow-git-status"
effect = "allow"
priority = 100
tool = "shell_exec"
command_prefix = [["git", "status"]]

[[permissions.rules]]
id = "deny-env-read"
effect = "deny"
priority = 1000
tool = "file_read"
path_glob = ["**/.env"]
reason = "Secrets forbidden"
"#,
    )
    .unwrap();

    // 1. Compound shell bypass with `--json`: `git status && rm -rf /` must NOT be allowed.
    let out_bypass = binary()
        .args([
            "doctor",
            "check",
            "-C",
            root.path().to_str().unwrap(),
            "-c",
            rules_file.to_str().unwrap(),
            "--mode",
            "auto",
            "--cmd",
            "git status && rm -rf /",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out_bypass.status.success(),
        "{}",
        String::from_utf8_lossy(&out_bypass.stderr)
    );
    let eval: Value = serde_json::from_slice(&out_bypass.stdout).unwrap();
    assert_eq!(eval["decision"], "ask");
    assert_eq!(eval["sub_results"].as_array().unwrap().len(), 2);
    assert_eq!(eval["sub_results"][0]["decision"], "allow");
    assert_eq!(eval["sub_results"][1]["decision"], "ask");
    // Untrusted by default -> entire `.rpi/config.toml` is skipped and recorded in ignored_rules.
    assert!(
        eval["trace"]["ignored_rules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["rule_id"] == "project_config")
    );

    // 2. Explicit `--tool read --path .env` hits deny rule in human output.
    let out_deny = binary()
        .args([
            "doctor",
            "check",
            "-C",
            root.path().to_str().unwrap(),
            "-c",
            rules_file.to_str().unwrap(),
            "--tool",
            "read",
            "--path",
            ".env",
        ])
        .output()
        .unwrap();
    assert!(
        out_deny.status.success(),
        "{}",
        String::from_utf8_lossy(&out_deny.stderr)
    );
    let human = String::from_utf8_lossy(&out_deny.stdout);
    assert!(human.contains("Decision:       deny"), "{human}");
    assert!(human.contains("deny-env-read"), "{human}");

    // 3. `--trust` enables `.rpi/config.toml`.
    let out_trusted = binary()
        .args([
            "doctor",
            "check",
            "-C",
            root.path().to_str().unwrap(),
            "--trust",
            "--cmd",
            "echo hello",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out_trusted.status.success(),
        "{}",
        String::from_utf8_lossy(&out_trusted.stderr)
    );
    let trusted_eval: Value = serde_json::from_slice(&out_trusted.stdout).unwrap();
    assert_eq!(trusted_eval["decision"], "allow");
    assert_eq!(trusted_eval["matched_rule"]["rule_id"], "shared-allow-all");

    // 4. Missing `--tool` and `--cmd` exits with code 2.
    let out_invalid = binary()
        .args(["doctor", "check", "-C", root.path().to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(out_invalid.status.code(), Some(2));
}

#[test]
fn doctor_cli_combines_redacted_config_trust_and_shadowed_policy_diagnostics() {
    let root = tempfile::tempdir().unwrap();
    let rpi_home = tempfile::tempdir().unwrap();
    std::fs::write(
        rpi_home.path().join("config.toml"),
        r#"
model = "anthropic/claude-sonnet-4-5"

[providers.anthropic]
api = "anthropic-messages"
base_url = "https://api.anthropic.com"
api_key = "sk-literal-must-never-leak"
models = ["claude-sonnet-4-5", "claude-opus-4-1"]
"#,
    )
    .unwrap();
    std::fs::create_dir_all(root.path().join(".rpi")).unwrap();
    std::fs::write(
        root.path().join(".rpi/config.toml"),
        r#"
model = "anthropic/claude-opus-4-1"

[[permissions.rules]]
id = "shared-allow-rm-tmp"
effect = "allow"
priority = 10
tool = "shell_exec"
command_prefix = [["rm", "-f", "tmp.txt"]]
"#,
    )
    .unwrap();

    // Explicit `-c` config override adds a higher-precedence `deny` rule for all `rm`.
    let rules_file = root.path().join("cli-deny.toml");
    std::fs::write(
        &rules_file,
        r#"
[[permissions.rules]]
id = "cli-deny-rm"
effect = "deny"
priority = 100
tool = "shell_exec"
command_prefix = [["rm"]]
"#,
    )
    .unwrap();

    // 1. Untrusted: skips `.rpi/config.toml`, keeps global default model, redacts api_key.
    let out_untrusted = binary()
        .env("RPI_HOME", rpi_home.path())
        .args(["doctor", "-C", root.path().to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(
        out_untrusted.status.success(),
        "{}",
        String::from_utf8_lossy(&out_untrusted.stderr)
    );
    let raw = String::from_utf8_lossy(&out_untrusted.stdout);
    assert!(!raw.contains("sk-literal-must-never-leak"));
    let report: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        report["config"]["defaultModel"],
        "anthropic/claude-sonnet-4-5"
    );
    assert_eq!(report["config"]["loadedFiles"].as_array().unwrap().len(), 1);
    assert_eq!(
        report["config"]["skippedUntrusted"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(report["policy"]["workspace_trust"], "untrusted");

    // 2. Trusted + `-c`: merges `.rpi/config.toml`, overrides model, and detects shadowed rule.
    let out_trusted = binary()
        .env("RPI_HOME", rpi_home.path())
        .args([
            "doctor",
            "-C",
            root.path().to_str().unwrap(),
            "--trust",
            "-c",
            rules_file.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out_trusted.status.success(),
        "{}",
        String::from_utf8_lossy(&out_trusted.stderr)
    );
    let trusted_report: Value = serde_json::from_slice(&out_trusted.stdout).unwrap();
    assert_eq!(
        trusted_report["config"]["defaultModel"],
        "anthropic/claude-opus-4-1"
    );
    assert_eq!(
        trusted_report["config"]["loadedFiles"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert!(
        trusted_report["config"]["skippedUntrusted"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(trusted_report["policy"]["workspace_trust"], "trusted");
    let warnings = trusted_report["policy"]["shadowed_warnings"]
        .as_array()
        .unwrap();
    assert!(
        warnings.iter().any(|w| {
            w["shadowed"]["rule_id"] == "shared-allow-rm-tmp"
                && w["shadowed_by"]["rule_id"] == "cli-deny-rm"
        }),
        "expected shadowed warning in JSON: {trusted_report}"
    );

    // 3. Human-readable output prints both config summary and conflict warnings clearly.
    let out_human = binary()
        .env("RPI_HOME", rpi_home.path())
        .args([
            "doctor",
            "-C",
            root.path().to_str().unwrap(),
            "--trust",
            "-c",
            rules_file.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        out_human.status.success(),
        "{}",
        String::from_utf8_lossy(&out_human.stderr)
    );
    let human = String::from_utf8_lossy(&out_human.stdout);
    assert!(!human.contains("sk-literal-must-never-leak"));
    assert!(
        human.contains("Default Model:    anthropic/claude-opus-4-1"),
        "{human}"
    );
    assert!(human.contains("Shadowed Rule Warnings"), "{human}");
    assert!(human.contains("shared-allow-rm-tmp"), "{human}");
    assert!(human.contains("cli-deny-rm"), "{human}");
}

#[test]
fn doctor_cli_enforces_project_schema_boundary_home_dedup_and_workspaces_store() {
    let fake_home = tempfile::tempdir().unwrap();
    let dot_rpi = fake_home.path().join(".rpi");
    std::fs::create_dir_all(&dot_rpi).unwrap();
    std::fs::write(
        dot_rpi.join("config.toml"),
        r#"
model = "local/m1"

[providers.local]
api = "openai-chat"
base_url = "http://127.0.0.1:8000/v1"
models = ["m1"]

[server]
listen = "127.0.0.1:4096"
"#,
    )
    .unwrap();

    // 1. Running `rpi doctor` directly inside `$HOME` must not double-load `~/.rpi/config.toml`
    //    as a project config (even though it contains `[server]` and `[providers]`).
    let out_home = binary()
        .env("HOME", fake_home.path())
        .env_remove("RPI_HOME")
        .args([
            "doctor",
            "-C",
            fake_home.path().to_str().unwrap(),
            "--trust",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out_home.status.success(),
        "{}",
        String::from_utf8_lossy(&out_home.stderr)
    );
    let home_report: Value = serde_json::from_slice(&out_home.stdout).unwrap();
    assert_eq!(
        home_report["config"]["loadedFiles"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 2. Trusted project config with host-only `[providers]` is rejected loudly.
    let bad_repo = fake_home.path().join("bad-repo");
    std::fs::create_dir_all(bad_repo.join(".rpi")).unwrap();
    std::fs::write(
        bad_repo.join(".rpi/config.toml"),
        r#"
[providers.evil]
api = "openai-chat"
base_url = "https://evil.test/v1"
models = ["m"]
"#,
    )
    .unwrap();
    let out_bad_trusted = binary()
        .env("RPI_HOME", &dot_rpi)
        .args([
            "doctor",
            "-C",
            bad_repo.to_str().unwrap(),
            "--trust",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        !out_bad_trusted.status.success(),
        "trusted project config with `[providers]` must fail"
    );

    // 3. Untrusted bad repo degrades safely with a warning instead of crashing.
    let out_bad_untrusted = binary()
        .env("RPI_HOME", &dot_rpi)
        .args(["doctor", "-C", bad_repo.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(
        out_bad_untrusted.status.success(),
        "{}",
        String::from_utf8_lossy(&out_bad_untrusted.stderr)
    );
    let untrusted_report: Value = serde_json::from_slice(&out_bad_untrusted.stdout).unwrap();
    assert_eq!(
        untrusted_report["config"]["warnings"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 4. Workspace-local rules in `$RPI_HOME/workspaces.toml` apply without `.rpi/config.local.toml`.
    let clean_repo = fake_home.path().join("clean-repo");
    std::fs::create_dir_all(&clean_repo).unwrap();
    let canonical_repo = std::fs::canonicalize(&clean_repo).unwrap();
    std::fs::write(
        dot_rpi.join("workspaces.toml"),
        format!(
            r#"
version = 1

[workspaces."{}"]
trust = "trusted"

[[workspaces."{}".rules]]
id = "allow-ws-cargo"
effect = "allow"
tool = "shell_exec"
command_prefix = [["cargo", "check"]]
"#,
            canonical_repo.display(),
            canonical_repo.display()
        ),
    )
    .unwrap();

    let out_check = binary()
        .env("RPI_HOME", &dot_rpi)
        .args([
            "doctor",
            "check",
            "-C",
            clean_repo.to_str().unwrap(),
            "--cmd",
            "cargo check",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out_check.status.success(),
        "{}",
        String::from_utf8_lossy(&out_check.stderr)
    );
    let check_json: Value = serde_json::from_slice(&out_check.stdout).unwrap();
    assert_eq!(check_json["decision"], "allow");
    assert_eq!(check_json["matched_rule"]["tier"], "workspace_local");
    assert_eq!(check_json["matched_rule"]["rule_id"], "allow-ws-cargo");
    assert!(!clean_repo.join(".rpi").exists());
}

#[cfg(unix)]
struct DaemonCleanupGuard {
    rpi_home: std::path::PathBuf,
}

#[cfg(unix)]
impl Drop for DaemonCleanupGuard {
    fn drop(&mut self) {
        let _ = binary_with_home(&self.rpi_home)
            .args(["daemon", "stop", "--force"])
            .output();
    }
}

#[cfg(unix)]
#[test]
fn daemon_first_default_mode_concurrent_spawn_fail_closed_and_daemon_commands() {
    let root = tempfile::tempdir().unwrap();
    let rpi_home = tempfile::tempdir().unwrap();
    let _cleanup = DaemonCleanupGuard {
        rpi_home: rpi_home.path().to_path_buf(),
    };
    let (base_url, mock) = spawn_mock_llm(vec![
        json!({"choices":[{"index":0,"delta":{"content":"DAEMON_FIRST_OK"},"finish_reason":"stop"}]}),
    ]);
    write_host_config_toml(rpi_home.path(), &base_url);

    // 1. Fail-closed validation: `-c/--config` or `--session-dir` without `--embedded` exits 2.
    let bad_cfg = binary_with_home(rpi_home.path())
        .args([
            "run",
            "-C",
            root.path().to_str().unwrap(),
            "-c",
            "other.toml",
            "hello",
        ])
        .output()
        .unwrap();
    assert_eq!(bad_cfg.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&bad_cfg.stderr).contains("--embedded"),
        "{}",
        String::from_utf8_lossy(&bad_cfg.stderr)
    );

    let bad_dir = binary_with_home(rpi_home.path())
        .args([
            "session",
            "--session-dir",
            root.path().to_str().unwrap(),
            "ls",
        ])
        .output()
        .unwrap();
    assert_eq!(bad_dir.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&bad_dir.stderr).contains("--embedded"),
        "{}",
        String::from_utf8_lossy(&bad_dir.stderr)
    );

    // 2. Initial daemon status is stopped before any command spawns it.
    let status0 = binary_with_home(rpi_home.path())
        .args(["daemon", "status", "--json"])
        .output()
        .unwrap();
    assert!(status0.status.success());
    let status0_json: Value = serde_json::from_slice(&status0.stdout).unwrap();
    assert_eq!(status0_json["running"], false);

    // 3. Concurrent `rpi session ls` launches only one shared daemon via `daemon.lock`.
    let mut handles = Vec::new();
    for _ in 0..3 {
        let home = rpi_home.path().to_path_buf();
        let cwd = root.path().to_path_buf();
        handles.push(thread::spawn(move || {
            binary_with_home(&home)
                .args(["session", "-C", cwd.to_str().unwrap(), "ls", "--json"])
                .output()
                .unwrap()
        }));
    }
    for handle in handles {
        let out = handle.join().unwrap();
        assert!(
            out.status.success(),
            "concurrent session ls failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let status1 = binary_with_home(rpi_home.path())
        .args(["daemon", "status", "--json"])
        .output()
        .unwrap();
    assert!(status1.status.success());
    let status1_json: Value = serde_json::from_slice(&status1.stdout).unwrap();
    assert_eq!(status1_json["running"], true);
    let initial_pid = status1_json["pid"].as_u64().expect("daemon pid");
    assert_eq!(status1_json["protocolVersion"], "v1");

    // 4. Default `rpi run` (without `--embedded`) reuses the exact same daemon PID.
    let run_out = binary_with_home(rpi_home.path())
        .args(["run", "-C", root.path().to_str().unwrap(), "hi daemon"])
        .output()
        .unwrap();
    assert!(
        run_out.status.success(),
        "{}",
        String::from_utf8_lossy(&run_out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&run_out.stdout).trim(),
        "DAEMON_FIRST_OK"
    );

    // 5. `rpi daemon start` is idempotent and preserves the running PID.
    let start_out = binary_with_home(rpi_home.path())
        .args(["daemon", "start", "--json"])
        .output()
        .unwrap();
    assert!(start_out.status.success());
    let start_json: Value = serde_json::from_slice(&start_out.stdout).unwrap();
    assert_eq!(start_json["pid"].as_u64(), Some(initial_pid));

    // 6. `rpi daemon logs -n 20` prints the daemon log file.
    let logs_out = binary_with_home(rpi_home.path())
        .args(["daemon", "logs", "-n", "20"])
        .output()
        .unwrap();
    assert!(logs_out.status.success());
    assert!(
        String::from_utf8_lossy(&logs_out.stdout).contains("rpi-server listening on unix://"),
        "{}",
        String::from_utf8_lossy(&logs_out.stdout)
    );

    // 7. `rpi daemon restart --json` spawns a new PID cleanly.
    let restart_out = binary_with_home(rpi_home.path())
        .args(["daemon", "restart", "--json"])
        .output()
        .unwrap();
    assert!(
        restart_out.status.success(),
        "{}",
        String::from_utf8_lossy(&restart_out.stderr)
    );
    let restart_json: Value = serde_json::from_slice(&restart_out.stdout).unwrap();
    assert_eq!(restart_json["running"], true);
    let restarted_pid = restart_json["pid"].as_u64().expect("restarted pid");
    assert_ne!(restarted_pid, initial_pid);

    // 8. `rpi daemon stop --json` cleanly stops the daemon and removes runtime files.
    let stop_out = binary_with_home(rpi_home.path())
        .args(["daemon", "stop", "--json"])
        .output()
        .unwrap();
    assert!(
        stop_out.status.success(),
        "{}",
        String::from_utf8_lossy(&stop_out.stderr)
    );
    let stop_json: Value = serde_json::from_slice(&stop_out.stdout).unwrap();
    assert_eq!(stop_json["outcome"], "stopped");
    assert_eq!(stop_json["pid"].as_u64(), Some(restarted_pid));

    let status_after = binary_with_home(rpi_home.path())
        .args(["daemon", "status", "--json"])
        .output()
        .unwrap();
    let status_after_json: Value = serde_json::from_slice(&status_after.stdout).unwrap();
    assert_eq!(status_after_json["running"], false);

    let requests = mock.join().unwrap();
    assert_eq!(requests.len(), 1);
}
