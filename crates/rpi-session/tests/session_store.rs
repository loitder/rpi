//! Comprehensive integration tests for `crates/rpi-session` Schema v4 storage, state machine,
//! artifact store, crash recovery, forking, prefix resolution, and offline ops.

use rpi_protocol::{
    ApprovalDecision, ApprovalId, ApprovalKind, ApprovalRequest, ApprovalStatus, ArchivedFilter,
    ContextTrigger, ExportFormat, GcOptions, InputDelivery, ItemId, ModelRef, RepairTarget, Run,
    RunId, RunStatus, SessionKind, SessionOrigin, SessionStorage, StepFinishReason, StepStatus,
    StepSummary, Timestamp, TitleSource, ToolOrigin, Usage,
};
use rpi_session::{
    ArchiveUpdate, ArtifactStore, AssistantBlock, AssistantNode, BudgetSource, CompactionNode,
    ContextBreakdownSummary, ContextPrunedEvent, CreateSessionOptions, DiscoveredInstruction,
    EnvironmentSnapshot, ExportOptions, ForkOptions, FrozenEnvironment, HistoryNode, ItemQuery,
    LastStepTelemetry, LiveSessionOverlay, LogEvent, ModelOrigin, ModelWindowSnapshot, NodeKind,
    NodePayload, OfflineMetadataPatch, PermissionDecidedEvent, PruneReason, PruneTarget,
    RecordedToolCall, RunAcceptedEvent, RuntimeEnvSnapshot, SCHEMA_VERSION, SessionListQuery,
    SessionLog, SessionMetadataPatch, SessionStore, StepCompletedEvent, StepContextSummary,
    StoreError, StoredPart, TitleUpdate, ToolResultNode, UserNode, WorkingSet,
    detect_workspace_identity, fresh_approval_id, fresh_session_id, item_id_for_number,
    run_id_for_number,
};
use serde_json::json;
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
    process::Command,
};
use tempfile::TempDir;

fn default_create_opts(cwd: &Path) -> CreateSessionOptions {
    CreateSessionOptions {
        session_id: None,
        cwd: cwd.to_path_buf(),
        workspace: None,
        model: ModelRef {
            id: "anthropic/claude-sonnet-4-5".into(),
            provider: Some("anthropic".into()),
        },
        origin: SessionOrigin::User,
        title: None,
        metadata: BTreeMap::new(),
        memory_artifact_limit_bytes: None,
    }
}

fn commit_simple_exchange(
    log: &mut SessionLog,
    user_text: &str,
    assistant_text: &str,
) -> (RunId, ItemId, ItemId) {
    let run_id = log.state().next_run_id();
    let now = Timestamp::now_utc();
    let accept_receipt = log
        .commit(LogEvent::RunAccepted(RunAcceptedEvent {
            run_id: run_id.clone(),
            parts: vec![StoredPart::Text {
                text: user_text.into(),
            }],
            max_steps: 8,
            created_at: now.clone(),
        }))
        .unwrap();
    log.commit(LogEvent::RunStarted {
        run_id: run_id.clone(),
        started_at: now.clone(),
    })
    .unwrap();
    let user_id = item_id_for_number(log.state().next_item_num());
    log.commit(LogEvent::HistoryNode {
        node: HistoryNode {
            id: user_id.clone(),
            parent_id: log.state().tree().head().cloned(),
            run_id: Some(run_id.clone()),
            step_index: Some(1),
            created_at: now.clone(),
            payload: NodePayload::User(UserNode {
                delivery: InputDelivery::Prompt,
                input_id: Some(accept_receipt.record_seq.to_string()),
                parts: vec![StoredPart::Text {
                    text: user_text.into(),
                }],
                skill: None,
                env_delta: None,
            }),
        },
    })
    .unwrap();
    log.commit(LogEvent::StepStarted {
        run_id: run_id.clone(),
        step_index: 1,
        model_id: "anthropic/claude-sonnet-4-5".into(),
        started_at: now.clone(),
    })
    .unwrap();
    let assistant_id = item_id_for_number(log.state().next_item_num());
    log.commit(LogEvent::HistoryNode {
        node: HistoryNode {
            id: assistant_id.clone(),
            parent_id: log.state().tree().head().cloned(),
            run_id: Some(run_id.clone()),
            step_index: Some(1),
            created_at: now.clone(),
            payload: NodePayload::Assistant(AssistantNode {
                origin: ModelOrigin {
                    provider: "anthropic".into(),
                    api: "anthropic-messages".into(),
                    model: "claude-sonnet-4-5".into(),
                    endpoint: None,
                },
                content: vec![AssistantBlock::Text {
                    text: assistant_text.into(),
                }],
                tool_origins: BTreeMap::new(),
                item_ids: vec![assistant_id.clone()],
            }),
        },
    })
    .unwrap();
    let usage = Usage {
        input_tokens: Some(100),
        output_tokens: Some(25),
        cache_read_tokens: Some(40),
        cache_write_tokens: None,
        reasoning_tokens: None,
        total_tokens: Some(125),
    };
    log.commit(LogEvent::StepCompleted(StepCompletedEvent {
        summary: StepSummary {
            step_index: 1,
            run_id: run_id.clone(),
            session_id: log.state().session_id().clone(),
            status: StepStatus::Completed,
            model_id: "anthropic/claude-sonnet-4-5".into(),
            usage,
            finish_reason: Some(StepFinishReason::Stop),
            item_ids: vec![assistant_id.clone()],
            retry_count: 0,
            started_at: now.clone(),
            completed_at: Some(now.clone()),
            model_duration_ms: None,
            tool_duration_ms: None,
            context: None,
        },
        head_before: Some(user_id.clone()),
        context: None,
    }))
    .unwrap();
    log.commit(LogEvent::RunSettled {
        run: Run {
            id: run_id.clone(),
            session_id: log.state().session_id().clone(),
            status: RunStatus::Completed,
            max_steps: 8,
            step_count: 1,
            current_step_index: None,
            required_action: None,
            output_text: Some(assistant_text.into()),
            incomplete_reason: None,
            error: None,
            usage,
            created_at: now.clone(),
            started_at: Some(now.clone()),
            completed_at: Some(now),
        },
    })
    .unwrap();
    (run_id, user_id, assistant_id)
}

