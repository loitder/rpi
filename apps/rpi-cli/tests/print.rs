//! Exercise the actual executable, local config, protocol and signal handling.
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    process::{Command, Stdio},
    thread,
};

fn binary() -> Command {
    Command::new(env!("CARGO_BIN_EXE_rpi"))
}

fn config(root: &std::path::Path, url: &str) {
    std::fs::write(
        root.join("agent.local.json"),
        json!({
            "permissions":{"mode":"auto-approve"}, "api":"openai-chat", "base_url":url,"model":"fixture","api_key":null,"max_tokens":128,
        })
        .to_string(),
    )
    .unwrap();
}

fn serve(listener: TcpListener, responses: Vec<Value>) -> thread::JoinHandle<Vec<Value>> {
    thread::spawn(move || {
        let mut requests = Vec::new();
        for response in responses {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(std::time::Duration::from_secs(10)))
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
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
        requests
    })
}

#[test]
fn help_version_and_bad_arguments_work_without_configuration() {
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
        vec!["-p"],
        vec!["-p", " "],
        vec!["-p", "task", "--max-requests", "0"],
        vec!["-p", "task", "--api", "unknown"],
        vec!["-p", "one", "-p", "two"],
        vec!["--tui", "--json"],
        vec!["--tui", "-p", "task"],
        vec!["--tools", "read,unknown"],
        vec!["--tools", "read,read"],
    ] {
        let output = binary()
            .args(&args)
            .current_dir(root.path())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "args: {args:?}");
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn tui_rejects_nonterminal_input_without_creating_a_session() {
    let root = tempfile::tempdir().unwrap();
    let output = binary()
        .arg("--tui")
        .current_dir(root.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("requires a terminal"));
    assert!(!root.path().join(".rpi").exists());
}

#[cfg(unix)]
#[test]
fn tui_pty_restores_terminal_mode_after_commands_and_exit() {
    let root = tempfile::tempdir().unwrap();
    config(root.path(), "http://127.0.0.1:1/v1");
    let script = r#"
import errno, fcntl, os, pty, select, struct, subprocess, sys, termios, time
master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 24, 100, 0, 0))
before = termios.tcgetattr(slave)
child = subprocess.Popen(
    [sys.argv[1], '--cwd', sys.argv[2], '--tui'],
    stdin=slave,
    stdout=slave,
    stderr=slave,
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
    until(lambda: b'\x1b[?1049h' in output and b'Welcome to rpi' in output, 'initial welcome frame missing')
    os.write(master, b'/help\r')
    # Ratatui can move across unchanged spaces instead of writing them, so match single tokens.
    until(lambda: b'checkout' in output and b'commands' in output, 'command help missing')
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
    assert b'\x1b[?1049h' in output, 'alternate screen was not opened'
    assert b'\x1b[?1049l' in output, 'alternate screen was not closed'
    # Ratatui can move across unchanged spaces instead of writing them.
    assert b'Sessions' in output and b'Tab' in output, 'session switcher missing'
    assert b'/help' in output, 'command help missing'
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
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[test]
fn tui_skills_browse_complete_and_submit_once_while_background_updates_continue() {
    let root = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    config(
        root.path(),
        &format!("http://{}/v1", listener.local_addr().unwrap()),
    );
    let directory = root.path().join(".agents/skills/rust-port");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("SKILL.md"),
        "---\ndescription: Port code to Rust\n---\nSKILL_BODY_ONLY_WHEN_INVOKED",
    )
    .unwrap();
    let arguments =
        json!({"command":"printf ready > ready; sleep 1; printf done > completed"}).to_string();
    let server = serve(
        listener,
        vec![
            json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"skill-tool","type":"function","function":{"name":"bash","arguments":arguments}}]},"finish_reason":"tool_calls"}]}),
            json!({"choices":[{"index":0,"delta":{"content":"Skill invocation complete."},"finish_reason":"stop"}]}),
        ],
    );
    let script = r#"
import errno, fcntl, glob, json, os, pty, select, signal, struct, subprocess, sys, termios, time
master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 24, 100, 0, 0))
before = termios.tcgetattr(slave)
child = subprocess.Popen([sys.argv[1], '--cwd', sys.argv[2], '--tui'], stdin=slave, stdout=slave, stderr=slave)
output = bytearray()
def read_for(seconds):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if select.select([master], [], [], min(0.02, max(0, deadline - time.monotonic())))[0]:
            try:
                output.extend(os.read(master, 65536))
            except OSError as error:
                if error.errno != errno.EIO:
                    raise
                break
def until(predicate):
    deadline = time.monotonic() + 10
    while not predicate() and time.monotonic() < deadline:
        read_for(0.03)
    assert predicate(), repr(output[-2500:])
