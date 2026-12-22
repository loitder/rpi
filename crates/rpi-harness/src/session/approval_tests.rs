use super::*;
use crate::{ApprovalChannel, ApprovalMode, ApprovalOptions};
use rpi_protocol::{ApprovalDecision, ApprovalReply, IncompleteReason, Input, RunStatus};
use rpi_session::{SessionStore, StoreError};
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
    let mut workspace = WorkspaceOptions::new(cwd);
    workspace.permissions.rules.push(rpi_policy::RuleConfig {
        id: "ask_write".into(),
        effect: rpi_policy::PolicyDecision::Ask,
        priority: 0,
        tool: Some(rpi_policy::StringOrVec::Single("write".into())),
        path_glob: None,
        command_prefix: Vec::new(),
        command_regex: None,
        external_directory: None,
        host_glob: None,
        mcp_server: None,
        mcp_tool: None,
        modes: Vec::new(),
        reason: None,
    });
    SessionOptions {
        workspace,
        approval: ApprovalOptions {
            channel: ApprovalChannel::Handle,
            timeout: None,
        },
        ..SessionOptions::new(client, model)
    }
}

#[tokio::test]
async fn failed_or_uncertain_approval_and_start_writes_never_execute_tools() {
    // 1: Header, 2: EnvironmentSnapshot, 3: RunAccepted, 4: RunStarted, 5: UserNode,
    // 6: StepStarted, 7: AssistantNode, 8: ApprovalRequested, 9: PermissionDecided, 10: ToolStarted
    for uncertain in [false, true] {
        for sequence in 8..=10 {
            let root = tempfile::tempdir().unwrap();
            let store_root = root.path().join("sessions");
            let sid = SessionId::try_new("ses_approval").unwrap();
            let session_dir = store_root.join(sid.as_str());
            let mut opts = approval_options(root.path());
            opts.session_id = Some(sid);
            let mut session = Session::build(opts, Source::Persisted(store_root.clone()))
                .await
                .unwrap();
            if uncertain {
                session.fail_after_write_at = Some(sequence);
            } else {
                session.fail_at = Some(sequence);
            }
            let runtime = crate::Runtime::new();
            let handle = runtime.register_test(session).await.unwrap();
            let run = handle.submit(Input::from("write")).await.unwrap();
            if sequence > 8 {
                let request = pending(&handle).await;
                let result = handle
                    .respond_approval(
                        &request.id,
                        ApprovalReply {
                            decision: ApprovalDecision::AllowOnce,
                            reason: None,
                        },
                    )
                    .await;
                assert_eq!(result.is_err(), sequence == 9);
            }
            assert!(handle.wait(&run.id).await.is_err());
            assert_eq!(handle.snapshot().session.status, SessionStatus::Faulted);
            assert!(!root.path().join("side-effect").exists());
            assert!(handle.snapshot().pending_approvals.is_empty());
            handle.close().await.unwrap();
            let recovered = load_existing(&session_dir, &root.path().canonicalize().unwrap())
                .await
                .unwrap();
            assert!(recovered.state().pending_approvals().is_empty());
            let last_run = recovered.state().latest_run(false).unwrap();
            assert_eq!(last_run.status, RunStatus::Incomplete);
            assert_eq!(
                last_run.incomplete_details.unwrap().reason,
                IncompleteReason::Interrupted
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
    let store_root = root.path().join("sessions");
    let sid = SessionId::try_new("ses_approval").unwrap();
    let session_dir = store_root.join(sid.as_str());
    let runtime = crate::Runtime::new();
    let mut options = approval_options(&cwd);
    options.session_id = Some(sid.clone());
    options.persistence = SessionPersistence::Persisted {
        store_root: store_root.clone(),
    };
    let handle = runtime.create_session(options).await.unwrap();
    let run = handle.submit(Input::from("write")).await.unwrap();
    let request = pending(&handle).await;
    handle
        .respond_approval(
            &request.id,
            ApprovalReply {
                decision: ApprovalDecision::AllowOnce,
                reason: None,
            },
        )
        .await
        .unwrap();
    handle.wait(&run.id).await.unwrap();
    runtime.shutdown().await.unwrap();
    std::fs::remove_file(cwd.join("side-effect")).unwrap();
    let bytes = std::fs::read_to_string(session_dir.join("events.jsonl")).unwrap();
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
        let prefix_id = SessionId::try_new(format!(
            "ses_prefix{}",
            record["recordSeq"].as_str().unwrap_or("0")
        ))
        .unwrap();
        let prefix_dir = store_root.join(prefix_id.as_str());
        std::fs::create_dir_all(&prefix_dir).unwrap();
        std::fs::write(prefix_dir.join("events.jsonl"), &prefix).unwrap();
        if record["type"] == "approval_requested" {
            let store = SessionStore::new(&store_root);
            let pending_list = store
                .read_approvals(&prefix_id, rpi_protocol::ApprovalStatusFilter::Pending)
                .unwrap();
            assert_eq!(pending_list[0].arguments, request.arguments);
        }
        let recovered = load_existing(&prefix_dir, &cwd).await.unwrap();
        assert!(recovered.state().pending_approvals().is_empty());
        assert!(recovered.approvals.pending.is_empty());
        let last_run = recovered.state().latest_run(false).unwrap();
        assert_eq!(last_run.status, RunStatus::Incomplete);
        assert_eq!(
            last_run.incomplete_details.unwrap().reason,
            IncompleteReason::Interrupted
        );
        let messages = recovered
            .compile_session_context()
            .unwrap()
            .model_context
            .messages;
        let result = messages
            .iter()
            .find_map(|message| match message {
                Message::ToolResult(result) => Some(result),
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
                record["authorizationSeq"] = json!("1");
            }
            record.to_string() + "\n"
        })
        .collect::<String>();
    let invalid_dir = store_root.join("ses_invalidpermit");
    std::fs::create_dir_all(&invalid_dir).unwrap();
    std::fs::write(invalid_dir.join("events.jsonl"), corrupt).unwrap();
    assert!(load_existing(&invalid_dir, &cwd).await.is_err());
}

#[tokio::test]
async fn non_v4_logs_are_rejected_without_modification() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let store_root = root.path().join("sessions");
    for version in [1, 2, 3, 5] {
        let dir = store_root.join(format!("ses_schema{version}"));
        std::fs::create_dir_all(&dir).unwrap();
        let events_file = dir.join("events.jsonl");
        let data = json!({
            "schemaVersion": version,
            "recordSeq": "1",
            "timestamp": "2026-01-01T00:00:00.000Z",
            "type": "header",
            "sessionId": "ses_old",
            "cwd": cwd,
            "model": { "id": "test" },
            "createdAt": "2026-01-01T00:00:00.000Z"
        })
        .to_string()
            + "\n";
        std::fs::write(&events_file, &data).unwrap();
        assert!(matches!(
            load_existing(&dir, &cwd).await,
            Err(SessionError::Store(
                StoreError::UnsupportedSchemaVersion { .. }
            ))
        ));
        assert_eq!(std::fs::read_to_string(&events_file).unwrap(), data);
    }
}

#[tokio::test]
async fn missing_permit_cannot_start_a_committed_call() {
    let root = tempfile::tempdir().unwrap();
    let mut session = memory_session(root.path()).await.unwrap();
    session.settings.permissions.mode = ApprovalMode::FullAccess;
    let run = session
        .submit(Input::from("work"), None, None)
        .await
        .unwrap();
    session
        .commit(LogEvent::RunStarted {
            run_id: run.id.clone(),
            started_at: Timestamp::now_utc(),
        })
        .await
        .unwrap();
    session.append_plain(user("work")).await.unwrap();
    let call = ToolCall {
        id: "unapproved".into(),
        name: "write".into(),
        arguments: json!({"path":"side-effect","content":"bad"})
            .as_object()
            .unwrap()
            .clone(),
    };
    session
        .append_plain(assistant(Some(call.clone())))
        .await
        .unwrap();
    assert!(session.start_authorized_tool(&run.id, call).await.is_err());
    assert!(!root.path().join("side-effect").exists());
    assert!(session.snapshot().items.iter().any(|item| matches!(
        item,
        Item::ToolCall {
            status: ItemStatus::InProgress,
            ..
        }
    )));
}
