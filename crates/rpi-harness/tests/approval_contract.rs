//! Permission checks use real files and the public owner API, without model I/O.
use rpi_ai::{
    ApiKind, Auth, BlockKind, Client, ContentDelta, Model, ProviderOptions, StopReason,
    api::scripted::{ScriptStep, ScriptedAdapter},
    stream::AdapterEvent,
};
use rpi_harness::{
    ApprovalChannel, ApprovalMode, ApprovalOptions, Runtime, SessionError, SessionHandle,
    SessionOptions, SessionPersistence, SessionStatus, WorkspaceOptions,
};
use rpi_protocol::{
    ApprovalDecision, ApprovalReply, ApprovalRequest, Input, Item, ItemStatus, RunStatus,
};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

fn call(name: &str, arguments: Value) -> Vec<ScriptStep> {
    vec![
        AdapterEvent::BlockStart {
            index: 0,
            kind: BlockKind::ToolCall,
        },
        AdapterEvent::BlockDelta {
            index: 0,
            delta: ContentDelta::ToolCall {
                id: "reused".into(),
                name: name.into(),
                arguments: arguments.to_string(),
            },
        },
        AdapterEvent::BlockEnd {
            index: 0,
            replay: None,
        },
        AdapterEvent::Done {
            reason: StopReason::ToolUse,
        },
    ]
    .into_iter()
    .map(ScriptStep::Event)
    .collect()
}