def records():
    return [json.loads(line) for path in glob.glob(os.path.join(sys.argv[2], '.rpi/sessions/*.jsonl')) for line in open(path)]
def no_run():
    assert not any(r['type'] == 'run_accepted' for r in records()), 'browsing or completion submitted a model request'
try:
    until(lambda: b'Welcome to rpi' in output)
    os.write(master, b'/skills\r')
    until(lambda: b'Search skills' in output)
    os.write(master, b'\x1b[200~rust-port\x1b[201~')
    read_for(0.1)
    # Resize an open panel; search and selection must survive.
    for rows, cols in [(18, 45), (4, 10), (24, 100)]:
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', rows, cols, 0, 0))
        os.kill(child.pid, signal.SIGWINCH)
        read_for(0.1)
    os.write(master, b'\r') # Select the skill, without submitting it.
    read_for(0.1)
    no_run()
    os.write(master, b'\x15') # Undo the panel's command insertion.
    read_for(0.1)
    os.write(master, b'\x1b[200~/skill rust-p\x1b[201~')
    read_for(0.1)
    os.write(master, b'\t') # Complete, without switching session or submitting.
    read_for(0.1)
    no_run()
    assert len(glob.glob(os.path.join(sys.argv[2], '.rpi/sessions/*.jsonl'))) == 1
    os.write(master, '\x1b[200~inspect "quoted"  \n第二行  \x1b[201~'.encode())
    read_for(0.1)
    no_run()
    os.write(master, b'\r')
    until(lambda: os.path.exists(os.path.join(sys.argv[2], 'ready')))
    os.write(master, b'/skills\r')
    read_for(0.15)
    # The tool and model finish while the browser owns keyboard input.
    until(lambda: any(r['type'] == 'run_settled' for r in records()))
    assert os.path.exists(os.path.join(sys.argv[2], 'completed')), 'panel interrupted the running tool'
    assert [r['run']['status'] for r in records() if r['type'] == 'run_settled'] == ['completed']
    os.write(master, b'\x03') # Close the panel, even though the session is now idle.
    read_for(0.15)
    assert child.poll() is None, 'Ctrl+C exited instead of closing the panel'
    os.write(master, b'/exit\r')
    until(lambda: child.poll() is not None)
    assert child.wait() == 0
    assert len([r for r in records() if r['type'] == 'run_accepted']) == 1
    assert not any(r['type'] == 'input_queued' for r in records()), 'browser text became steering'
    assert termios.tcgetattr(slave) == before, 'terminal mode was not restored'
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
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = server.join().unwrap();
    let messages = requests[0]["messages"].as_array().unwrap();
    let user = messages
        .iter()
        .find(|message| message["role"] == "user")
        .unwrap();
    let text = user["content"].as_str().map_or_else(
        || {
            user["content"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|part| part["text"].as_str())
                .collect::<String>()
        },
        str::to_owned,
    );
    assert!(text.contains("SKILL_BODY_ONLY_WHEN_INVOKED"));
    assert!(text.ends_with("inspect \"quoted\"  \n第二行  "), "{text:?}");
}

#[cfg(unix)]
#[test]
fn tui_tool_disclosure_uses_real_keys_without_submitting_the_draft() {
    let root = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    config(
        root.path(),
        &format!("http://{}/v1", listener.local_addr().unwrap()),
    );
    std::fs::write(
        root.path().join("file.txt"),
        "READ_CONTENT_ONLY_AFTER_EXPAND\n",
    )
    .unwrap();
    let server = serve(
        listener,
        vec![
            json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"read-1","type":"function","function":{"name":"read","arguments":"{\"path\":\"file.txt\"}"}}]},"finish_reason":"tool_calls"}]}),
            json!({"choices":[{"index":0,"delta":{"content":"Inspection complete."},"finish_reason":"stop"}]}),
        ],
    );
    let script = r#"
import errno, fcntl, glob, json, os, pty, select, struct, subprocess, sys, termios, time
master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 30, 100, 0, 0))
before = termios.tcgetattr(slave)
child = subprocess.Popen([sys.argv[1], '--cwd', sys.argv[2], '--tui'], stdin=slave, stdout=slave, stderr=slave)
output = bytearray()
def read_for(seconds):
    data = bytearray()
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if select.select([master], [], [], min(0.02, max(0, deadline - time.monotonic())))[0]:
            try:
                data.extend(os.read(master, 65536))
            except OSError as error:
                if error.errno != errno.EIO:
                    raise
                break
    output.extend(data)
    return data