#[test]
fn draft_lazy_materialization_leaves_zero_residue_until_substantive_event() {
    let tmp = TempDir::new().unwrap();
    let store_root = tmp.path().join("sessions");
    let workspace = tmp.path().join("proj");
    fs::create_dir_all(&workspace).unwrap();

    // 1. Draft created + EnvironmentSnapshot buffered -> still zero files on disk, close leaves nothing.
    let mut unused_draft =
        SessionLog::create_draft(&store_root, default_create_opts(&workspace)).unwrap();
    assert_eq!(unused_draft.storage(), SessionStorage::Draft);
    let frozen = FrozenEnvironment {
        base_system_prompt: "You are rpi.".into(),
        instructions: Vec::new(),
        skills: Vec::new(),
        tools: Vec::new(),
    };
    let art = unused_draft.artifacts().write_json(&frozen).unwrap();
    unused_draft
        .commit(LogEvent::EnvironmentSnapshot(EnvironmentSnapshot {
            model: ModelWindowSnapshot {
                id: "anthropic/claude-sonnet-4-5".into(),
                context_window: Some(200_000),
                max_output_tokens: Some(8192),
            },
            runtime: RuntimeEnvSnapshot {
                os: "macOS".into(),
                shell: "/bin/zsh".into(),
                permission_mode: "auto".into(),
                sandbox: "workspace-write".into(),
                git_branch: None,
            },
            snapshot_artifact_id: art.id.clone(),
            instruction_count: 0,
            skill_count: 0,
            tool_count: 0,
        }))
        .unwrap();
    assert_eq!(unused_draft.storage(), SessionStorage::Draft);
    assert!(!store_root.exists());
    unused_draft.close().unwrap();
    assert!(!store_root.exists());

    // 2. Draft receiving RunAccepted materializes atomically with buffered artifact + header + meta.json.
    let mut active_draft =
        SessionLog::create_draft(&store_root, default_create_opts(&workspace)).unwrap();
    let session_id = active_draft.state().session_id().clone();
    let env_art = active_draft.artifacts().write_json(&frozen).unwrap();
    active_draft
        .commit(LogEvent::EnvironmentSnapshot(EnvironmentSnapshot {
            model: ModelWindowSnapshot {
                id: "anthropic/claude-sonnet-4-5".into(),
                context_window: Some(200_000),
                max_output_tokens: Some(8192),
            },
            runtime: RuntimeEnvSnapshot {
                os: "macOS".into(),
                shell: "/bin/zsh".into(),
                permission_mode: "auto".into(),
                sandbox: "workspace-write".into(),
                git_branch: None,
            },
            snapshot_artifact_id: env_art.id.clone(),
            instruction_count: 0,
            skill_count: 0,
            tool_count: 0,
        }))
        .unwrap();
    assert_eq!(active_draft.storage(), SessionStorage::Draft);

    commit_simple_exchange(&mut active_draft, "Fix deadlock in owner", "Done.");
    assert_eq!(active_draft.storage(), SessionStorage::Persisted);
    let session_dir = store_root.join(session_id.as_str());
    assert!(session_dir.join("events.jsonl").is_file());
    assert!(session_dir.join("meta.json").is_file());
    assert!(
        session_dir
            .join("artifacts")
            .join(format!("{}.json", env_art.id))
            .is_file()
    );

    // Fallback title derived deterministically from first user prompt.
    assert_eq!(active_draft.state().title(), Some("Fix deadlock in owner"));
    assert_eq!(
        active_draft.state().title_source(),
        Some(TitleSource::Fallback)
    );
    active_draft.close().unwrap();

    // Re-read via SessionStore using meta.json fast path AND after deleting meta.json.
    let store = SessionStore::new(&store_root);
    let loaded_env: FrozenEnvironment =
        store.artifacts(&session_id).read_json(&env_art.id).unwrap();
    assert_eq!(loaded_env, frozen);

    let list_fast = store.list(SessionListQuery::default()).unwrap();
    assert_eq!(list_fast.data.len(), 1);
    assert_eq!(list_fast.data[0].id, session_id);
    assert_eq!(list_fast.data[0].run_count, 1);
    assert_eq!(list_fast.data[0].item_count, 2);

    // Delete meta.json -> SessionStore transparently falls back to lock-free events.jsonl replay.
    fs::remove_file(session_dir.join("meta.json")).unwrap();
    let fresh_store = SessionStore::new(&store_root);
    let list_fallback = fresh_store.list(SessionListQuery::default()).unwrap();
    assert_eq!(list_fallback.data.len(), 1);
    assert_eq!(list_fallback.data[0].id, session_id);
    assert_eq!(
        list_fallback.data[0].title.as_deref(),
        Some("Fix deadlock in owner")
    );
}

#[test]
fn artifacts_paging_mime_whitelist_and_memory_quota() {
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path().join("proj");
    fs::create_dir_all(&workspace).unwrap();

    let mut opts = default_create_opts(&workspace);
    opts.memory_artifact_limit_bytes = Some(64);
    let log = SessionLog::create_memory(opts).unwrap();
    assert_eq!(log.storage(), SessionStorage::Memory);
    let arts = log.artifacts();

    let text_art = arts.write_text("line1\nline2\nline3\nline4").unwrap();
    assert_eq!(text_art.lines, Some(4));
    let page1 = arts.read_lines(&text_art.id, 2, 2).unwrap();
    assert_eq!(page1.offset, 2);
    assert_eq!(page1.total_lines, 4);
    assert!(page1.has_more);
    assert_eq!(page1.lines, vec!["line2", "line3"]);

    let page2 = arts.read_lines(&text_art.id, 4, 5).unwrap();
    assert!(!page2.has_more);
    assert_eq!(page2.lines, vec!["line4"]);

    // Reject 0-based offset.
    assert!(matches!(
        arts.read_lines(&text_art.id, 0, 10),
        Err(StoreError::Invalid(_))
    ));

    // Image MIME allowlist + NonTextArtifact rejection on read_lines.
    let img = arts
        .write_image("image/png", &[0x89, b'P', b'N', b'G'])
        .unwrap();
    assert_eq!(img.media_type, "image/png");
    assert!(matches!(
        arts.read_lines(&img.id, 1, 10),
        Err(StoreError::NonTextArtifact(_))
    ));
    assert_eq!(
        arts.read_bytes(&img.id).unwrap().bytes,
        vec![0x89, b'P', b'N', b'G']
    );
    assert!(matches!(
        arts.write_image("application/x-executable", b"ELF"),
        Err(StoreError::UnsupportedMediaType(_))
    ));

    // Quota overflow rejected cleanly.
    assert!(matches!(
        arts.write_text("x".repeat(100).as_str()),
        Err(StoreError::ArtifactLimitExceeded { limit_bytes: 64 })
    ));
}

