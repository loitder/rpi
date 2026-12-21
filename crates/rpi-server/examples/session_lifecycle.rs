//! End-to-end Session Management walkthrough over `rpi-server` + `rpi-client`.
//!
//! Demonstrates every core feature of the Schema v4 session management design completely offline
//! (using `ScriptedAdapter`, zero API keys or network calls):
//!
//! 1. Draft lazy materialization (zero disk files until first run)
//! 2. First run auto-materialization + deterministic auto-title + directory layout inspection
//! 3. Short prefix resolution (`resolve_session_prefix`) & workspace/query listing (`list_sessions`)
//! 4. Conversation tree (`session_tree`), in-place branch `checkout`, and independent `fork`
//! 5. Externalized text artifact download & line pagination (`read_artifact_bytes` / `read_artifact_lines`)
//! 6. Secret-redacted Markdown export (`export_session`)
//! 7. Close, offline rename/archive, `repair_sessions`, `gc_sessions`, and LRU eviction (`max_loaded_sessions`)
//!
//! Run with:
//! `cargo run -p rpi-server --example session_lifecycle`

use rpi_ai::{
    ApiKind, Auth, BlockKind, Client as AiClient, ContentDelta, Model, ProviderOptions, StopReason,
    Usage as AiUsage,
    api::scripted::{ScriptStep, ScriptedAdapter},
    stream::AdapterEvent,
};
use rpi_client::{
    ArtifactLinesQuery, Client, CloseMode, ExportSessionQuery, ListSessionsQuery, TreeItems,
};
use rpi_protocol::{
    ArchivedFilter, CheckoutRequest, CreateSessionRequest, ExportFormat, ForkSessionRequest,
    GcOptions, Input, RepairTarget, StartRunRequest, UpdateSessionRequest,
};
use rpi_server::{
    BoundAddr, HttpServer, ListenAddr, ModelProfile, ModelRegistry, ServerConfig, ServerCore,
};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::Path,
    sync::Arc,
};
use tokio::sync::oneshot;

fn text_script(reply: &str) -> Vec<ScriptStep> {
    vec![
        ScriptStep::Event(AdapterEvent::BlockStart {
            index: 0,
            kind: BlockKind::Text,
        }),
        ScriptStep::Event(AdapterEvent::BlockDelta {
            index: 0,
            delta: ContentDelta::Text(reply.into()),
        }),
        ScriptStep::Event(AdapterEvent::BlockEnd {
            index: 0,
            replay: None,
        }),
        ScriptStep::Event(AdapterEvent::Usage(AiUsage {
            input_tokens: Some(42),
            output_tokens: Some(18),
            cache_read_tokens: None,
            cache_write_tokens: None,
            reasoning_tokens: None,
        })),
        ScriptStep::Event(AdapterEvent::Done {
            reason: StopReason::Stop,
        }),
    ]
}

fn build_demo_registry() -> Result<ModelRegistry, Box<dyn std::error::Error>> {
    let adapter = ScriptedAdapter::new(
        ApiKind::OpenAiChat,
        vec![
            // Run 1: includes a fake secret to demonstrate automatic redaction during export.
            text_script(
                "Analyzed auth middleware. Found leaked token sk-demo1234567890abcdef in logs.",
            ),
            // Run 2 (Branch A)
            text_script("Branch A: rotated secret and added regression test."),
            // Run 3 (Branch B after checkout)
            text_script("Branch B: moved secret into ${ENV_VAR} expansion."),
            // Extra runs for LRU eviction demo (Sessions 2 & 3)
            text_script("Second session reply."),
            text_script("Third session reply."),
        ],
    );
    let mut model = Model::new("offline", "demo-model", ApiKind::OpenAiChat);
    model.capabilities.tool_calling = true;
    model.context_window = Some(128_000);
    model.max_output_tokens = Some(8_192);
    let ai_client = AiClient::builder()
        .provider(ProviderOptions::new(
            "offline",
            "http://localhost/v1",
            Auth::None,
        ))
        .model(model.clone())
        .adapter(adapter)
        .build()?;
    Ok(ModelRegistry::new().with_profile(ModelProfile::new(model, ai_client).as_default()))
}