try:
    deadline = time.monotonic() + 10
    while b'Welcome to rpi' not in output and time.monotonic() < deadline:
        read_for(0.05)
    os.write(master, b'inspect the file\r')
    while b'Inspection' not in output and time.monotonic() < deadline:
        read_for(0.05)
    assert b'Inspection' in output, 'model turn did not settle: ' + repr(output[-2000:])
    read_for(0.15)
    assert b'READ_CONTENT_ONLY_AFTER_EXPAND' not in output, 'successful read was not collapsed'
    os.write(master, b'\x1b[200~UNSENT_DRAFT\x1b[201~')
    read_for(0.1)
    os.write(master, b'\x1b[17~') # F6 enters tool browsing.
    read_for(0.1)
    os.write(master, b'\r')
    expanded = read_for(0.2)
    assert b'READ_CONTENT_ONLY_AFTER_EXPAND' in expanded, 'Enter did not expand the selected tool: ' + repr(expanded)
    os.write(master, b'\x0f') # Ctrl+O opens detailed transcript.
    read_for(0.1)
    os.write(master, b'\x0f') # Restore individual disclosures.
    read_for(0.1)
    os.write(master, b'\x1b[17~') # F6 returns to the unchanged draft.
    read_for(0.1)
    os.write(master, b'\x15') # Undo the draft atomically.
    read_for(0.1)
    os.write(master, b'\x04')
    while child.poll() is None and time.monotonic() < deadline:
        read_for(0.05)
    assert child.poll() == 0, 'draft changed or terminal did not exit: ' + repr(output[-2000:])
    records = [json.loads(line) for path in glob.glob(os.path.join(sys.argv[2], '.rpi/sessions/*.jsonl')) for line in open(path)]
    assert len([r for r in records if r['type'] == 'run_accepted']) == 1, 'tool browsing submitted the draft'
    assert termios.tcgetattr(slave) == before, 'terminal mode was not restored'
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
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(server.join().unwrap().len(), 2);
}

#[cfg(unix)]
#[test]
fn tui_ctrl_c_cancels_a_running_tool_and_settles_before_exit() {
    let root = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    config(
        root.path(),
        &format!("http://{}/v1", listener.local_addr().unwrap()),
    );
    let arguments =
        json!({"command":"(sleep 1; printf leaked > leaked) & printf ready > ready; wait"})
            .to_string();
    let server = serve(
        listener,
        vec![
            json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"bash-pty","type":"function","function":{"name":"bash","arguments":arguments}}]},"finish_reason":"tool_calls"}]}),
        ],
    );
    let script = r#"
import errno, fcntl, os, pty, select, struct, subprocess, sys, termios, time
master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 24, 100, 0, 0))
before = termios.tcgetattr(slave)
child = subprocess.Popen([sys.argv[1], '--cwd', sys.argv[2], '--tui'], stdin=slave, stdout=slave, stderr=slave)
output = bytearray()
deadline = time.monotonic() + 10
phase = 0
while time.monotonic() < deadline:
    if select.select([master], [], [], 0.02)[0]:
        try:
            output.extend(os.read(master, 65536))
        except OSError as error:
            if error.errno != errno.EIO:
                raise
    if phase == 0 and b'\x1b[?1049h' in output:
        os.write(master, b'wait for cancellation\r')
        phase = 1
    elif phase == 1 and os.path.exists(os.path.join(sys.argv[2], 'ready')):
        os.write(master, b'\x03')
        phase = 2
    elif phase == 2 and b'Cancelled' in output:
        os.write(master, b'\x04')
        phase = 3
    if child.poll() is not None:
        break
else:
    child.kill()
    raise AssertionError('TUI did not cancel and settle before deadline: ' + repr(output[-1500:]))