#[test]
fn tree_reverse_indexing_prune_invalidation_fork_and_delete_locking() {
    let tmp = TempDir::new().unwrap();
    let store_root = tmp.path().join("sessions");
    let workspace = tmp.path().join("proj");
    fs::create_dir_all(&workspace).unwrap();

    let mut log =
        SessionLog::create_persisted(&store_root, default_create_opts(&workspace)).unwrap();
    let source_id = log.state().session_id().clone();
    let now = Timestamp::now_utc();

    // Commit a run with multi-block Assistant (thinking + text + tool_call) + ToolResult with artifact.
    let run_id = log.state().next_run_id();
    let accept = log
        .commit(LogEvent::RunAccepted(RunAcceptedEvent {
            run_id: run_id.clone(),
            parts: vec![StoredPart::Text {
                text: "Run tests".into(),
            }],
            max_steps: 4,
            created_at: now.clone(),
        }))
        .unwrap();
    log.commit(LogEvent::RunStarted {
        run_id: run_id.clone(),
        started_at: now.clone(),
    })
    .unwrap();
    let user_id = item_id_for_number(1);
    log.commit(LogEvent::HistoryNode {
        node: HistoryNode {
            id: user_id.clone(),
            parent_id: None,
            run_id: Some(run_id.clone()),
            step_index: Some(1),
            created_at: now.clone(),
            payload: NodePayload::User(UserNode {
                delivery: InputDelivery::Prompt,
                input_id: Some(accept.record_seq.to_string()),
                parts: vec![StoredPart::Text {
                    text: "Run tests".into(),
                }],
                skill: None,
                env_delta: None,
            }),
        },
    })
    .unwrap();

    let thinking_item = item_id_for_number(2);
    let text_item = item_id_for_number(3);
    let tool_item = item_id_for_number(4);
    log.commit(LogEvent::HistoryNode {
        node: HistoryNode {
            id: thinking_item.clone(),
            parent_id: Some(user_id.clone()),
            run_id: Some(run_id.clone()),
            step_index: Some(1),
            created_at: now.clone(),
            payload: NodePayload::Assistant(AssistantNode {
                origin: ModelOrigin {
                    provider: "anthropic".into(),
                    api: "anthropic-messages".into(),
                    model: "claude-sonnet-4-5".into(),
                    endpoint: None,
                },
                content: vec![
                    AssistantBlock::Thinking {
                        thinking: "Checking tests".into(),
                        signature: Some("sig_1".into()),
                    },
                    AssistantBlock::Text {
                        text: "Running cargo test".into(),
                    },
                    AssistantBlock::ToolCall {
                        id: "call_1".into(),
                        name: "bash".into(),
                        arguments: json!({"command": "cargo test"}),
                    },
                ],
                tool_origins: BTreeMap::from([("call_1".into(), ToolOrigin::Builtin)]),
                item_ids: vec![thinking_item.clone(), text_item.clone(), tool_item.clone()],
            }),
        },
    })
    .unwrap();

    let full_output = log
        .artifacts()
        .write_text("full test output line 1\nline 2\nFAILED")
        .unwrap();
    let tool_result_id = item_id_for_number(5);
    log.commit(LogEvent::HistoryNode {
        node: HistoryNode {
            id: tool_result_id.clone(),
            parent_id: Some(thinking_item.clone()),
            run_id: Some(run_id.clone()),
            step_index: Some(1),
            created_at: now.clone(),
            payload: NodePayload::ToolResult(ToolResultNode {
                call_id: "call_1".into(),
                tool_name: "bash".into(),
                origin: ToolOrigin::Builtin,
                content: "truncated output".into(),
                is_error: true,
                truncated: true,
                artifact_id: Some(full_output.id.clone()),
                original_bytes: Some(full_output.bytes),
                original_lines: full_output.lines,
                target_path: None,
                details: None,
                approval_id: None,
                approval_outcome: Some(ApprovalStatus::Allowed),
                discovered_instructions: Vec::new(),
            }),
        },
    })
    .unwrap();

    log.commit(LogEvent::RunSettled {
        run: Run {
            id: run_id.clone(),
            session_id: source_id.clone(),
            status: RunStatus::Completed,
            max_steps: 4,
            step_count: 1,
            current_step_index: None,
            required_action: None,
            output_text: None,
            incomplete_reason: None,
            error: None,
            usage: Usage::default(),
            created_at: now.clone(),
            started_at: Some(now.clone()),
            completed_at: Some(now),
        },
    })
    .unwrap();

    // Reverse UI item_id -> HistoryNode.id works for all 3 sub-cards of the Assistant node.
    assert_eq!(
        log.state().tree().resolve_node_id(&text_item),
        Some(&thinking_item)
    );
    assert_eq!(
        log.state().tree().resolve_node_id(&tool_item),
        Some(&thinking_item)
    );

    // Prune anchored at tool_result_id is active now, and invalidates when checkout rewinds to user_id!
    log.commit(LogEvent::ContextPruned(ContextPrunedEvent {
        anchor_node_id: tool_result_id.clone(),
        trigger: ContextTrigger::Manual,
        targets: vec![PruneTarget {
            node_id: tool_result_id.clone(),
            call_id: "call_1".into(),
            reason: PruneReason::Manual,
            artifact_id: Some(full_output.id.clone()),
            saved_tokens: 420,
        }],
    }))
    .unwrap();
    assert_eq!(log.state().effective_prunes().len(), 1);

    let store = SessionStore::new(&store_root);

    // While log is open (locked), delete MUST fail fast with Locked!
    assert!(matches!(
        store.delete(&source_id),
        Err(StoreError::Locked(_))
    ));

    // Forking while source is actively open succeeds lock-free AND resolves child UI item `tool_item`!
    let forked = store
        .fork(
            &source_id,
            ForkOptions {
                from_item_id: Some(tool_item.clone()),
                title: Some("Forked branch".into()),
                metadata: None,
            },
        )
        .unwrap();
    assert_eq!(
        forked.origin,
        SessionOrigin::Fork {
            source_session_id: source_id.clone(),
            source_item_id: Some(tool_result_id.clone()),
        }
    );
    assert_eq!(forked.origin.kind(), SessionKind::Primary);
    assert_eq!(forked.title.as_deref(), Some("Forked branch"));

    // Checkout rewind before anchor_node_id invalidates prune!
    log.commit(LogEvent::BranchSelected {
        head_node_id: Some(user_id.clone()),
    })
    .unwrap();
    assert!(log.state().effective_prunes().is_empty());
    let tree_view = log.state().tree_view();
    assert_eq!(tree_view.head_id, Some(user_id.clone()));
    assert_eq!(tree_view.nodes[1].kind, NodeKind::Assistant);
    let assistant_node = log.state().get_node(&tree_view.nodes[1].id).unwrap();
    assert_eq!(assistant_node.owned_item_ids().len(), 3);

    // Close source and delete it -> forked session & its hard-linked artifact MUST remain intact!
    log.close().unwrap();
    store.delete(&source_id).unwrap();
    assert!(matches!(
        store.read_session(&source_id),
        Err(StoreError::NotFound(_))
    ));
    let forked_art = store
        .read_artifact_lines(&forked.id, &full_output.id, 1, 10)
        .unwrap();
    assert_eq!(
        forked_art.lines,
        vec!["full test output line 1", "line 2", "FAILED"]
    );
    assert_eq!(
        store
            .read_state(&forked.id)
            .unwrap()
            .effective_prunes()
            .len(),
        1
    );
}