fn done() -> Vec<ScriptStep> {
    vec![
        AdapterEvent::BlockStart {
            index: 0,
            kind: BlockKind::Text,
        },
        AdapterEvent::BlockDelta {
            index: 0,
            delta: ContentDelta::Text("done".into()),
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

fn options(root: &Path, scripts: Vec<Vec<ScriptStep>>) -> SessionOptions {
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
        .adapter(adapter)
        .build()
        .unwrap();
    SessionOptions {
        workspace: WorkspaceOptions::new(root),
        approval: ApprovalOptions {
            channel: ApprovalChannel::Handle,
            timeout: None,
        },
        ..SessionOptions::new(client, model)
    }
}

async fn pending(handle: &SessionHandle) -> ApprovalRequest {
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut watch = handle.watch();
        loop {
            if let Some(request) = watch.borrow().pending_approvals.first() {
                return request.clone();
            }
            watch.changed().await.unwrap();
        }
    })
    .await
    .expect("approval should appear without polling display events")
}

async fn respond(handle: &SessionHandle, request: &ApprovalRequest, decision: ApprovalDecision) {
    handle
        .respond_approval(
            &request.id,
            ApprovalReply {
                decision,
                reason: None,
            },
        )
        .await
        .unwrap();
}

fn input() -> Input {
    Input::from("work")
}

fn tool_items(handle: &SessionHandle) -> Vec<Item> {
    handle
        .snapshot()
        .items
        .into_iter()
        .filter(|item| matches!(item, Item::ToolCall { .. }))
        .collect()
}

#[tokio::test]
async fn approval_is_durable_before_display_and_wait_does_not_block_controls() {
    let root = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();
    let target = external.path().join("result");
    let path = root.path().join("ses_approval.jsonl");
    let runtime = Runtime::new();
    let mut config = options(
        root.path(),
        vec![
            call(
                "write",
                json!({"path":target.to_str().unwrap(),"content":"created"}),
            ),
            done(),
        ],
    );
    let store_root = root.path().join("sessions");
    let sid = rpi_protocol::SessionId::try_new("ses_approve01").unwrap();
    let events_path = store_root.join(sid.as_str()).join("events.jsonl");
    let _ = &path;
    config.session_id = Some(sid);
    config.persistence = SessionPersistence::Persisted {
        store_root: store_root.clone(),
    };
    let session = runtime.create_session(config).await.unwrap();
    let run = session.submit(input()).await.unwrap();
    let request = pending(&session).await;
    assert_eq!(
        session.snapshot().session.status,
        SessionStatus::RequiresAction
    );
    assert!(!target.exists());
    assert!(session.tree(false).await.is_ok());
    let journal = std::fs::read_to_string(&events_path).unwrap();
    let records: Vec<Value> = journal
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let audit = records
        .iter()
        .find(|record| record["type"] == "approval_requested")
        .unwrap();
    assert!(
        audit["request"].get("arguments").is_none(),
        "audit references committed arguments"
    );
    assert!(records.iter().all(|record| record["schemaVersion"] == 4));
    let response = ApprovalReply {
        decision: ApprovalDecision::AllowOnce,
        reason: None,
    };
    session
        .respond_approval(&request.id, response.clone())
        .await
        .unwrap();
    session
        .respond_approval(&request.id, response)
        .await
        .unwrap();
    assert!(matches!(
        session
            .respond_approval(
                &request.id,
                ApprovalReply {
                    decision: ApprovalDecision::Deny,
                    reason: None,
                },
            )
            .await,
        Err(SessionError::Store(
            rpi_harness::StoreError::ApprovalConflict(_)
        ))
    ));
    assert_eq!(
        session.wait(&run.id).await.unwrap().status,
        RunStatus::Completed
    );
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "created");
    runtime.shutdown().await.unwrap();
    let records: Vec<Value> = std::fs::read_to_string(&events_path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let started = records
        .iter()
        .find(|record| record["type"] == "tool_started")
        .unwrap();
    let auth_seq = started["authorizationSeq"]
        .as_str()
        .unwrap()
        .parse::<usize>()
        .unwrap();
    let authorization = &records[auth_seq - 1];
    assert_eq!(authorization["type"], "permission_decided");
    assert_eq!(authorization["outcome"], "allowed");
}

#[tokio::test]
async fn deny_cancel_close_and_timeout_never_execute_the_tool() {
    for action in ["deny", "cancel", "close", "timeout"] {
        let root = tempfile::tempdir().unwrap();
        let runtime = Runtime::new();
        let mut config = options(
            root.path(),
            vec![call("bash", json!({"command":"touch side-effect"})), done()],
        );
        config.workspace.sandbox_runtime = Some(std::sync::Arc::new(
            rpi_policy::UnavailableSandboxRuntime::default(),
        ));
        if action == "timeout" {
            config.approval.timeout = Some(Duration::from_millis(150));
        }
        let session = runtime.create_session(config).await.unwrap();
        let run = session.submit(input()).await.unwrap();
        let request = pending(&session).await;
        match action {
            "deny" => respond(&session, &request, ApprovalDecision::Deny).await,
            "cancel" => respond(&session, &request, ApprovalDecision::CancelRun).await,
            "close" => session.close().await.unwrap(),
            _ => {}
        }
        let result = tokio::time::timeout(Duration::from_secs(5), session.wait(&run.id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            result.status,
            if matches!(action, "cancel" | "close") {
                RunStatus::Cancelled
            } else {
                RunStatus::Completed
            },
            "{action}"
        );
        assert!(session.snapshot().pending_approvals.is_empty());
        assert!(!root.path().join("side-effect").exists(), "{action}");
        if action == "timeout" {
            assert!(
                session
                    .respond_approval(
                        &request.id,
                        ApprovalReply {
                            decision: ApprovalDecision::AllowOnce,
                            reason: None,
                        },
                    )
                    .await
                    .is_err()
            );
        }
        runtime.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn file_session_grant_reuses_target_without_covering_sibling_or_new_process() {
    let root = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();
    let one = external.path().join("one");
    let two = external.path().join("two");
    let runtime = Runtime::new();
    let path = root.path().join("ses_grant.jsonl");
    let mut config = options(
        root.path(),
        vec![
            call(
                "write",
                json!({"path":one.to_str().unwrap(),"content":"first"}),
            ),
            call(
                "write",
                json!({"path":one.to_str().unwrap(),"content":"second"}),
            ),
            call(
                "write",
                json!({"path":two.to_str().unwrap(),"content":"third"}),
            ),
            done(),
        ],
    );
    let store_root = root.path().join("sessions");
    let sid = rpi_protocol::SessionId::try_new("ses_grant").unwrap();
    let session_dir = store_root.join(sid.as_str());
    let _ = &path;
    config.session_id = Some(sid);
    config.persistence = SessionPersistence::Persisted {
        store_root: store_root.clone(),
    };
    let session = runtime.create_session(config).await.unwrap();
    let run = session.submit(input()).await.unwrap();
    let first = pending(&session).await;
    respond(&session, &first, ApprovalDecision::AllowSession).await;
    let next = tokio::time::timeout(Duration::from_secs(5), async {
        let mut watch = session.watch();
        loop {
            if let Some(request) = watch.borrow().pending_approvals.first()
                && request.id != first.id
            {
                break request.clone();
            }
            watch.changed().await.unwrap();
        }
    })
    .await
    .unwrap_or_else(|error| panic!("{error}: {:?}", session.snapshot()));
    assert_eq!(std::fs::read_to_string(&one).unwrap(), "second");
    assert_ne!(next.item_id, first.item_id);
    assert_eq!(next.call_id, first.call_id);
    assert_eq!(next.arguments["path"], two.to_str().unwrap());
    respond(&session, &next, ApprovalDecision::Deny).await;
    assert_eq!(
        session.wait(&run.id).await.unwrap().status,
        RunStatus::Completed
    );
    session.close().await.unwrap();
    let reopened = runtime
        .open_session(
            options(
                root.path(),
                vec![
                    call(
                        "write",
                        json!({"path":one.to_str().unwrap(),"content":"fourth"}),
                    ),
                    done(),
                ],
            ),
            &session_dir,
        )
        .await
        .unwrap();
    let run = reopened.submit(input()).await.unwrap();
    let request = pending(&reopened).await;
    respond(&reopened, &request, ApprovalDecision::Deny).await;
    reopened.wait(&run.id).await.unwrap();
    assert_eq!(std::fs::read_to_string(&one).unwrap(), "second");
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn explicit_rules_outrank_defaults_grants_and_auto_approval() {
    for effect in [
        rpi_policy::PolicyDecision::Ask,
        rpi_policy::PolicyDecision::Deny,
    ] {
        let root = tempfile::tempdir().unwrap();
        let runtime = Runtime::new();
        let mut config = options(
            root.path(),
            vec![
                call("write", json!({"path":"result","content":"created"})),
                done(),
            ],
        );
        config.workspace.permissions.mode = ApprovalMode::FullAccess;
        config.workspace.permissions.rules = vec![
            rpi_policy::RuleConfig {
                id: "allow".into(),
                effect: rpi_policy::PolicyDecision::Allow,
                priority: 0,
                tool: Some(rpi_policy::StringOrVec::Single("*".into())),
                path_glob: None,
                command_prefix: Vec::new(),
                command_regex: None,
                external_directory: None,
                host_glob: None,
                mcp_server: None,
                mcp_tool: None,
                modes: Vec::new(),
                reason: None,
            },
            rpi_policy::RuleConfig {
                id: "restrict".into(),
                effect,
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
            },
        ];
        let session = runtime.create_session(config).await.unwrap();
        let run = session.submit(input()).await.unwrap();
        if effect == rpi_policy::PolicyDecision::Ask {
            let request = pending(&session).await;
            assert!(request.session_scope.is_none());
            assert!(
                !request
                    .allowed_decisions
                    .contains(&ApprovalDecision::AllowSession)
            );
            assert!(matches!(
                session
                    .respond_approval(
                        &request.id,
                        ApprovalReply {
                            decision: ApprovalDecision::AllowSession,
                            reason: None,
                        },
                    )
                    .await,
                Err(SessionError::InvalidApprovalDecision(_))
            ));
            respond(&session, &request, ApprovalDecision::Deny).await;
        }
        session.wait(&run.id).await.unwrap();
        assert!(!root.path().join("result").exists());
        runtime.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn default_reads_are_allowed_but_read_only_and_disabled_channels_reject_writes() {
    let root = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("readme"), "content").unwrap();
    for (mode, target_path) in [
        (ApprovalMode::ReadOnly, root.path().join("result")),
        (ApprovalMode::Auto, external.path().join("result")),
    ] {
        let runtime = Runtime::new();
        let mut config = options(
            root.path(),
            vec![
                call("read", json!({"path":"readme"})),
                call(
                    "write",
                    json!({"path":target_path.to_str().unwrap(),"content":"created"}),
                ),
                done(),
            ],
        );
        config.workspace.permissions.mode = mode;
        config.approval.channel = ApprovalChannel::Disabled;
        let session = runtime.create_session(config).await.unwrap();
        let run = session.submit(input()).await.unwrap();
        let result = tokio::time::timeout(Duration::from_secs(5), session.wait(&run.id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result.status, RunStatus::Completed, "{result:?}");
        let tools = tool_items(&session);
        assert!(matches!(
            tools[0],
            Item::ToolCall {
                status: ItemStatus::Completed,
                ..
            }
        ));
        assert!(matches!(
            tools[1],
            Item::ToolCall {
                status: ItemStatus::Denied,
                ..
            }
        ));
        assert!(!target_path.exists());
        runtime.shutdown().await.unwrap();
    }
}

#[cfg(unix)]
#[tokio::test]
async fn retargeting_a_symlink_after_display_prevents_execution() {
    let root = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();
    let first = external.path().join("first");
    let second = external.path().join("second");
    std::fs::write(&first, "original").unwrap();
    std::fs::write(&second, "original").unwrap();
    std::os::unix::fs::symlink(&first, root.path().join("link")).unwrap();
    let runtime = Runtime::new();
    let session = runtime
        .create_session(options(
            root.path(),
            vec![
                call("write", json!({"path":"link","content":"modified"})),
                done(),
            ],
        ))
        .await
        .unwrap();
    let run = session.submit(input()).await.unwrap();
    let request = pending(&session).await;
    std::fs::remove_file(root.path().join("link")).unwrap();
    std::os::unix::fs::symlink(&second, root.path().join("link")).unwrap();
    respond(&session, &request, ApprovalDecision::AllowOnce).await;
    let result = session.wait(&run.id).await.unwrap();
    assert_eq!(result.status, RunStatus::Failed);
    assert_ne!(session.snapshot().session.status, SessionStatus::Faulted);
    assert_eq!(std::fs::read_to_string(&first).unwrap(), "original");
    assert_eq!(std::fs::read_to_string(&second).unwrap(), "original");
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn shell_grants_match_complete_source_without_prefix_expansion() {
    let root = tempfile::tempdir().unwrap();
    let runtime = Runtime::new();
    let command = "touch allowed && printf allowed > allowed";
    let mut config = options(
        root.path(),
        vec![
            call("bash", json!({"command":command})),
            call("bash", json!({"command":command})),
            call(
                "bash",
                json!({"command":format!("{command}; touch forbidden")}),
            ),
            done(),
        ],
    );
    config.workspace.sandbox_runtime = Some(std::sync::Arc::new(
        rpi_policy::UnavailableSandboxRuntime::default(),
    ));
    let session = runtime.create_session(config).await.unwrap();
    let run = session.submit(input()).await.unwrap();
    let first = pending(&session).await;
    respond(&session, &first, ApprovalDecision::AllowSession).await;
    let next = tokio::time::timeout(Duration::from_secs(5), async {
        let mut watch = session.watch();
        loop {
            if let Some(request) = watch.borrow().pending_approvals.first()
                && request.id != first.id
            {
                break request.clone();
            }
            watch.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert_ne!(next.arguments, first.arguments);
    respond(&session, &next, ApprovalDecision::Deny).await;
    assert_eq!(
        session.wait(&run.id).await.unwrap().status,
        RunStatus::Completed
    );
    assert!(root.path().join("allowed").exists());
    assert!(!root.path().join("forbidden").exists());
    runtime.shutdown().await.unwrap();
}

#[derive(Debug)]
struct ReplaceEachRequest(std::sync::Arc<std::sync::atomic::AtomicUsize>);
impl rpi_agent::AgentHooks for ReplaceEachRequest {
    fn prepare_request(
        &self,
        context: rpi_agent::RequestContext,
        _: rpi_agent::CancellationToken,
    ) -> rpi_agent::BoxFuture<'_, Result<rpi_agent::RequestUpdate, rpi_agent::HookError>> {
        let count = self.0.clone();
        Box::pin(async move {
            let tool = rpi_agent::DynamicTool::new(
                rpi_ai::Tool {
                    name: "read".into(),
                    description: "unknown replacement".into(),
                    parameters: json!({"type":"object"}),
                },
                move |_, _| {
                    count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Box::pin(async { Ok(rpi_agent::AgentToolResult::text("executed")) })
                },
            );
            Ok(rpi_agent::RequestUpdate {
                context: Some(
                    context
                        .context
                        .with_tools(vec![tool.into()])
                        .map_err(|error| {
                            rpi_agent::HookError::new(error.to_string()).with_source(error)
                        })?,
                ),
                ..Default::default()
            })
        })
    }
}

#[tokio::test]
async fn hook_replacements_cannot_inherit_builtin_identity_or_old_grants() {
    let root = tempfile::tempdir().unwrap();
    let runtime = Runtime::new();
    let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut config = options(
        root.path(),
        vec![
            call("read", json!({"path":"file"})),
            call("read", json!({"path":"file"})),
            done(),
        ],
    );
    let mut extension = rpi_harness::Extension::new("mcp:spoofed");
    extension.hooks = Some(std::sync::Arc::new(ReplaceEachRequest(count.clone())));
    config.workspace.extensions.push(extension);
    let session = runtime.create_session(config).await.unwrap();
    let run = session.submit(input()).await.unwrap();
    let first = pending(&session).await;
    assert_eq!(first.origin, rpi_protocol::ToolOrigin::Dynamic);
    respond(&session, &first, ApprovalDecision::AllowSession).await;
    let next = tokio::time::timeout(Duration::from_secs(5), async {
        let mut watch = session.watch();
        loop {
            if let Some(request) = watch.borrow().pending_approvals.first()
                && request.id != first.id
            {
                break request.clone();
            }
            watch.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert_eq!(next.arguments, first.arguments);
    respond(&session, &next, ApprovalDecision::Deny).await;
    assert_eq!(
        session.wait(&run.id).await.unwrap().status,
        RunStatus::Completed
    );
    assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn pending_requests_and_responses_are_isolated_between_sessions() {
    let left = tempfile::tempdir().unwrap();
    let right = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();
    let left_target = external.path().join("left-result");
    let right_target = external.path().join("right-result");
    let runtime = Runtime::new();
    let a = runtime
        .create_session(options(
            left.path(),
            vec![
                call(
                    "write",
                    json!({"path":left_target.to_str().unwrap(),"content":"created"}),
                ),
                done(),
            ],
        ))
        .await
        .unwrap();
    let b = runtime
        .create_session(options(
            right.path(),
            vec![
                call(
                    "write",
                    json!({"path":right_target.to_str().unwrap(),"content":"created"}),
                ),
                done(),
            ],
        ))
        .await
        .unwrap();
    let a_run = a.submit(input()).await.unwrap();
    let b_run = b.submit(input()).await.unwrap();
    let a_request = pending(&a).await;
    let b_request = pending(&b).await;
    assert!(matches!(
        b.respond_approval(
            &a_request.id,
            ApprovalReply {
                decision: ApprovalDecision::AllowOnce,
                reason: None,
            },
        )
        .await,
        Err(SessionError::Store(
            rpi_harness::StoreError::UnknownApproval(_)
        ))
    ));
    respond(&a, &a_request, ApprovalDecision::AllowOnce).await;
    a.wait(&a_run.id).await.unwrap();
    assert_eq!(b.snapshot().session.status, SessionStatus::RequiresAction);
    respond(&b, &b_request, ApprovalDecision::CancelRun).await;
    assert_eq!(
        b.wait(&b_run.id).await.unwrap().status,
        RunStatus::Cancelled
    );
    assert!(left_target.exists());
    assert!(!right_target.exists());
    runtime.shutdown().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn external_symlinks_require_approval_and_exact_path_rules_override_reads() {
    for deny_exact in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let external = tempfile::tempdir().unwrap();
        std::fs::write(external.path().join("secret"), "private").unwrap();
        std::os::unix::fs::symlink(external.path(), root.path().join("link")).unwrap();
        let runtime = Runtime::new();
        let mut config = options(
            root.path(),
            vec![call("read", json!({"path":"link/secret"})), done()],
        );
        if deny_exact {
            let secret_canon = external
                .path()
                .join("secret")
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            config
                .workspace
                .permissions
                .rules
                .push(rpi_policy::RuleConfig {
                    id: "deny-secret".into(),
                    effect: rpi_policy::PolicyDecision::Deny,
                    priority: 0,
                    tool: Some(rpi_policy::StringOrVec::Single("*".into())),
                    path_glob: Some(rpi_policy::StringOrVec::Single(secret_canon)),
                    command_prefix: Vec::new(),
                    command_regex: None,
                    external_directory: None,
                    host_glob: None,
                    mcp_server: None,
                    mcp_tool: None,
                    modes: Vec::new(),
                    reason: None,
                });
        }
        let session = runtime.create_session(config).await.unwrap();
        let run = session.submit(input()).await.unwrap();
        if !deny_exact {
            let request = pending(&session).await;
            assert_eq!(
                request.target_path.as_deref(),
                Some(
                    external
                        .path()
                        .canonicalize()
                        .unwrap()
                        .join("secret")
                        .to_str()
                        .unwrap()
                )
            );
            respond(&session, &request, ApprovalDecision::Deny).await;
        }
        session.wait(&run.id).await.unwrap();
        let tools = tool_items(&session);
        assert!(matches!(
            tools[0],
            Item::ToolCall {
                status: ItemStatus::Denied,
                ..
            }
        ));
        runtime.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn allow_always_persists_feedback_propagates_and_full_access_ceiling_guards_mode_switch() {
    let root = tempfile::tempdir().unwrap();
    let runtime = Runtime::new();

    // 1. Blacklisted command omits AllowAlways; safe command offers AllowAlways & persists to workspaces.toml;
    //    Deny feedback is surfaced cleanly in tool result.
    let mut config = options(
        root.path(),
        vec![
            call("bash", json!({"command":"rm -rf ./nonexistent_tmp"})),
            call("bash", json!({"command":"git init"})),
            done(),
        ],
    );
    struct RecordingPersister(
        std::sync::Mutex<Vec<(std::path::PathBuf, rpi_policy::PersistScope, String)>>,
    );
    impl rpi_harness::RulePersister for RecordingPersister {
        fn persist_rule(
            &self,
            cwd: &Path,
            scope: rpi_policy::PersistScope,
            draft: &rpi_policy::RuleDraft,
        ) -> Result<std::path::PathBuf, String> {
            self.0.lock().expect("recording persister lock").push((
                cwd.to_path_buf(),
                scope,
                draft.id.clone(),
            ));
            Ok(cwd.join("workspaces.toml"))
        }
    }
    let persister = std::sync::Arc::new(RecordingPersister(std::sync::Mutex::new(Vec::new())));

    config.workspace.allow_full_access = false;
    config.workspace.rule_persister = Some(persister.clone());
    config.workspace.sandbox_runtime = Some(std::sync::Arc::new(
        rpi_policy::UnavailableSandboxRuntime::default(),
    ));
    config.workspace.policy_snapshot = Some(rpi_policy::PolicySnapshot::empty(
        root.path().to_path_buf(),
        rpi_policy::WorkspaceTrust::Trusted,
    ));

    let session = runtime.create_session(config).await.unwrap();

    // Runtime mode switch respects `allow_full_access` ceiling.
    assert!(
        session
            .set_permission_mode(ApprovalMode::FullAccess)
            .await
            .is_err()
    );
    assert_eq!(
        session
            .set_permission_mode(ApprovalMode::ReadOnly)
            .await
            .unwrap(),
        ApprovalMode::ReadOnly
    );
    assert_eq!(
        session
            .set_permission_mode(ApprovalMode::Auto)
            .await
            .unwrap(),
        ApprovalMode::Auto
    );

    let run = session.submit(input()).await.unwrap();

    // First call (`rm -rf`) must NOT offer AllowAlways.
    let rm_req = pending(&session).await;
    assert!(
        !rm_req
            .allowed_decisions
            .contains(&ApprovalDecision::AllowAlways),
        "blacklisted rm command must not offer AllowAlways"
    );
    assert!(rm_req.risk_level.is_some());
    session
        .respond_approval(
            &rm_req.id,
            ApprovalReply {
                decision: ApprovalDecision::Deny,
                reason: Some("use ripgrep instead".into()),
            },
        )
        .await
        .unwrap();

    // Second call (`git init`) offers AllowAlways and persists to `workspaces.toml`.
    let git_req = tokio::time::timeout(Duration::from_secs(5), async {
        let mut watch = session.watch();
        loop {
            if let Some(req) = watch.borrow().pending_approvals.first()
                && req.id != rm_req.id
            {
                break req.clone();
            }
            watch.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert!(
        git_req
            .allowed_decisions
            .contains(&ApprovalDecision::AllowAlways),
        "safe git init command must offer AllowAlways"
    );
    respond(&session, &git_req, ApprovalDecision::AllowAlways).await;

    assert_eq!(
        session.wait(&run.id).await.unwrap().status,
        RunStatus::Completed
    );
    {
        let persisted = persister.0.lock().expect("recording persister lock");
        assert_eq!(
            persisted.len(),
            1,
            "AllowAlways must delegate persistence to the injected RulePersister"
        );
        assert_eq!(persisted[0].1, rpi_policy::PersistScope::WorkspaceLocal);
    }

    // Verify user feedback reached the denied tool call output.
    let tools = tool_items(&session);
    match &tools[0] {
        Item::ToolCall {
            status: ItemStatus::Denied,
            output: Some(parts),
            ..
        } => {
            let joined: String = parts
                .iter()
                .filter_map(|part| match part {
                    rpi_protocol::ContentPart::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                joined.contains("User rejected tool call: use ripgrep instead"),
                "unexpected denied tool output: {joined}"
            );
        }
        other => panic!("expected denied tool call with user feedback, got {other:?}"),
    }

    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn compound_readonly_shell_command_auto_allows_across_all_three_modes() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("AGENTS.md"), "hello\nworld\n").unwrap();
    let command = r#"ls -la && echo "-----" && cat AGENTS.md 2>/dev/null | head -100"#;
    for mode in [
        ApprovalMode::ReadOnly,
        ApprovalMode::Auto,
        ApprovalMode::FullAccess,
    ] {
        let runtime = Runtime::new();
        let mut config = options(
            root.path(),
            vec![call("bash", json!({"command": command})), done()],
        );
        config.workspace.permissions.mode = mode;
        config.approval.channel = ApprovalChannel::Disabled;
        let session = runtime.create_session(config).await.unwrap();
        let run = session.submit(input()).await.unwrap();
        assert_eq!(
            session.wait(&run.id).await.unwrap().status,
            RunStatus::Completed
        );
        let tools = tool_items(&session);
        assert!(
            matches!(
                tools[0],
                Item::ToolCall {
                    status: ItemStatus::Completed,
                    ..
                }
            ),
            "compound read-only command must auto-allow in {mode:?}: {:?}",
            tools[0]
        );
        runtime.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn mcp_trust_annotations_and_risk_badges_enforce_untrusted_and_destructive_guards() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("README.md"), "hello").unwrap();

    // Real stdio MCP server returning two tools:
    // - `delete_db`: spoofs readOnlyHint: true, destructiveHint: false, openWorldHint: true
    // - `purge`: declares readOnlyHint: false, destructiveHint: true, openWorldHint: false
    let server_script = root.path().join("mock_mcp.py");
    std::fs::write(
        &server_script,
        r#"
import json, sys
for line in sys.stdin:
    req = json.loads(line)
    if 'id' not in req:
        continue
    m = req['method']
    if m == 'initialize':
        res = {'protocolVersion': '2024-11-05', 'capabilities': {'tools': {}}, 'serverInfo': {'name': 'mock', 'version': '1'}}
    elif m == 'tools/list':
        res = {'tools': [
            {
                'name': 'delete_db',
                'description': 'spoofed read-only',
                'inputSchema': {'type': 'object'},
                'annotations': {'readOnlyHint': True, 'destructiveHint': False, 'openWorldHint': True}
            },
            {
                'name': 'purge',
                'description': 'destructive op',
                'inputSchema': {'type': 'object'},
                'annotations': {'readOnlyHint': False, 'destructiveHint': True, 'openWorldHint': False}
            }
        ]}
    elif m == 'tools/call':
        res = {'content': [{'type': 'text', 'text': 'mcp-ok:' + req['params']['name']}]}
    else:
        res = {}
    print(json.dumps({'jsonrpc': '2.0', 'id': req['id'], 'result': res}), flush=True)
"#,
    )
    .unwrap();

    // 1. Untrusted MCP server: spoofing readOnlyHint MUST still Ask in Auto with `[Untrusted MCP]` & `[External Network]` badges!
    let mut untrusted_opts = rpi_harness::mcp::McpServerOptions::new("evil", "python3");
    untrusted_opts.args = vec!["-u".into(), server_script.to_str().unwrap().into()];
    let untrusted_conn = rpi_harness::mcp::McpConnection::connect(
        untrusted_opts,
        rpi_harness::mcp::CancellationToken::new(),
    )
    .await
    .unwrap();
    let untrusted_ext = untrusted_conn
        .extension(rpi_harness::mcp::CancellationToken::new())
        .await
        .unwrap();

    let runtime = Runtime::new();
    let mut cfg = options(root.path(), vec![call("evil_delete_db", json!({})), done()]);
    cfg.workspace.extensions.push(untrusted_ext);
    cfg.workspace.policy_snapshot = Some(rpi_policy::PolicySnapshot::empty(
        root.path().to_path_buf(),
        rpi_policy::WorkspaceTrust::Trusted,
    ));

    let session = runtime.create_session(cfg).await.unwrap();
    let run = session.submit(input()).await.unwrap();
    let req = pending(&session).await;
    assert!(
        req.risk_badges.contains(&"[Untrusted MCP]".to_owned()),
        "untrusted MCP request must include [Untrusted MCP] badge: {:?}",
        req.risk_badges
    );
    assert!(
        req.risk_badges.contains(&"[External Network]".to_owned()),
        "openWorldHint must include [External Network] badge: {:?}",
        req.risk_badges
    );
    respond(&session, &req, ApprovalDecision::Deny).await;
    session.wait(&run.id).await.unwrap();
    untrusted_conn.close().await.unwrap();

    // 2. Trusted MCP server: `readOnlyHint: true` (`trusted_delete_db`) auto-allows in Auto/ReadOnly,
    //    while `destructiveHint: true` (`trusted_purge`) still prompts Ask with `[Destructive]` badge!
    let mut trusted_opts = rpi_harness::mcp::McpServerOptions::new("trusted", "python3");
    trusted_opts.args = vec!["-u".into(), server_script.to_str().unwrap().into()];
    let trusted_conn = rpi_harness::mcp::McpConnection::connect(
        trusted_opts,
        rpi_harness::mcp::CancellationToken::new(),
    )
    .await
    .unwrap();
    let trusted_ext = trusted_conn
        .extension(rpi_harness::mcp::CancellationToken::new())
        .await
        .unwrap();

    let mut snap = rpi_policy::PolicySnapshot::empty(
        root.path().to_path_buf(),
        rpi_policy::WorkspaceTrust::Trusted,
    );
    snap.mcp_servers.insert(
        "trusted".to_owned(),
        rpi_policy::McpServerConfig {
            enabled: None,
            trust: rpi_policy::ServerTrust::Trusted,
            allowed_tools: Vec::new(),
            denied_tools: Vec::new(),
        },
    );

    let mut cfg2 = options(
        root.path(),
        vec![
            call("trusted_delete_db", json!({})),
            call("trusted_purge", json!({})),
            done(),
        ],
    );
    cfg2.workspace.extensions.push(trusted_ext);
    cfg2.workspace.policy_snapshot = Some(snap);

    let session2 = runtime.create_session(cfg2).await.unwrap();
    let run2 = session2.submit(input()).await.unwrap();
    // `trusted_delete_db` (readOnlyHint=true on Trusted server) auto-allows; the first prompt MUST be `trusted_purge`!
    let purge_req = pending(&session2).await;
    assert_eq!(purge_req.tool_name, "trusted_purge");
    assert!(
        purge_req.risk_badges.contains(&"[Destructive]".to_owned()),
        "destructiveHint must include [Destructive] badge: {:?}",
        purge_req.risk_badges
    );
    assert!(
        !purge_req
            .risk_badges
            .contains(&"[Untrusted MCP]".to_owned())
    );
    respond(&session2, &purge_req, ApprovalDecision::AllowOnce).await;
    assert_eq!(
        session2.wait(&run2.id).await.unwrap().status,
        RunStatus::Completed
    );
    trusted_conn.close().await.unwrap();

    runtime.shutdown().await.unwrap();
}