assert child.wait() == 0, repr(output[-1500:])
assert phase == 3, 'TUI exited before displaying a settled cancellation'
assert termios.tcgetattr(slave) == before, 'terminal mode was not restored after cancellation'
os.close(master)
os.close(slave)
"#;
    let output = Command::new("python3")
        .args([
            "-c",
            script,
            env!("CARGO_BIN_EXE_rpi"),
            root.path().to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    thread::sleep(std::time::Duration::from_millis(1100));
    assert!(
        !root.path().join("leaked").exists(),
        "cancelled TUI tool left a running descendant"
    );
    server.join().unwrap();
}

#[test]
fn json_print_and_resume_preserve_history_and_session_identity() {
    let root = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    config(
        root.path(),
        &format!("http://{}/v1", listener.local_addr().unwrap()),
    );
    let server = serve(
        listener,
        vec![
            json!({"choices":[{"index":0,"delta":{"content":"First answer."},"finish_reason":"stop"}]}),
            json!({"choices":[{"index":0,"delta":{"content":"Second answer."},"finish_reason":"stop"}]}),
        ],
    );
    let first = binary()
        .args([
            "--cwd",
            root.path().to_str().unwrap(),
            "--json",
            "-p",
            "remember the first task",
        ])
        .output()
        .unwrap();
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let records: Vec<Value> = String::from_utf8(first.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let accepted = records
        .iter()
        .find(|record| record["type"] == "accepted")
        .unwrap();
    let id = accepted["session_id"].as_str().unwrap();
    let result = records
        .iter()
        .find(|record| record["type"] == "result")
        .unwrap();
    assert_eq!(result["result"]["outputText"], "First answer.");
    assert!(
        root.path()
            .join(".rpi/sessions")
            .join(format!("{id}.jsonl"))
            .exists()
    );
    let second = binary()
        .args([
            "--cwd",
            root.path().to_str().unwrap(),
            "--resume",
            id,
            "--json",
            "-p",
            "continue the saved task",
        ])
        .output()
        .unwrap();
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    let records: Vec<Value> = String::from_utf8(second.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let result = records
        .iter()
        .find(|record| record["type"] == "result")
        .unwrap();
    assert_eq!(result["session_id"], id);
    assert_eq!(result["result"]["id"], "run_000002");
    let requests = server.join().unwrap();
    let messages = requests[1]["messages"].to_string();
    assert!(messages.contains("remember the first task"));
    assert!(messages.contains("First answer."));
    assert!(messages.contains("continue the saved task"));
}

#[test]
fn repl_runs_a_piped_task_and_settles_after_stdin_eof() {
    let root = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    config(
        root.path(),
        &format!("http://{}/v1", listener.local_addr().unwrap()),
    );
    let server = serve(
        listener,
        vec![
            json!({"choices":[{"index":0,"delta":{"content":"Piped task completed."},"finish_reason":"stop"}]}),
        ],
    );
    let mut child = binary()
        .args(["--cwd", root.path().to_str().unwrap()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"finish this task\n")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "Piped task completed.\n"
    );
    server.join().unwrap();
}

#[test]
fn repl_history_commands_and_new_sessions_need_no_model_request() {
    let root = tempfile::tempdir().unwrap();
    config(root.path(), "http://127.0.0.1:1/v1");
    let mut child = binary()
        .args(["--cwd", root.path().to_str().unwrap(), "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"/help\n/tree\n/checkout root\n/status\n/new\n/status\n/exit\n")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let records: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(
        !records.iter().any(|record| record["type"] == "error"),
        "{records:?}"
    );
    let sessions: Vec<_> = records
        .iter()
        .filter(|record| record["type"] == "session")
        .collect();
    assert_eq!(sessions.len(), 2);
    assert_ne!(
        sessions[0]["snapshot"]["session"]["id"],
        sessions[1]["snapshot"]["session"]["id"]
    );
    assert!(records.iter().any(|record| record["type"] == "tree"));
    assert!(records.iter().any(|record| record["type"] == "snapshot"));
}

#[test]
fn repl_loads_skills_and_expands_templates_into_model_context() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join(".agents/skills/review")).unwrap();
    std::fs::create_dir_all(root.path().join(".rpi/prompts")).unwrap();
    std::fs::write(
        root.path().join(".agents/skills/review/SKILL.md"),
        "---\nname: review\ndescription: Code review\n---\nInspect code carefully.",
    )
    .unwrap();
    std::fs::write(
        root.path().join(".rpi/prompts/check.md"),
        "Check {{arguments}} using the project tests.",
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    config(
        root.path(),
        &format!("http://{}/v1", listener.local_addr().unwrap()),
    );
    let server = serve(
        listener,
        vec![
            json!({"choices":[{"index":0,"delta":{"content":"Reviewed."},"finish_reason":"stop"}]}),
            json!({"choices":[{"index":0,"delta":{"content":"Checked."},"finish_reason":"stop"}]}),
        ],
    );
    let mut child = binary()
        .args(["--cwd", root.path().to_str().unwrap(), "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (settled, receipt) = std::sync::mpsc::channel();
    let stdout = child.stdout.take().unwrap();
    let reader = thread::spawn(move || {
        BufReader::new(stdout)
            .lines()
            .map(|line| {
                let record: Value = serde_json::from_str(&line.unwrap()).unwrap();
                if record["type"] == "result" {
                    settled.send(()).unwrap();
                }
                record
            })
            .collect::<Vec<_>>()
    });
    let mut stdin = child.stdin.take().unwrap();
    stdin
        .write_all(b"/skills\n/templates\n/skill review inspect foo\n")
        .unwrap();
    // A running input is steering. Wait for the first task to settle so the
    // template exercises a separate run, independent of actor scheduling.
    receipt
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("skill run must settle before submitting the template");
    stdin.write_all(b"/template check bar\n").unwrap();
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let records = reader.join().unwrap();
    assert!(
        !records.iter().any(|record| record["type"] == "error"),
        "{records:?}"
    );
    assert!(
        records
            .iter()
            .any(|record| record["type"] == "skills" && record["skills"][0]["name"] == "review")
    );
    assert!(
        records.iter().any(
            |record| record["type"] == "templates" && record["templates"][0]["name"] == "check"
        )
    );
    let requests = server.join().unwrap();
    assert!(
        requests[0]["messages"]
            .to_string()
            .contains("Inspect code carefully.")
    );
    assert!(
        requests[1]["messages"]
            .to_string()
            .contains("Check bar using the project tests.")
    );
}

#[test]
fn configured_mcp_server_tools_are_available_to_the_model() {
    let root = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    config(
        root.path(),
        &format!("http://{}/v1", listener.local_addr().unwrap()),
    );
    let config_path = root.path().join("agent.local.json");
    let mut config: Value = serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();
    config["mcp_servers"] = json!([{
        "name":"fixture", "command":"python3",
        "args":["-u", concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/mcp_echo.py")],
        "timeout_seconds":10,
    }]);
    std::fs::write(config_path, config.to_string()).unwrap();
    let server = serve(
        listener,
        vec![
            json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"echo-1","type":"function","function":{"name":"fixture_echo","arguments":"{\"text\":\"from CLI\"}"}}]},"finish_reason":"tool_calls"}]}),
            json!({"choices":[{"index":0,"delta":{"content":"MCP completed."},"finish_reason":"stop"}]}),
        ],
    );
    let output = binary()
        .args([
            "--cwd",
            root.path().to_str().unwrap(),
            "-p",
            "use the MCP echo tool",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "MCP completed.\n"
    );
    let requests = server.join().unwrap();
    assert!(
        requests[0]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["function"]["name"] == "fixture_echo")
    );
    assert!(requests[1]["messages"].to_string().contains("mcp:from CLI"));
}

