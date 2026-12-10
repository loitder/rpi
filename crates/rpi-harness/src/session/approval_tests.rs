use super::*;
use crate::{ApprovalChannel, ApprovalMode, ApprovalOptions};
use rpi_protocol::{ApprovalDecision, ApprovalResponse};
use serde_json::Value;
use std::time::Duration;

async fn pending(handle: &crate::SessionHandle) -> rpi_protocol::ApprovalRequest {
    tokio::time::timeout(Duration::from_secs(3), async {
        let mut watch = handle.watch();
        loop {
            if let Some(request) = watch.borrow().pending_approvals.first() {
                return request.clone();
            }
            watch.changed().await.unwrap();
        }
    })
    .await
    .unwrap()
}
fn approval_options(cwd: &Path) -> SessionOptions {
    let (client, model, _) = setup();
    SessionOptions {
        workspace: WorkspaceOptions::new(cwd),
        approval: ApprovalOptions {
            channel: ApprovalChannel::Handle,
            timeout: None,
        },
        ..SessionOptions::new(client, model)
    }
}

#[tokio::test]
async fn failed_or_uncertain_approval_and_start_writes_never_execute_tools() {
    for uncertain in [false, true] {
        for sequence in 6..=8 {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("approval.jsonl");
            let mut session =
                Session::build(approval_options(root.path()), Source::Create(path.clone()))
                    .await
                    .unwrap();
            if uncertain {
                session.fail_after_write_at = Some(sequence);
            } else {
                session.fail_at = Some(sequence);
            }
            let runtime = crate::Runtime::new();
            let handle = runtime.register_test(session).await.unwrap();
            let run = handle
                .submit(PromptInput {
                    text: "write".into(),
                })
                .await
                .unwrap();
            if sequence > 6 {
                let request = pending(&handle).await;
                let result = handle
                    .respond_approval(ApprovalResponse {
                        request_id: request.request_id,
                        decision: ApprovalDecision::Once,
                        reason: None,
                    })
                    .await;
                assert_eq!(result.is_err(), sequence == 7);
            }
            assert!(handle.wait(run).await.is_err());
            assert_eq!(handle.snapshot().status, SessionStatus::Faulted);
            assert!(!root.path().join("side-effect").exists());
            assert!(handle.snapshot().pending_approvals.is_empty());
            handle.close().await.unwrap();
            let recovered = load_existing(&path, &root.path().canonicalize().unwrap())
                .await
                .unwrap();
            assert!(recovered.state.pending_approvals.is_empty());
            assert_eq!(
                recovered.state.last_run.as_ref().unwrap().outcome,
                RunOutcome::Interrupted
            );
            assert!(!root.path().join("side-effect").exists());
            runtime.shutdown().await.unwrap();
        }
    }
}

#[tokio::test]
async fn request_allow_and_start_prefixes_recover_without_recreating_authority() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let path = root.path().join("approval.jsonl");
    let runtime = crate::Runtime::new();
    let mut options = approval_options(&cwd);
    options.persistence = SessionPersistence::Jsonl(path.clone());
    let handle = runtime.create_session(options).await.unwrap();
    let run = handle
        .submit(PromptInput {
            text: "write".into(),
        })
        .await
        .unwrap();
    let request = pending(&handle).await;
    handle
        .respond_approval(ApprovalResponse {
            request_id: request.request_id.clone(),
            decision: ApprovalDecision::Session,
            reason: None,
        })
        .await
        .unwrap();
    handle.wait(run).await.unwrap();
    runtime.shutdown().await.unwrap();
    std::fs::remove_file(cwd.join("side-effect")).unwrap();
    let bytes = std::fs::read_to_string(&path).unwrap();
    let mut prefix = String::new();
    for line in bytes.lines() {
        prefix.push_str(line);
        prefix.push('\n');
        let record: Value = serde_json::from_str(line).unwrap();
        if !matches!(
            record["type"].as_str(),
            Some("approval_requested" | "permission_decided" | "tool_started")
        ) {
            continue;
        }
        let file = cwd.join(format!("prefix-{}.jsonl", record["record_seq"]));
        std::fs::write(&file, &prefix).unwrap();
        if record["type"] == "approval_requested" {
            let (state, storage) = Session::load(&Source::Open(file.clone()), &cwd).unwrap();
            assert_eq!(
                state.pending_approvals[&request.request_id].arguments,
                request.arguments
            );
            drop(storage);
        }
        let recovered = load_existing(&file, &cwd).await.unwrap();
        assert!(recovered.state.pending_approvals.is_empty());
        assert!(recovered.approvals.pending.is_empty());
        assert_eq!(
            recovered.state.last_run.as_ref().unwrap().outcome,
            RunOutcome::Interrupted
        );
        let messages = recovered.projection().messages;
        let result = messages
            .iter()
            .find_map(|message| match message {
                AgentMessage::Model(Message::ToolResult(result)) => Some(result),
                _ => None,
            })
            .unwrap();
        assert!(
            result
                .content
                .contains(if record["type"] == "tool_started" {
                    "side effects are unknown"
                } else {
                    "not executed"
                })
        );
        assert!(!cwd.join("side-effect").exists());
    }
    // An unrelated record cannot be used as an authorization.
    let corrupt = bytes
        .lines()
        .map(|line| {
            let mut record: Value = serde_json::from_str(line).unwrap();
            if record["type"] == "tool_started" {
                record["authorization_seq"] = json!(1);
            }
            record.to_string() + "\n"
        })
        .collect::<String>();
    let file = cwd.join("invalid-permit.jsonl");
    std::fs::write(&file, corrupt).unwrap();
    assert!(load_existing(&file, &cwd).await.is_err());
}

#[tokio::test]
async fn non_v2_logs_are_rejected_without_modification() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    for version in [1, 3] {
        let path = cwd.join(format!("schema-{version}.jsonl"));
        let data = json!({"schema_version":version,"record_seq":1,"timestamp_ms":1,"type":"header","session_id":"old","cwd":cwd}).to_string() + "\n";
        std::fs::write(&path, &data).unwrap();
        assert!(matches!(
            load_existing(&path, &cwd).await,
            Err(SessionError::Corrupt { .. })
        ));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), data);
    }
}

#[tokio::test]
async fn missing_permit_cannot_start_a_committed_call() {
    let root = tempfile::tempdir().unwrap();
    let mut session = memory_session(root.path()).await.unwrap();
    session.settings.permissions.mode = ApprovalMode::AutoApprove;
    let run_id = session
        .submit(PromptInput {
            text: "work".into(),
        })
        .await
        .unwrap();
    session.commit(Fact::RunStarted { run_id }).await.unwrap();
    session.append_message(user("work")).await.unwrap();
    let call = ToolCall {
        id: "unapproved".into(),
        name: "write".into(),
        arguments: json!({"path":"side-effect","content":"bad"})
            .as_object()
            .unwrap()
            .clone(),
    };
    session
        .append_message(assistant(Some(call.clone())))
        .await
        .unwrap();
    assert!(session.start_authorized_tool(run_id, call).await.is_err());
    assert!(!root.path().join("side-effect").exists());
    assert!(!session.snapshot().tool_executions[0].started);
}
