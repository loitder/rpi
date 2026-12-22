//! Pure synchronous `rpi-session` walkthrough (zero `tokio`, zero network).
//!
//! Demonstrates direct usage of the Schema v4 storage layer:
//! - Workspace identity detection (`detect_workspace_identity`)
//! - Lazy `Draft` creation and atomic materialization (`SessionLog`)
//! - Appending conversation nodes (`UserNode`, `AssistantNode`)
//! - Externalized artifacts (`ArtifactStore::write_text` & `read_lines`)
//! - Lock-free `SessionStore` queries, prefix resolution, `fork`, redacted `export`, `repair`, and `gc`
//!
//! Run with:
//! `cargo run -p rpi-session --example store_walkthrough`

use rpi_protocol::{
    ExportFormat, GcOptions, InputDelivery, RepairTarget, Run, RunStatus, SessionModelRef,
    SessionOrigin, SessionStorage, StepFinishReason, StepStatus, StepSummary, Timestamp,
    TitleSource, Usage,
};
use rpi_session::{
    AssistantBlock, AssistantNode, CreateSessionOptions, ExportOptions, ForkOptions, HistoryNode,
    LogEvent, ModelOrigin, NodeKind, RunAcceptedEvent, SessionListQuery, SessionLog,
    SessionMetadataPatch, SessionStore, StepCompletedEvent, StoredPart, TitleUpdate, UserNode,
    detect_workspace_identity, item_id_for_number,
};
use std::collections::BTreeMap;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let store_root = tmp.path().join("sessions");
    let cwd = std::env::current_dir()?;
    let workspace = detect_workspace_identity(&cwd)?;
    println!(
        "Detected workspace: project_id={} repo_root={:?} git_branch={:?}",
        workspace.project_id, workspace.repo_root, workspace.git_branch
    );

    // 1. Create a Draft session — zero directories created on disk yet.
    let opts = CreateSessionOptions {
        session_id: None,
        origin: SessionOrigin::User,
        cwd,
        workspace: Some(workspace.clone()),
        title: None,
        model: SessionModelRef {
            id: "anthropic/claude-sonnet-4-5".into(),
            provider: Some("anthropic".into()),
        },
        metadata: BTreeMap::new(),
        memory_artifact_limit_bytes: None,
    };
    let mut log = SessionLog::create_draft(&store_root, opts)?;
    let sid = log.state().session_id().clone();
    println!(
        "\n[1] Created Draft {} | storage={:?} | dir_exists={}",
        sid,
        log.storage(),
        store_root.join(sid.as_str()).exists()
    );

    // 2. Write a text artifact while still in Draft (buffered in memory until materialization).
    let art = log
        .artifacts()
        .write_text("stdout line 1\nstdout line 2\nstdout line 3\n")?;
    println!(
        "[2] Buffered Draft artifact {} ({} bytes, {:?} lines)",
        art.id, art.bytes, art.lines
    );

    // 3. First substantive commit atomically materializes `<store_root>/<sid>/` + flushes artifact!
    let now = Timestamp::now_utc();
    let run_id = log.state().next_run_id();
    let user_prompt = "Explain Schema v4 session storage";
    let assistant_reply = "Schema v4 stores events.jsonl, meta.json, artifacts/, and backups/. (demo key: sk-abcdefghijklmnopqrstuv)";

    let accept = log.commit(LogEvent::RunAccepted(RunAcceptedEvent {
        run_id: run_id.clone(),
        parts: vec![StoredPart::Text {
            text: user_prompt.into(),
        }],
        max_steps: 4,
        created_at: now.clone(),
    }))?;
    assert_eq!(log.storage(), SessionStorage::Persisted);

    log.commit(LogEvent::SessionMetadataUpdated(SessionMetadataPatch {
        title: Some(TitleUpdate {
            value: "Schema v4 Demo".into(),
            source: TitleSource::Fallback,
        }),
        metadata: None,
        archive: None,
        model: None,
        updated_at: now.clone(),
    }))?;
    log.commit(LogEvent::RunStarted {
        run_id: run_id.clone(),
        started_at: now.clone(),
    })?;

    let n1 = item_id_for_number(log.state().next_item_num());
    log.commit(LogEvent::HistoryNode {
        node: HistoryNode {
            id: n1.clone(),
            parent_id: None,
            run_id: Some(run_id.clone()),
            step_index: Some(1),
            created_at: now.clone(),
            kind: NodeKind::User(UserNode {
                delivery: InputDelivery::Prompt,
                input_id: Some(accept.record_seq.to_string()),
                parts: vec![StoredPart::Text {
                    text: user_prompt.into(),
                }],
                skill: None,
                env_delta: None,
            }),
        },
    })?;

    log.commit(LogEvent::StepStarted {
        run_id: run_id.clone(),
        step_index: 1,
        model_id: "anthropic/claude-sonnet-4-5".into(),
        started_at: now.clone(),
    })?;

    let n2 = item_id_for_number(log.state().next_item_num());
    log.commit(LogEvent::HistoryNode {
        node: HistoryNode {
            id: n2.clone(),
            parent_id: Some(n1.clone()),
            run_id: Some(run_id.clone()),
            step_index: Some(1),
            created_at: now.clone(),
            kind: NodeKind::Assistant(AssistantNode {
                origin: ModelOrigin {
                    provider: "anthropic".into(),
                    api: "anthropic-messages".into(),
                    model: "claude-sonnet-4-5".into(),
                    endpoint: None,
                },
                content: vec![AssistantBlock::Text {
                    text: assistant_reply.into(),
                }],
                item_ids: vec![n2.clone()],
                tool_origins: BTreeMap::new(),
            }),
        },
    })?;

    let usage = Usage {
        input_tokens: Some(40),
        output_tokens: Some(20),
        cache_read_tokens: None,
        cache_write_tokens: None,
        reasoning_tokens: None,
        total_tokens: Some(60),
    };
    log.commit(LogEvent::StepCompleted(StepCompletedEvent {
        summary: StepSummary {
            step_index: 1,
            run_id: run_id.clone(),
            session_id: sid.clone(),
            status: StepStatus::Completed,
            model_id: "anthropic/claude-sonnet-4-5".into(),
            usage,
            finish_reason: Some(StepFinishReason::Stop),
            item_ids: vec![n2.clone()],
            retry_count: 0,
            started_at: now.clone(),
            completed_at: Some(now.clone()),
            model_duration_ms: None,
            tool_duration_ms: None,
            context: None,
        },
        head_before: Some(n1),
        context: None,
    }))?;
    log.commit(LogEvent::RunSettled {
        run: Run {
            id: run_id,
            session_id: sid.clone(),
            status: RunStatus::Completed,
            max_steps: 4,
            step_count: 1,
            current_step_index: None,
            required_action: None,
            output_text: Some(assistant_reply.into()),
            incomplete_details: None,
            error: None,
            usage,
            created_at: now.clone(),
            started_at: Some(now.clone()),
            completed_at: Some(now),
        },
    })?;
    println!(
        "[3] Materialized {} | storage={:?} | record_seq={} | active_nodes={}",
        sid,
        log.storage(),
        log.state().record_seq().value(),
        log.state().active_nodes().len()
    );

    // Drop the exclusive writer handle so offline lock-checking operations (repair/gc) can access it.
    drop(log);

    // 4. Lock-free SessionStore operations: list, resolve_prefix, read artifact lines, fork, export, repair, gc.
    let store = SessionStore::new(&store_root);

    let listed = store.list(SessionListQuery {
        project_id: Some(workspace.project_id),
        include_empty: true,
        ..Default::default()
    })?;
    println!(
        "\n[4] SessionStore::list(project_id) => {} session(s): {:?}",
        listed.data.len(),
        listed
            .data
            .iter()
            .map(|s| s.id.as_str())
            .collect::<Vec<_>>()
    );

    let prefix = &sid.as_str()[..10];
    let resolved = store.resolve_prefix(prefix)?;
    println!("[5] resolve_prefix({prefix:?}) => {resolved}");

    let lines = store.artifacts(&sid).read_lines(&art.id, 2, 1)?;
    println!(
        "[6] Artifact {} line 2/{} => {:?}",
        art.id, lines.total_lines, lines.lines
    );

    let forked = store.fork(
        &sid,
        ForkOptions {
            from_item_id: Some(n2),
            title: Some("Forked Branch".into()),
            metadata: None,
        },
    )?;
    println!(
        "[7] Forked {} -> {} (parent={:?})",
        sid,
        forked.id,
        forked.origin.parent_session_id()
    );

    let exported = store.export(
        &sid,
        ExportOptions {
            format: ExportFormat::Markdown,
            redact: true,
        },
    )?;
    println!(
        "[8] Redacted Markdown export ({} bytes, secret masked={}):\n---\n{}\n---",
        exported.content.len(),
        !exported.content.contains("sk-abcdefghijklmnopqrstuv"),
        exported.content.trim()
    );

    let repair = store.repair(RepairTarget::All)?;
    let gc = store.gc(GcOptions {
        dry_run: true,
        clean_orphan_tmp: true,
        ..Default::default()
    })?;
    println!(
        "[9] Repair scanned={} | GC dry_run reclaimed_bytes={}",
        repair.scanned, gc.reclaimed_bytes
    );

    Ok(())
}