#[cfg(unix)]
#[test]
fn mcp_configuration_failure_stops_the_server_and_its_workers() {
    let root = tempfile::tempdir().unwrap();
    config(root.path(), "http://127.0.0.1:1/v1");
    let path = root.path().join("agent.local.json");
    let mut config: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    config["mcp_servers"] = json!([{
        "name":"fixture", "command":"python3",
        "args":["-u", concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/mcp_echo.py")],
        "env":{"MCP_TEST_INVALID_TOOLS":"1", "MCP_TEST_SPAWN_MARKER":root.path().join("mcp-leaked")},
        "timeout_seconds":10,
    }]);
    std::fs::write(path, config.to_string()).unwrap();
    let output = binary()
        .args(["--cwd", root.path().to_str().unwrap(), "-p", "task"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("invalid or duplicate MCP tool name"));
    thread::sleep(std::time::Duration::from_millis(1100));
    assert!(
        !root.path().join("mcp-leaked").exists(),
        "failed CLI initialization left an MCP worker running"
    );
}

#[test]
fn print_modifies_files_and_emits_only_final_answer_with_config_overrides() {
    let root = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    config(root.path(), &url);
    let server = serve(
        listener,
        vec![
            json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"write-1","type":"function","function":{"name":"write","arguments":"{\"path\":\"result.txt\",\"content\":\"written\"}"}}]},"finish_reason":"tool_calls"}]}),
            json!({"choices":[{"index":0,"delta":{"content":"Created result.txt."},"finish_reason":"stop"}]}),
        ],
    );
    let output = binary()
        .args([
            "--cwd",
            root.path().to_str().unwrap(),
            "--model",
            "overridden",
            "--max-tokens",
            "64",
            "-p",
            "write a file",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "Created result.txt.\n"
    );
    assert!(output.stderr.is_empty());
    assert_eq!(
        std::fs::read_to_string(root.path().join("result.txt")).unwrap(),
        "written"
    );
    let requests = server.join().unwrap();
    assert_eq!(requests[0]["model"], "overridden");
    assert_eq!(requests[0]["max_tokens"], 64);
    assert!(
        requests[1]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["role"] == "tool" && m["tool_call_id"] == "write-1")
    );
}