#[test]
fn crash_recovery_repairs_tail_expires_approvals_and_never_replays_tools() {
    let tmp = TempDir::new().unwrap();
    let store_root = tmp.path().join("sessions");
    let workspace = tmp.path().join("proj");
    fs::create_dir_all(&workspace).unwrap();

    let mut log =
        SessionLog::create_persisted(&store_root, default_create_opts(&workspace)).unwrap();
    let session_id = log.state().session_id().clone();
    let session_dir = store_root.join(session_id.as_str());
    let now = Timestamp::now_utc();

    let run_id = run_id_for_number(1);
    let accept = log
        .commit(LogEvent::RunAccepted(RunAcceptedEvent {
            run_id: run_id.clone(),
            parts: vec![StoredPart::Text {
                text: "Deploy".into(),
            }],
            max_steps: 4,
            created_at: now.clone(),
        }))
        .unwrap();
    log.commit(LogEvent::RunStarted {
        run_id: run_id.clone(),
        started_at: now.clone(),
    })
    .unwrap();
    let user_id = item_id_for_number(1);
    log.commit(LogEvent::HistoryNode {
        node: HistoryNode {
            id: user_id.clone(),
            parent_id: None,
            run_id: Some(run_id.clone()),
            step_index: Some(1),
            created_at: now.clone(),
            payload: NodePayload::User(UserNode {
                delivery: InputDelivery::Prompt,
                input_id: Some(accept.record_seq.to_string()),
                parts: vec![StoredPart::Text {
                    text: "Deploy".into(),
                }],
                skill: None,
                env_delta: None,
            }),
        },
    })
    .unwrap();
    log.commit(LogEvent::StepStarted {
        run_id: run_id.clone(),
        step_index: 1,
        model_id: "anthropic/claude-sonnet-4-5".into(),
        started_at: now.clone(),
    })
    .unwrap();
    let assistant_id = item_id_for_number(2);
    log.commit(LogEvent::HistoryNode {
        node: HistoryNode {
            id: assistant_id.clone(),
            parent_id: Some(user_id),
            run_id: Some(run_id.clone()),
            step_index: Some(1),
            created_at: now.clone(),
            payload: NodePayload::Assistant(AssistantNode {
                origin: ModelOrigin {
                    provider: "anthropic".into(),
                    api: "anthropic-messages".into(),
                    model: "claude-sonnet-4-5".into(),
                    endpoint: None,
                },
                content: vec![AssistantBlock::ToolCall {
                    id: "call_deploy".into(),
                    name: "bash".into(),
                    arguments: json!({"command": "rm -rf /tmp/test"}),
                }],
                tool_origins: BTreeMap::from([("call_deploy".into(), ToolOrigin::Builtin)]),
                item_ids: vec![assistant_id.clone()],
            }),
        },
    })
    .unwrap();

    let apr_id: ApprovalId = fresh_approval_id();
    log.commit(LogEvent::ApprovalRequested {
        node_id: assistant_id.clone(),
        request: ApprovalRequest {
            id: apr_id.clone(),
            session_id: session_id.clone(),
            run_id: run_id.clone(),
            step_index: 1,
            item_id: assistant_id.clone(),
            call_id: "call_deploy".into(),
            kind: ApprovalKind::CommandExecution,
            tool_name: "bash".into(),
            origin: ToolOrigin::Builtin,
            arguments: serde_json::Map::new(),
            cwd: workspace.display().to_string(),
            target_path: None,
            reason: "requires approval".into(),
            rule_id: None,
            session_scope: None,
            allowed_decisions: vec![ApprovalDecision::AllowOnce, ApprovalDecision::Deny],
            status: ApprovalStatus::Pending,
            created_at: now,
            expires_at: None,
            risk_level: None,
            risk_badges: Vec::new(),
            agent_label: None,
        },
    })
    .unwrap();
    // Simulate sudden crash (drop without closing cleanly) + corrupted trailing partial JSON line + orphan tmp file.
    drop(log);
    let partial_tail = b"{\"schemaVersion\":4,\"partial";
    {
        let mut f = OpenOptions::new()
            .append(true)
            .open(session_dir.join("events.jsonl"))
            .unwrap();
        f.write_all(partial_tail).unwrap();
    }
    fs::create_dir_all(session_dir.join("artifacts")).unwrap();
    fs::write(session_dir.join("artifacts/.art_orphan.tmp"), b"junk").unwrap();

    // Open recovers tail to backups/, cleans orphan .tmp, expires approval, closes tool call, settles run!
    let opened = SessionLog::open(&session_dir).unwrap();
    let recovery = opened.recovery.expect("expected recovery summary");
    assert_eq!(recovery.truncated_tail_bytes, partial_tail.len() as u64);
    assert_eq!(recovery.expired_approvals, 1);
    assert_eq!(recovery.interrupted_runs, 1);
    assert!(opened.log.state().active_run_id().is_none());
    assert!(opened.log.state().pending_approvals().is_empty());
    assert!(!session_dir.join("artifacts/.art_orphan.tmp").exists());
    assert_eq!(
        fs::read_dir(session_dir.join("backups")).unwrap().count(),
        1
    );
    let settled = opened.log.state().settled_run(&run_id).unwrap();
    assert_eq!(settled.status, RunStatus::Incomplete);
    opened.log.close().unwrap();
}