fn list_dir_entries(path: &Path) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(path) else {
        return Vec::new();
    };
    let mut names: Vec<String> = rd
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let workspace = tmp.path().join("my-repo");
    let sessions_dir = tmp.path().join("sessions");
    std::fs::create_dir_all(&workspace)?;

    // Start an in-process HTTP server with Draft lazy materialization and max_loaded_sessions = 2.
    let mut cfg = ServerConfig::new(&workspace, &sessions_dir);
    cfg.listen = ListenAddr::Tcp(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0));
    cfg.sessions.lazy_materialize = true;
    cfg.sessions.max_loaded_sessions = 2;

    let core = Arc::new(ServerCore::new(cfg, build_demo_registry()?)?);
    let server = HttpServer::bind(core).await?;
    let BoundAddr::Tcp(addr) = server.local_addr().clone() else {
        unreachable!();
    };
    let (tx, rx) = oneshot::channel();
    let serve_task = tokio::spawn(async move {
        let _ = server
            .serve_with_shutdown(async move {
                let _ = rx.await;
            })
            .await;
    });

    let client = Client::connect(format!("http://{addr}"), None)?;

    // =========================================================================
    // 1. Draft Lazy Materialization
    // =========================================================================
    println!("=== 1. Draft Lazy Materialization ===");
    let draft = client
        .create_session(CreateSessionRequest {
            cwd: Some(workspace.display().to_string()),
            ..Default::default()
        })
        .await?;
    let sid = draft.id.clone();
    println!(
        "Created {} | storage={:?} | loaded={} | on_disk={}",
        sid,
        draft.storage,
        draft.loaded,
        sessions_dir.join(sid.as_str()).exists()
    );

    let default_list = client.list_sessions(ListSessionsQuery::new()).await?;
    let with_empty = client
        .list_sessions(ListSessionsQuery::new().with_include_empty(true))
        .await?;
    println!(
        "list_sessions(default) => {} session(s); list_sessions(includeEmpty=true) => {} session(s)",
        default_list.data.len(),
        with_empty.data.len()
    );

    // =========================================================================
    // 2. First Run Auto-Materialization + Auto-Title + Schema v4 Directory
    // =========================================================================
    println!("\n=== 2. First Run -> Materializes to Schema v4 Directory ===");
    let run1 = client
        .start_run(
            &sid,
            StartRunRequest {
                input: Input::text("Audit auth middleware for leaked tokens"),
                max_steps: None,
                options: None,
            },
            Some("example-run-1"),
        )
        .await?;
    let done1 = client.wait_run(&sid, &run1.id, 10_000).await?;
    let after_run1 = client.get_session(&sid).await?;
    println!(
        "Run {} => {:?}: {:?}",
        done1.id, done1.status, done1.output_text
    );
    println!(
        "Session {} | storage={:?} | auto-title={:?} ({:?}) | runs={} | items={}",
        after_run1.id,
        after_run1.storage,
        after_run1.title,
        after_run1.title_source,
        after_run1.run_count,
        after_run1.item_count
    );
    println!(
        "On-disk layout `{}` => {:?}",
        sid,
        list_dir_entries(&sessions_dir.join(sid.as_str()))
    );

    // =========================================================================
    // 3. Prefix Resolution & Project-Root / Search Query
    // =========================================================================
    println!("\n=== 3. Prefix Resolution & Search ===");
    let short_prefix = &sid.as_str()[..10];
    let resolved = client.resolve_session_prefix(short_prefix).await?;
    println!(
        "resolve_session_prefix({short_prefix:?}) => {}",
        resolved.session_id
    );

    let searched = client
        .list_sessions(
            ListSessionsQuery::new()
                .with_project_cwd(workspace.display().to_string())
                .with_query("middleware"),
        )
        .await?;
    println!(
        "list_sessions(projectCwd, q=\"middleware\") => {} match(es)",
        searched.data.len()
    );

    // =========================================================================
    // 4. Conversation Tree, In-Place Branch Checkout, and Fork
    // =========================================================================
    println!("\n=== 4. Conversation Tree, Checkout & Fork ===");
    // Run 2 extends Branch A.
    let run2 = client
        .start_run(
            &sid,
            StartRunRequest {
                input: Input::text("Rotate the token and add a test"),
                max_steps: None,
                options: None,
            },
            None,
        )
        .await?;
    let _ = client.wait_run(&sid, &run2.id, 10_000).await?;

    // Inspect tree and checkout back to Run 1's assistant node to explore Branch B.
    let tree_before = client.session_tree(&sid, TreeItems::Omit).await?;
    let branch_point = tree_before.nodes[1].item_id.clone();
    let checked = client
        .checkout_session(
            &sid,
            CheckoutRequest {
                item_id: Some(branch_point.clone()),
            },
        )
        .await?;
    println!("Checked out branch point => {:?}", checked.head_item_id);

    // Run 3 creates an alternate branch from `branch_point` while preserving Branch A in the tree.
    let run3 = client
        .start_run(
            &sid,
            StartRunRequest {
                input: Input::text("Alternative: move secret to ENV_VAR"),
                max_steps: None,
                options: None,
            },
            None,
        )
        .await?;
    let _ = client.wait_run(&sid, &run3.id, 10_000).await?;

    let tree_after = client.session_tree(&sid, TreeItems::Omit).await?;
    println!(
        "Tree now has {} nodes (head={:?}):",
        tree_after.nodes.len(),
        tree_after.head_item_id
    );
    for node in &tree_after.nodes {
        let mark = if tree_after.head_item_id.as_ref() == Some(&node.item_id) {
            "●"
        } else if node.on_active_path {
            "◆"
        } else {
            "○"
        };
        println!(
            "  {mark} {} <- {:?} [{:?}] {}",
            node.item_id,
            node.parent_item_id
                .as_ref()
                .map_or("root", |id| id.as_str()),
            node.node_kind,
            node.preview.as_deref().unwrap_or("")
        );
    }

    // Fork into a brand-new independent child session.
    let forked = client
        .fork_session(
            &sid,
            ForkSessionRequest {
                from_item_id: Some(branch_point),
                title: Some("Forked Auth Investigation".into()),
                metadata: None,
            },
        )
        .await?;
    println!(
        "Forked child {} | parent={:?} | loaded={}",
        forked.id,
        forked.origin.parent_session_id(),
        forked.loaded
    );

    // =========================================================================
    // 5. Externalized Artifact Read & Line Pagination
    // =========================================================================
    println!("\n=== 5. Artifact Bytes & Line Pagination ===");
    let art_dir = sessions_dir.join(sid.as_str()).join("artifacts");
    std::fs::create_dir_all(&art_dir)?;
    let art_id: rpi_protocol::ArtifactId = "art_buildlog01".parse()?;
    std::fs::write(
        art_dir.join(format!("{art_id}.txt")),
        "line 1: cargo check\nline 2: compiling rpi-session\nline 3: finished ok\n",
    )?;
    let raw = client.read_artifact_bytes(&sid, &art_id).await?;
    let page = client
        .read_artifact_lines(
            &sid,
            &art_id,
            ArtifactLinesQuery {
                offset: 2,
                limit: 1,
            },
        )
        .await?;
    println!(
        "Artifact {} | media_type={} | total_bytes={} | line 2/3 => {:?}",
        art_id,
        raw.media_type,
        raw.bytes.len(),
        page.lines
    );

    // =========================================================================
    // 6. Redacted Markdown Export
    // =========================================================================
    println!("\n=== 6. Secret-Redacted Markdown Export ===");
    let exported = client
        .export_session(
            &sid,
            ExportSessionQuery {
                format: ExportFormat::Markdown,
                redact: true,
            },
        )
        .await?;
    println!(
        "Exported {} bytes | contains raw secret? {} | contains [REDACTED]? {}",
        exported.content.len(),
        exported.content.contains("sk-demo1234567890abcdef"),
        exported.content.contains("[REDACTED]")
    );

    // =========================================================================
    // 7. Offline Rename/Archive, Repair, GC & LRU Eviction
    // =========================================================================
    println!("\n=== 7. Close -> Offline Patch -> Repair -> GC -> LRU Eviction ===");
    client.close_session(&sid, CloseMode::Graceful).await?;
    let archived = client
        .update_session(
            &sid,
            UpdateSessionRequest {
                title: Some("Auth Audit (Archived)".into()),
                archived: Some(true),
                ..Default::default()
            },
        )
        .await?;
    println!(
        "Offline patched {} | loaded={} | title={:?} | archived={}",
        archived.id,
        archived.loaded,
        archived.title,
        archived.archived_at.is_some()
    );

    let repair = client.repair_sessions(RepairTarget::All).await?;
    println!(
        "Repair(All) => scanned={}, rebuilt_meta={}, corrupt={}",
        repair.scanned,
        repair.rebuilt_meta.len(),
        repair.corrupt.len()
    );

    let gc = client
        .gc_sessions(GcOptions {
            dry_run: true,
            clean_orphan_tmp: true,
            ..Default::default()
        })
        .await?;
    println!(
        "GC(dry_run) => removable_sessions={}, reclaimed_bytes={}",
        gc.removed_sessions.len(),
        gc.reclaimed_bytes
    );

    // Demonstrate LRU eviction with max_loaded_sessions = 2:
    // Re-open `sid` (1), create + materialize s2 (2), then create s3 -> evicts `sid` automatically!
    client.open_session(&sid, Default::default()).await?;
    let s2 = client
        .create_session(CreateSessionRequest {
            cwd: Some(workspace.display().to_string()),
            ..Default::default()
        })
        .await?;
    let r = client
        .start_run(
            &s2.id,
            StartRunRequest {
                input: Input::text("session 2"),
                max_steps: None,
                options: None,
            },
            None,
        )
        .await?;
    client.wait_run(&s2.id, &r.id, 10_000).await?;

    let s3 = client
        .create_session(CreateSessionRequest {
            cwd: Some(workspace.display().to_string()),
            ..Default::default()
        })
        .await?;
    let r = client
        .start_run(
            &s3.id,
            StartRunRequest {
                input: Input::text("session 3"),
                max_steps: None,
                options: None,
            },
            None,
        )
        .await?;
    client.wait_run(&s3.id, &r.id, 10_000).await?;

    let info = client.info().await?;
    let sid_after_lru = client.get_session(&sid).await?;
    let all_sessions = client
        .list_sessions(ListSessionsQuery::new().with_archived(ArchivedFilter::All))
        .await?;
    println!(
        "After 3rd loaded session (max_loaded_sessions=2): loaded_sessions={} | oldest {} loaded={} | total on disk={}",
        info.loaded_sessions,
        sid,
        sid_after_lru.loaded,
        all_sessions.data.len()
    );

    let _ = tx.send(());
    let _ = serve_task.await;
    Ok(())
}