#[test]
fn configuration_and_model_failures_have_nonzero_status() {
    let root = tempfile::tempdir().unwrap();
    let output = binary()
        .args(["--cwd", root.path().to_str().unwrap(), "-p", "task"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("agent.local.json"));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    config(root.path(), &url);
    let server = serve(
        listener,
        vec![json!({"error":{"message":"model unavailable"}})],
    );
    let output = binary()
        .args(["--cwd", root.path().to_str().unwrap(), "-p", "task"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    server.join().unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    config(
        root.path(),
        &format!("http://{}/v1", listener.local_addr().unwrap()),
    );
    let server = serve(
        listener,
        vec![
            json!({"choices":[{"index":0,"delta":{"content":"unfinished"},"finish_reason":"length"}]}),
        ],
    );
    let output = binary()
        .args(["--cwd", root.path().to_str().unwrap(), "-p", "task"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("MaxTokens"));
    server.join().unwrap();
}

#[cfg(unix)]
#[test]
fn ctrl_c_waits_for_tool_cleanup_and_exits_130() {
    let root = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    config(root.path(), &url);
    let args = json!({"command":"(sleep 1; printf leaked > leaked) & printf ready > ready; wait"})
        .to_string();
    let server = serve(
        listener,
        vec![
            json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"bash-1","type":"function","function":{"name":"bash","arguments":args}}]},"finish_reason":"tool_calls"}]}),
        ],
    );
    let mut child = binary()
        .args([
            "--cwd",
            root.path().to_str().unwrap(),
            "-p",
            "wait for cancellation",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !root.path().join("ready").exists() {
        assert!(
            child.try_wait().unwrap().is_none(),
            "CLI exited before tool started"
        );
        assert!(std::time::Instant::now() < deadline, "tool did not start");
        thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        Command::new("/bin/kill")
            .args(["-INT", &child.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    while child.try_wait().unwrap().is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "cancel did not settle"
        );
        thread::sleep(std::time::Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(130),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("waiting for tools"));
    thread::sleep(std::time::Duration::from_millis(1100));
    assert!(!root.path().join("leaked").exists());
    server.join().unwrap();
}

#[test]
fn builtin_tool_selection_uses_configuration_and_cli_overrides() {
    for (configured, flags, expected) in [
        (json!(["read"]), vec![], vec!["read"]),
        (
            Value::Null,
            vec!["--tools", "read,grep,find,ls"],
            vec!["read", "grep", "find", "ls"],
        ),
        (json!(["read", "grep"]), vec!["--tools", ""], vec![]),
        (
            json!(["read", "grep"]),
            vec!["--tools", "ls,read"],
            vec!["ls", "read"],
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        std::fs::write(root.path().join("agent.local.json"), json!({
            "api":"openai-chat", "base_url":format!("http://{}/v1", listener.local_addr().unwrap()),
            "model":"fixture", "api_key":null, "builtin_tools":configured,
        }).to_string()).unwrap();
        let server = serve(
            listener,
            vec![
                json!({"choices":[{"index":0,"delta":{"content":"Inspected."},"finish_reason":"stop"}]}),
            ],
        );
        let output = binary()
            .arg("--cwd")
            .arg(root.path())
            .args(&flags)
            .args(["-p", "inspect"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "flags {flags:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let requests = server.join().unwrap();
        let actual: Vec<_> = requests[0]["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|tool| tool["function"]["name"].as_str().unwrap())
            .collect();
        assert_eq!(actual, expected);
    }
}

#[cfg(unix)]
#[test]
fn tui_paste_undo_resize_and_idle_output_use_framework_events() {
    let root = tempfile::tempdir().unwrap();
    config(root.path(), "http://127.0.0.1:1/v1");
    let script = r#"
import errno, fcntl, glob, os, pty, select, signal, struct, subprocess, sys, termios, time
master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 24, 100, 0, 0))
before = termios.tcgetattr(slave)
child = subprocess.Popen([sys.argv[1], '--cwd', sys.argv[2], '--tui'], stdin=slave, stdout=slave, stderr=slave)
output = bytearray()
def read_for(seconds):
    data = bytearray()
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if select.select([master], [], [], min(0.02, max(0, deadline - time.monotonic())))[0]:
            try:
                data.extend(os.read(master, 65536))
            except OSError as error:
                if error.errno != errno.EIO:
                    raise
                break
    output.extend(data)
    return data
try:
    deadline = time.monotonic() + 5
    while b'Welcome to rpi' not in output and time.monotonic() < deadline:
        read_for(0.05)
    assert b'Welcome to rpi' in output, repr(output)
    read_for(0.15)
    idle = read_for(0.3)
    assert not idle, 'idle TUI wrote terminal bytes: ' + repr(idle)
    assert b'\x1b[?1006h' in output, 'SGR mouse capture was not enabled'
    os.write(master, b'/help\r/help\r')
    read_for(0.2)
    os.write(master, b'\x1b[200~current draft\x1b[201~')
    read_for(0.15)
    os.write(master, b'\x1b[<64;5;5M') # Real SGR wheel-up event, not an arrow key.
    assert read_for(0.15), 'mouse wheel did not scroll the conversation up'
    os.write(master, b'\x1b[<65;5;5M')
    assert read_for(0.15), 'mouse wheel did not scroll the conversation down'
    os.write(master, b'\x15') # Undo the draft; scrolling must not replace it with /help.
    read_for(0.1)
    for rows, cols in [(12, 40), (4, 10), (24, 100)]:
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', rows, cols, 0, 0))
        os.kill(child.pid, signal.SIGWINCH)
        read_for(0.1)
        assert child.poll() is None, 'resize terminated the TUI'
    os.write(master, b'\x1b[200~/new\n/exit\x1b[201~')
    read_for(0.2)
    assert child.poll() is None, 'multiline paste executed commands'
    assert len(glob.glob(os.path.join(sys.argv[2], '.rpi/sessions/*.jsonl'))) == 1, 'paste created a session'
    os.write(master, b'\x15') # textarea Ctrl+U undoes the complete paste
    read_for(0.1)
    os.write(master, b'\x04')
    deadline = time.monotonic() + 5
    while child.poll() is None and time.monotonic() < deadline:
        read_for(0.05)
    assert child.poll() == 0, 'paste undo or empty Ctrl+D failed: ' + repr(output[-1000:])
    assert termios.tcgetattr(slave) == before, 'terminal mode was not restored'
    assert b'\x1b[?2004h' in output and b'\x1b[?2004l' in output, 'bracketed paste mode was not restored'
    assert b'\x1b[?1006l' in output, 'mouse capture was not disabled'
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
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[test]
fn tui_exit_settles_a_tool_after_switching_to_another_session() {
    let root = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    config(
        root.path(),
        &format!("http://{}/v1", listener.local_addr().unwrap()),
    );
    let arguments =
        json!({"command":"(sleep 2; printf leaked > leaked) & printf ready > ready; wait"})
            .to_string();
    let server = serve(
        listener,
        vec![
            json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"background","type":"function","function":{"name":"bash","arguments":arguments}}]},"finish_reason":"tool_calls"}]}),
        ],
    );
    let script = r#"