#[test]
fn unsupported_schema_v3_rejected_and_git_project_aggregation_prefix_gc_export_repair() {
    let tmp = TempDir::new().unwrap();
    let store_root = tmp.path().join("sessions");

    // Create a real temp Git repository with a subdirectory to verify project_id aggregation.
    let repo_dir = tmp.path().join("myrepo");
    let sub_dir = repo_dir.join("crates/sub");
    fs::create_dir_all(&sub_dir).unwrap();
    Command::new("git")
        .args(["init", "-q"])
        .current_dir(&repo_dir)
        .status()
        .unwrap();
    Command::new("git")
        .args(["config", "user.email", "test@example.com"])
        .current_dir(&repo_dir)
        .status()
        .unwrap();
    Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(&repo_dir)
        .status()
        .unwrap();
    fs::write(repo_dir.join("README.md"), "hello").unwrap();
    Command::new("git")
        .args(["add", "."])
        .current_dir(&repo_dir)
        .status()
        .unwrap();
    Command::new("git")
        .args(["commit", "-q", "-m", "init"])
        .current_dir(&repo_dir)
        .status()
        .unwrap();

    let id_root = detect_workspace_identity(&repo_dir).unwrap();
    let id_sub = detect_workspace_identity(&sub_dir).unwrap();
    assert!(id_root.project_id.starts_with("git:"));
    assert_eq!(id_root.project_id, id_sub.project_id);
    assert_eq!(id_root.repo_root, id_sub.repo_root);

    // Create primary session in root and another in sub_dir + one subagent session.
    let mut s1 = SessionLog::create_persisted(&store_root, default_create_opts(&repo_dir)).unwrap();
    let s1_id = s1.state().session_id().clone();
    commit_simple_exchange(
        &mut s1,
        "Check API key sk-ant-secret1234567890abcd",
        "Token Bearer supersecretvalue123 should be redacted",
    );
    s1.close().unwrap();

    let mut s2 = SessionLog::create_persisted(&store_root, default_create_opts(&sub_dir)).unwrap();
    let s2_id = s2.state().session_id().clone();
    commit_simple_exchange(&mut s2, "Subdirectory task", "Completed");
    s2.close().unwrap();

    let mut sub_opts = default_create_opts(&repo_dir);
    sub_opts.origin = SessionOrigin::Subagent {
        parent_session_id: s1_id.clone(),
        parent_run_id: run_id_for_number(1),
        parent_call_id: "call_sub".into(),
        role: Some("researcher".into()),
    };
    let mut s3 = SessionLog::create_persisted(&store_root, sub_opts).unwrap();
    let s3_id = s3.state().session_id().clone();
    commit_simple_exchange(&mut s3, "Research locks", "Found 2 locks");
    s3.close().unwrap();

    let store = SessionStore::new(&store_root);

    // Project aggregation finds both root & subdir primary sessions, excluding subagent by default.
    let by_project = store
        .list(SessionListQuery {
            project_id: Some(id_root.project_id.clone()),
            kind: Some(SessionKind::Primary),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(by_project.data.len(), 2);

    // Parent filter with kind=Subagent returns s3.
    let subagents = store
        .list(SessionListQuery {
            parent_session_id: Some(s1_id.clone()),
            kind: Some(SessionKind::Subagent),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(subagents.data.len(), 1);
    assert_eq!(subagents.data[0].id, s3_id);

    // Keyword search `q`.
    let searched = store
        .list(SessionListQuery {
            q: Some("subdirectory".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(searched.data.len(), 1);
    assert_eq!(searched.data[0].id, s2_id);

    // Prefix resolution: unique match & AmbiguousPrefix.
    assert_eq!(store.resolve_prefix(s1_id.as_str()).unwrap(), s1_id);
    assert!(matches!(
        store.resolve_prefix("ses_"),
        Err(StoreError::AmbiguousPrefix { .. })
    ));

    // Export Markdown with redaction.
    let exported = store
        .export(
            &s1_id,
            ExportOptions {
                format: ExportFormat::Markdown,
                redact: true,
            },
        )
        .unwrap();
    assert!(!exported.content.contains("sk-ant-secret1234567890abcd"));
    assert!(!exported.content.contains("supersecretvalue123"));
    assert!(exported.content.contains("[REDACTED]"));

    // Offline update_metadata: user title + archive, then unarchive, verify user title stays protected.
    let updated = store
        .update_metadata(
            &s2_id,
            OfflineMetadataPatch {
                title: Some("Custom User Title".into()),
                metadata: Some(BTreeMap::from([("env".into(), "ci".into())])),
                archived: Some(true),
            },
        )
        .unwrap();
    assert_eq!(updated.title.as_deref(), Some("Custom User Title"));
    assert_eq!(updated.title_source, Some(TitleSource::User));
    assert!(updated.archived_at.is_some());

    // Opening s2 and trying to write an Auto title must NOT overwrite the User title.
    let mut reopened = SessionLog::open(store.session_dir(&s2_id)).unwrap().log;
    reopened
        .commit(LogEvent::SessionMetadataUpdated(SessionMetadataPatch {
            title: Some(TitleUpdate {
                value: "Auto generated".into(),
                source: TitleSource::Auto,
            }),
            metadata: None,
            archive: Some(ArchiveUpdate::Unarchive),
            model: None,
            updated_at: Timestamp::now_utc(),
        }))
        .unwrap();
    assert_eq!(reopened.state().title(), Some("Custom User Title"));
    assert!(reopened.state().archived_at().is_none());
    reopened.close().unwrap();

    // Archive s2 again and verify gc(older_than_days=0) removes ONLY archived s2 (never unarchived s1/s3).
    store
        .update_metadata(
            &s2_id,
            OfflineMetadataPatch {
                archived: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    let dry = store
        .gc(GcOptions {
            dry_run: true,
            older_than_days: Some(0),
            clean_orphan_tmp: true,
            clean_backups_older_than_days: None,
        })
        .unwrap();
    assert_eq!(dry.removed_sessions, vec![s2_id.clone()]);
    assert!(store.read_session(&s2_id).is_ok());

    let applied = store
        .gc(GcOptions {
            dry_run: false,
            older_than_days: Some(0),
            clean_orphan_tmp: true,
            clean_backups_older_than_days: None,
        })
        .unwrap();
    assert_eq!(applied.removed_sessions, vec![s2_id.clone()]);
    assert!(matches!(
        store.read_session(&s2_id),
        Err(StoreError::NotFound(_))
    ));
    assert!(store.read_session(&s1_id).is_ok());

    // Repair rebuilds deleted meta.json & detects v3 schema version as corrupt/unsupported.
    fs::remove_file(store.session_dir(&s1_id).join("meta.json")).unwrap();
    let v3_id = fresh_session_id();
    let v3_dir = store.session_dir(&v3_id);
    fs::create_dir_all(&v3_dir).unwrap();
    fs::write(
        v3_dir.join("events.jsonl"),
        "{\"schema_version\":3,\"record_seq\":\"1\",\"timestamp\":\"2026-12-15T00:00:00Z\",\"type\":\"header\"}\n",
    )
    .unwrap();
    assert!(matches!(
        store.read_session(&v3_id),
        Err(StoreError::UnsupportedSchemaVersion {
            found: 3,
            expected: SCHEMA_VERSION
        })
    ));

    let repair = store.repair(RepairTarget::All).unwrap();
    assert!(repair.rebuilt_meta.contains(&s1_id));
    assert!(repair.corrupt.iter().any(|r| r.session_id == v3_id));
    assert!(store.session_dir(&s1_id).join("meta.json").is_file());

    // Verify archived filter behavior.
    let archived_only = store
        .list(SessionListQuery {
            archived: ArchivedFilter::True,
            ..Default::default()
        })
        .unwrap();
    assert!(archived_only.data.is_empty());

    // Verify CompactionNode boundary validation.
    let mut opened_s1 = SessionLog::open(store.session_dir(&s1_id)).unwrap().log;
    let (sum_through, ret_from) = opened_s1.state().resolve_compaction_boundary(None).unwrap();
    let comp_id = item_id_for_number(opened_s1.state().next_item_num());
    opened_s1
        .commit(LogEvent::HistoryNode {
            node: HistoryNode {
                id: comp_id,
                parent_id: opened_s1.state().tree().head().cloned(),
                run_id: None,
                step_index: None,
                created_at: Timestamp::now_utc(),
                payload: NodePayload::Compaction(CompactionNode {
                    trigger: ContextTrigger::Manual,
                    is_split_run: false,
                    summarized_through: sum_through,
                    retained_from: ret_from,
                    summary: "Compacted summary".into(),
                    working_set: WorkingSet::default(),
                    focus_instructions: None,
                    tokens_before: Some(100),
                    tokens_after: Some(20),
                }),
            },
        })
        .unwrap();
    assert_eq!(opened_s1.state().effective_active_nodes().len(), 2);
    opened_s1.close().unwrap();

    // Suppress unused imports check for ArtifactStore/ItemQuery/LiveSessionOverlay/PermissionDecidedEvent/RecordedToolCall
    let _ = (
        ArtifactStore::read_only_dir(tmp.path()),
        ItemQuery::default(),
        LiveSessionOverlay::persisted(rpi_protocol::SessionStatus::Idle),
        std::mem::size_of::<PermissionDecidedEvent>(),
        std::mem::size_of::<RecordedToolCall>(),
    );
}

#[test]
fn window_baseline_env_tracks_compactions_model_switches_multi_branch_checkout_and_dual_env_fork() {
    let tmp = TempDir::new().unwrap();
    let store_root = tmp.path().join("sessions");
    let workspace = tmp.path().join("proj");
    fs::create_dir_all(&workspace).unwrap();

    let mut log =
        SessionLog::create_persisted(&store_root, default_create_opts(&workspace)).unwrap();
    let source_id = log.state().session_id().clone();

    let make_env = |log: &SessionLog,
                    prompt: &str,
                    model_id: &str,
                    window: Option<u64>,
                    branch: &str|
     -> EnvironmentSnapshot {
        let frozen = FrozenEnvironment {
            base_system_prompt: prompt.into(),
            instructions: Vec::new(),
            skills: Vec::new(),
            tools: Vec::new(),
        };
        let art = log.artifacts().write_json(&frozen).unwrap();
        EnvironmentSnapshot {
            model: ModelWindowSnapshot {
                id: model_id.into(),
                context_window: window,
                max_output_tokens: window.map(|_| 8192),
            },
            runtime: RuntimeEnvSnapshot {
                os: "macOS".into(),
                shell: "/bin/zsh".into(),
                permission_mode: "auto".into(),
                sandbox: "workspace-write".into(),
                git_branch: Some(branch.into()),
            },
            snapshot_artifact_id: art.id,
            instruction_count: 0,
            skill_count: 0,
            tool_count: 0,
        }
    };

    // 1. Initial environment snapshot env_1
    let env_1 = make_env(
        &log,
        "env-1",
        "anthropic/claude-sonnet-4-5",
        Some(200_000),
        "main",
    );
    log.commit(LogEvent::EnvironmentSnapshot(env_1.clone()))
        .unwrap();
    assert_eq!(log.state().window_baseline_env(), Some(&env_1));
    assert_eq!(log.state().latest_environment_snapshot(), Some(&env_1));

    let (_r1, u1, a1) = commit_simple_exchange(&mut log, "First prompt", "First answer");
    assert_eq!(log.state().window_baseline_env(), Some(&env_1));

    // 2. Switch model before any compaction (env_2 with unknown window None):
    //    window_baseline_env MUST stay env_1 while latest_environment_snapshot becomes env_2!
    let env_2 = make_env(&log, "env-2", "local/unknown-window", None, "feat/ctx");
    log.commit(LogEvent::EnvironmentSnapshot(env_2.clone()))
        .unwrap();
    assert_eq!(log.state().window_baseline_env(), Some(&env_1));
    assert_eq!(log.state().latest_environment_snapshot(), Some(&env_2));

    // Commit a second run with a ToolResult carrying DiscoveredInstruction.artifact_id
    let now = Timestamp::now_utc();
    let r2 = log.state().next_run_id();
    let accept_r2 = log
        .commit(LogEvent::RunAccepted(RunAcceptedEvent {
            run_id: r2.clone(),
            parts: vec![StoredPart::Text {
                text: "Read nested module".into(),
            }],
            max_steps: 4,
            created_at: now.clone(),
        }))
        .unwrap();
    // Verify unconsumed_input lookup before materialization
    let accept_input_id = accept_r2.record_seq.to_string();
    assert_eq!(
        log.state()
            .unconsumed_input(&accept_input_id)
            .unwrap()
            .run_id,
        r2
    );
    log.commit(LogEvent::RunStarted {
        run_id: r2.clone(),
        started_at: now.clone(),
    })
    .unwrap();
    let u2 = item_id_for_number(log.state().next_item_num());
    log.commit(LogEvent::HistoryNode {
        node: HistoryNode {
            id: u2.clone(),
            parent_id: Some(a1.clone()),
            run_id: Some(r2.clone()),
            step_index: Some(1),
            created_at: now.clone(),
            payload: NodePayload::User(UserNode {
                delivery: InputDelivery::Prompt,
                input_id: Some(accept_input_id.clone()),
                parts: vec![StoredPart::Text {
                    text: "Read nested module".into(),
                }],
                skill: None,
                env_delta: None,
            }),
        },
    })
    .unwrap();
    // Once materialized into a UserNode, unconsumed_input returns None!
    assert!(log.state().unconsumed_input(&accept_input_id).is_none());

    log.commit(LogEvent::StepStarted {
        run_id: r2.clone(),
        step_index: 1,
        model_id: "local/unknown-window".into(),
        started_at: now.clone(),
    })
    .unwrap();
    let a2 = item_id_for_number(log.state().next_item_num());
    log.commit(LogEvent::HistoryNode {
        node: HistoryNode {
            id: a2.clone(),
            parent_id: Some(u2.clone()),
            run_id: Some(r2.clone()),
            step_index: Some(1),
            created_at: now.clone(),
            payload: NodePayload::Assistant(AssistantNode {
                origin: ModelOrigin {
                    provider: "local".into(),
                    api: "openai-chat".into(),
                    model: "unknown-window".into(),
                    endpoint: None,
                },
                content: vec![AssistantBlock::ToolCall {
                    id: "call_nested".into(),
                    name: "read".into(),
                    arguments: json!({"path": "crates/sub/lib.rs"}),
                }],
                tool_origins: BTreeMap::from([("call_nested".into(), ToolOrigin::Builtin)]),
                item_ids: vec![a2.clone()],
            }),
        },
    })
    .unwrap();

    let nested_agents_art = log
        .artifacts()
        .write_text("# Subdirectory AGENTS.md\nAlways run local checks.")
        .unwrap();
    let tr2 = item_id_for_number(log.state().next_item_num());
    log.commit(LogEvent::HistoryNode {
        node: HistoryNode {
            id: tr2.clone(),
            parent_id: Some(a2.clone()),
            run_id: Some(r2.clone()),
            step_index: Some(1),
            created_at: now.clone(),
            payload: NodePayload::ToolResult(ToolResultNode {
                call_id: "call_nested".into(),
                tool_name: "read".into(),
                origin: ToolOrigin::Builtin,
                content: "pub fn helper() {}".into(),
                is_error: false,
                truncated: false,
                artifact_id: None,
                original_bytes: Some(18),
                original_lines: Some(1),
                target_path: Some("crates/sub/lib.rs".into()),
                details: None,
                approval_id: None,
                approval_outcome: None,
                discovered_instructions: vec![DiscoveredInstruction {
                    path: "crates/sub/AGENTS.md".into(),
                    sha256: "abc123".into(),
                    artifact_id: nested_agents_art.id.clone(),
                }],
            }),
        },
    })
    .unwrap();
    let step_ctx = StepContextSummary {
        prefix_hash: "sha256:11223344".into(),
        budget_source: BudgetSource::Estimated,
        input_tokens: 450,
        breakdown: ContextBreakdownSummary {
            system: 150,
            tools: 200,
            history: 100,
        },
        pruned_count: 0,
        thinking_stripped_count: 0,
    };
    let step_usage = Usage {
        input_tokens: Some(460),
        output_tokens: Some(30),
        cache_read_tokens: Some(300),
        cache_write_tokens: None,
        reasoning_tokens: None,
        total_tokens: Some(490),
    };
    let step_receipt = log
        .commit(LogEvent::StepCompleted(StepCompletedEvent {
            summary: StepSummary {
                step_index: 1,
                run_id: r2.clone(),
                session_id: source_id.clone(),
                status: StepStatus::Completed,
                model_id: "local/unknown-window".into(),
                usage: step_usage,
                finish_reason: Some(StepFinishReason::ToolCalls),
                item_ids: vec![a2.clone()],
                retry_count: 0,
                started_at: now.clone(),
                completed_at: None, // verifies fallback to commit timestamp
                model_duration_ms: None,
                tool_duration_ms: None,
                context: None,
            },
            head_before: None, // verifies None head_before is preserved verbatim
            context: Some(step_ctx.clone()),
        }))
        .unwrap();
    assert_eq!(
        log.state().last_step_telemetry(),
        Some(&LastStepTelemetry {
            head_before: None,
            model_id: "local/unknown-window".into(),
            usage: step_usage,
            completed_at: step_receipt.timestamp.clone(),
            context: Some(step_ctx),
            record_seq: step_receipt.record_seq,
        })
    );
    assert!(
        !log.state()
            .has_context_invalidation_after(step_receipt.record_seq)
    );

    log.commit(LogEvent::RunSettled {
        run: Run {
            id: r2,
            session_id: source_id.clone(),
            status: RunStatus::Completed,
            max_steps: 4,
            step_count: 1,
            current_step_index: None,
            required_action: None,
            output_text: None,
            incomplete_reason: None,
            error: None,
            usage: step_usage,
            created_at: now.clone(),
            started_at: Some(now.clone()),
            completed_at: Some(now.clone()),
        },
    })
    .unwrap();
    assert!(
        !log.state()
            .has_context_invalidation_after(step_receipt.record_seq)
    );

    let store = SessionStore::new(&store_root);

    // Fork BEFORE compaction: baseline is env_1, latest is env_2, and DiscoveredInstruction artifact is preserved!
    let pre_compact_fork = store
        .fork(
            &source_id,
            ForkOptions {
                from_item_id: None,
                title: Some("Pre-compact fork".into()),
                metadata: None,
            },
        )
        .unwrap();
    let pre_fork_state = store.read_state(&pre_compact_fork.id).unwrap();
    assert_eq!(pre_fork_state.window_baseline_env(), Some(&env_1));
    assert_eq!(pre_fork_state.latest_environment_snapshot(), Some(&env_2));

    // 3. Commit CompactionNode comp_1 while env_2 is active -> invalidates step anchor & advances baseline to env_2!
    let comp_1 = item_id_for_number(log.state().next_item_num());
    log.commit(LogEvent::HistoryNode {
        node: HistoryNode {
            id: comp_1.clone(),
            parent_id: Some(tr2.clone()),
            run_id: None,
            step_index: None,
            created_at: now.clone(),
            payload: NodePayload::Compaction(CompactionNode {
                trigger: ContextTrigger::Auto,
                is_split_run: false,
                summarized_through: a1.clone(),
                retained_from: u2.clone(),
                summary: "Summary under env_2".into(),
                working_set: WorkingSet {
                    nested_instructions: vec!["crates/sub/AGENTS.md".into()],
                    ..WorkingSet::default()
                },
                focus_instructions: None,
                tokens_before: Some(5000),
                tokens_after: Some(1200),
            }),
        },
    })
    .unwrap();
    assert!(
        log.state()
            .has_context_invalidation_after(step_receipt.record_seq)
    );
    assert_eq!(log.state().window_baseline_env(), Some(&env_2));

    // 4. Switch model AGAIN after compaction (env_3):
    //    window_baseline_env MUST remain env_2 (frozen at comp_1), while latest becomes env_3!
    let env_3 = make_env(&log, "env-3", "openai/gpt-5", Some(400_000), "feat/ctx-v2");
    log.commit(LogEvent::EnvironmentSnapshot(env_3.clone()))
        .unwrap();
    assert_eq!(log.state().window_baseline_env(), Some(&env_2));
    assert_eq!(log.state().latest_environment_snapshot(), Some(&env_3));

    // Fork AFTER compaction & post-compaction model switch: child must preserve baseline=env_2 AND latest=env_3!
    let post_compact_fork = store
        .fork(
            &source_id,
            ForkOptions {
                from_item_id: None,
                title: Some("Post-compact fork".into()),
                metadata: None,
            },
        )
        .unwrap();

    // 5. Multi-branch checkout: rewind to a1 (before comp_1) -> baseline reverts to env_1!
    let seq_before_checkout = log.state().record_seq();
    log.commit(LogEvent::BranchSelected {
        head_node_id: Some(a1.clone()),
    })
    .unwrap();
    assert!(
        log.state()
            .has_context_invalidation_after(seq_before_checkout)
    );
    assert_eq!(log.state().window_baseline_env(), Some(&env_1));
    assert_eq!(log.state().latest_environment_snapshot(), Some(&env_3));
    assert_eq!(
        log.state().window_baseline_env_at(Some(&comp_1)),
        Some(&env_2)
    );
    assert_eq!(log.state().window_baseline_env_at(Some(&u1)), Some(&env_1));

    // Build a second branch off a1 and compact it under env_3, then switch to env_4:
    let (_r3, _u3, a3) = commit_simple_exchange(&mut log, "Branch B prompt", "Branch B answer");
    let comp_2 = item_id_for_number(log.state().next_item_num());
    log.commit(LogEvent::HistoryNode {
        node: HistoryNode {
            id: comp_2.clone(),
            parent_id: Some(a3),
            run_id: None,
            step_index: None,
            created_at: Timestamp::now_utc(),
            payload: NodePayload::Compaction(CompactionNode {
                trigger: ContextTrigger::Manual,
                is_split_run: false,
                summarized_through: a1.clone(),
                retained_from: _u3,
                summary: "Summary on branch B under env_3".into(),
                working_set: WorkingSet::default(),
                focus_instructions: None,
                tokens_before: None,
                tokens_after: None,
            }),
        },
    })
    .unwrap();
    let env_4 = make_env(
        &log,
        "env-4",
        "anthropic/claude-opus-4-5",
        Some(200_000),
        "release",
    );
    log.commit(LogEvent::EnvironmentSnapshot(env_4.clone()))
        .unwrap();
    assert_eq!(log.state().window_baseline_env(), Some(&env_3));
    assert_eq!(log.state().latest_environment_snapshot(), Some(&env_4));

    // Checkout back to comp_1 branch -> baseline deterministically returns to env_2!
    log.commit(LogEvent::BranchSelected {
        head_node_id: Some(comp_1),
    })
    .unwrap();
    assert_eq!(log.state().window_baseline_env(), Some(&env_2));

    // Close and DELETE source session -> verify both forked sessions remain 100% self-contained!
    log.close().unwrap();
    store.delete(&source_id).unwrap();

    let post_fork_state = store.read_state(&post_compact_fork.id).unwrap();
    assert_eq!(post_fork_state.window_baseline_env(), Some(&env_2));
    assert_eq!(post_fork_state.latest_environment_snapshot(), Some(&env_3));

    // Verify all frozen env artifacts and nested DiscoveredInstruction artifact exist in forked child!
    let post_arts = store.artifacts(&post_compact_fork.id);
    let baseline_frozen: FrozenEnvironment =
        post_arts.read_json(&env_2.snapshot_artifact_id).unwrap();
    assert_eq!(baseline_frozen.base_system_prompt, "env-2");
    let latest_frozen: FrozenEnvironment =
        post_arts.read_json(&env_3.snapshot_artifact_id).unwrap();
    assert_eq!(latest_frozen.base_system_prompt, "env-3");
    let nested_lines = post_arts.read_lines(&nested_agents_art.id, 1, 10).unwrap();
    assert_eq!(
        nested_lines.lines,
        vec!["# Subdirectory AGENTS.md", "Always run local checks."]
    );
}