import errno, fcntl, glob, os, pty, select, struct, subprocess, sys, termios, time
master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 24, 100, 0, 0))
before = termios.tcgetattr(slave)
child = subprocess.Popen([sys.argv[1], '--cwd', sys.argv[2], '--tui'], stdin=slave, stdout=slave, stderr=slave)
output = bytearray()
phase = 0
try:
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        if select.select([master], [], [], 0.02)[0]:
            try:
                output.extend(os.read(master, 65536))
            except OSError as error:
                if error.errno != errno.EIO:
                    raise
        if phase == 0 and b'Welcome to rpi' in output:
            os.write(master, b'run in the background\r')
            phase = 1
        elif phase == 1 and os.path.exists(os.path.join(sys.argv[2], 'ready')):
            os.write(master, b'/new\r')
            phase = 2
        elif phase == 2 and len(glob.glob(os.path.join(sys.argv[2], '.rpi/sessions/*.jsonl'))) == 2:
            phase = 3
            switched = time.monotonic()
        elif phase == 3 and time.monotonic() - switched > 0.15:
            os.write(master, b'/exit\r')
            phase = 4
        if child.poll() is not None:
            break
    assert child.poll() == 0 and phase == 4, 'background shutdown failed: ' + repr(output[-1000:])
    assert termios.tcgetattr(slave) == before, 'background shutdown did not restore the terminal'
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
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    server.join().unwrap();
    thread::sleep(std::time::Duration::from_millis(2100));
    assert!(
        !root.path().join("leaked").exists(),
        "background tool left a running descendant"
    );
    let logs: String = std::fs::read_dir(root.path().join(".rpi/sessions"))
        .unwrap()
        .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
        .collect();
    assert!(
        logs.contains("\"status\":\"cancelled\""),
        "background run did not settle: {logs}"
    );
}

#[test]
fn explicit_configuration_and_session_paths_are_relative_to_the_launch_directory() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    config(root.path(), "http://127.0.0.1:1/v1");
    let mut child = binary()
        .current_dir(root.path())
        .args([
            "--cwd=workspace",
            "--config=agent.local.json",
            "--session-dir=logs",
            "--json",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"/status\n/exit\n")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let records: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let snapshot = &records
        .iter()
        .find(|record| record["type"] == "snapshot")
        .unwrap()["snapshot"];
    assert_eq!(
        snapshot["session"]["cwd"],
        workspace.canonicalize().unwrap().to_str().unwrap()
    );
    assert_eq!(
        std::fs::read_dir(root.path().join("logs")).unwrap().count(),
        1
    );
    assert!(!workspace.join("logs").exists());
    assert!(!workspace.join(".rpi").exists());
}

#[cfg(unix)]
#[test]
fn terminal_approval_controls_actual_execution_in_repl_and_tui() {
    for frontend in ["repl", "tui"] {
        for decision in ["once", "session", "deny", "feedback"] {
            let root = tempfile::tempdir().unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            config(
                root.path(),
                &format!("http://{}/v1", listener.local_addr().unwrap()),
            );
            let server = serve(
                listener,
                vec![
                    json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"approval-call","type":"function","function":{"name":"write","arguments":json!({"path":"approved-file","content":"approved"}).to_string()}}]},"finish_reason":"tool_calls"}]}),
                    json!({"choices":[{"index":0,"delta":{"content":"Approval test complete."},"finish_reason":"stop"}]}),
                ],
            );
            let script = r#"
import errno, fcntl, glob, json, os, pty, select, struct, subprocess, sys, termios, time
binary, root, frontend, decision = sys.argv[1:]
master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 24, 100, 0, 0))
before = termios.tcgetattr(slave)
args = [binary, '--cwd', root, '--approval', 'ask']
if frontend == 'tui': args.append('--tui')
child = subprocess.Popen(args, stdin=slave, stdout=slave, stderr=slave)
output = bytearray()
def read_for(seconds):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if select.select([master], [], [], min(0.02, max(0, end-time.monotonic())))[0]:
            try: output.extend(os.read(master, 65536))
            except OSError as e:
                if e.errno != errno.EIO: raise
                break
def until(predicate):
    end = time.monotonic() + 10
    while not predicate() and time.monotonic() < end: read_for(0.03)
    assert predicate(), repr(output[-2500:])
def records():
    return [json.loads(line) for path in glob.glob(os.path.join(root, '.rpi/sessions/*.jsonl')) for line in open(path)]
try:
    until(lambda: b'Welcome to rpi' in output if frontend == 'tui' else b'rpi>' in output)
    os.write(master, b'write file\r')
    until(lambda: any(r['type'] == 'approval_requested' for r in records()))
    until(lambda: b'Permission required' in output)
    assert not os.path.exists(os.path.join(root, 'approved-file'))
    request = next(r['request'] for r in records() if r['type'] == 'approval_requested')
    if frontend == 'tui':
        if decision == 'once': os.write(master, b'\r')
        elif decision == 'session': os.write(master, b'2')
        elif decision == 'deny': os.write(master, b'\x1b[B\x1b[B\r')
        else:
            os.write(master, b'e')
            until(lambda: b'feedback & deny' in output)
            os.write(master, b'Please use a different path\r')
    else:
        if decision == 'feedback':
            os.write(master, ('/approve ' + request['id'] + ' deny Please use a different path\r').encode())
        else: os.write(master, {'once': b'1\r', 'session': b'2\r', 'deny': b'3\r'}[decision])
    until(lambda: any(r['type'] == 'run_settled' for r in records()))
    assert os.path.exists(os.path.join(root, 'approved-file')) == (decision in ['once', 'session'])
    if decision == 'feedback':
        assert any(r.get('reason') == 'Please use a different path' for r in records()), records()
    os.write(master, b'\x04' if frontend == 'tui' else b'/exit\r')
    until(lambda: child.poll() is not None)
    assert child.wait() == 0
    assert termios.tcgetattr(slave) == before
finally:
    if child.poll() is None: child.kill(); child.wait()
    os.close(master); os.close(slave)
"#;
            let output = Command::new("python3")
                .args([
                    "-c",
                    script,
                    env!("CARGO_BIN_EXE_rpi"),
                    root.path().to_str().unwrap(),
                    frontend,
                    decision,
                ])
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{frontend}/{decision}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(server.join().unwrap().len(), 2);
        }
    }
}

#[test]
fn json_print_with_no_approval_channel_rejects_default_asks() {
    let root = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    config(
        root.path(),
        &format!("http://{}/v1", listener.local_addr().unwrap()),
    );
    let server = serve(
        listener,
        vec![
            json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"no-channel","type":"function","function":{"name":"write","arguments":json!({"path":"forbidden","content":"bad"}).to_string()}}]},"finish_reason":"tool_calls"}]}),
            json!({"choices":[{"index":0,"delta":{"content":"Write was denied."},"finish_reason":"stop"}]}),
        ],
    );
    let output = binary()
        .args([
            "--cwd",
            root.path().to_str().unwrap(),
            "--approval",
            "ask",
            "--json",
            "-p",
            "write file",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!root.path().join("forbidden").exists());
    let events: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(events.iter().any(|event| {
        event["type"] == "event"
            && event["event"]["type"] == "item.completed"
            && event["event"]["item"]["type"] == "tool_call"
            && event["event"]["item"]["status"] == "denied"
            && event["event"]["item"]["approvalOutcome"] == "denied"
    }));
    assert!(
        server.join().unwrap()[1]["messages"]
            .to_string()
            .contains("approval required")
    );
}
