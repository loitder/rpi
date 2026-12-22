//! Four-layer context governance engine:
//! - **Layer 1**: Stage A per-tool truncation & binary offloading (`wrap_tool_for_stage_a`,
//!   `enforce_stage_a`) + Stage B per-step batch folding & subdirectory `AGENTS.md` freezing
//!   (`fold_step_tool_batch`).
//! - **Layer 2**: Cache-aware two-tier (`Superseded` -> `Aged`) historical tool output pruning
//!   (`evaluate_prune`).
//! - **Layer 3**: Cache-Safe fast-path & pre-shrunk slow-path anchored 5-section compaction with
//!   `Split-Run` support and deterministic `WorkingSet` extraction.
//! - **Layer 4**: Bounded 2-level in-step `ContextOverflow` recovery and 2-strike thrashing
//!   circuit breaker (`OverflowController`).

use super::{
    BuildEnvironment, ContextOptions, SessionContext,
    budget::{
        IMAGE_TOKEN_BUCKET, MESSAGE_ENVELOPE_TOKENS, WindowBudget, estimate_text_tokens,
        timestamp_to_unix_seconds,
    },
    build::{count_lines, format_human_bytes},
    build_session_context, canonical_model_id,
};
use crate::SessionError;
use base64::Engine as _;
use rpi_agent::{
    AgentToolResult, CancellationToken, DynamicTool, RegisteredTool, ToolContext, ToolError,
};
use rpi_ai::{
    ApiKind, AssistantContent, AssistantMessage, Client, Context as AiContext, Message, Model,
    RequestControl, RequestOptions, StopReason, SystemBlock, ToolCall, UserContent, UserMessage,
    canonicalize_json_value,
};
use rpi_protocol::{
    ArtifactId, ContextBreakdown, ContextTrigger, ItemId, PruneReason, Timestamp, ToolOrigin,
};
use rpi_session::{
    ArtifactStore, AssistantBlock, CompactionNode, DiscoveredInstruction, FrozenEnvironment,
    HistoryNode, NodePayload, PruneTarget, SessionState, StoredPart, ToolResultNode, WorkingSet,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
};

/// Reserved key inside `AgentToolResult.details` carrying Stage A -> Stage B -> `SessionOwner`
/// governance metadata; stripped before persisting user-visible `ToolResultNode.details`.
pub(crate) const RPI_META_KEY: &str = "_rpi_meta";

const STAGE_A_NOTICE_RESERVE_BYTES: usize = 256;
const STAGE_B_FOLD_CANDIDATE_MIN_BYTES: usize = 4_096;
const STAGE_B_PREVIEW_BYTES: usize = 2_048;
const MAX_NESTED_AGENTS_BYTES: u64 = 256 * 1024;
const PRUNE_MIN_CANDIDATE_BYTES: usize = 500;
const WORKING_SET_MAX_FILES: usize = 30;
const DEFAULT_UNKNOWN_WINDOW_PROTECT_TOKENS: u64 = 16_000;
const DEFAULT_UNKNOWN_WINDOW_KEEP_TOKENS: u64 = 12_000;

/// Strongly typed governance metadata carried from Stage A through Stage B into `SessionOwner`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ToolOutputMeta {
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<ArtifactId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_lines: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub discovered_instructions: Vec<DiscoveredInstruction>,
}

impl ToolOutputMeta {
    fn is_empty(&self) -> bool {
        !self.truncated
            && self.artifact_id.is_none()
            && self.original_bytes.is_none()
            && self.original_lines.is_none()
            && self.target_path.is_none()
            && self.discovered_instructions.is_empty()
    }
}

pub(crate) fn extract_tool_output_meta(details: &Option<Value>) -> ToolOutputMeta {
    details
        .as_ref()
        .and_then(Value::as_object)
        .and_then(|map| map.get(RPI_META_KEY))
        .and_then(|val| serde_json::from_value(val.clone()).ok())
        .unwrap_or_default()
}

pub(crate) fn attach_tool_output_meta(details: &mut Option<Value>, meta: &ToolOutputMeta) {
    if meta.is_empty() {
        if let Some(Value::Object(map)) = details {
            map.remove(RPI_META_KEY);
            if map.is_empty() {
                *details = None;
            }
        }
        return;
    }
    let meta_val = serde_json::to_value(meta).expect("ToolOutputMeta serializes cleanly");
    match details {
        Some(Value::Object(map)) => {
            map.insert(RPI_META_KEY.to_owned(), meta_val);
        }
        Some(other) => {
            let prev = other.take();
            let mut map = Map::new();
            if !prev.is_null() {
                map.insert("value".to_owned(), prev);
            }
            map.insert(RPI_META_KEY.to_owned(), meta_val);
            *details = Some(Value::Object(map));
        }
        None => {
            let mut map = Map::new();
            map.insert(RPI_META_KEY.to_owned(), meta_val);
            *details = Some(Value::Object(map));
        }
    }
}

/// Unpacks [`ToolOutputMeta`] from `AgentToolResult.details` and strips `"_rpi_meta"` from the
/// application-visible details map (returning `None` if no user fields remain).
#[must_use]
pub(crate) fn unpack_and_strip_tool_output_meta(
    details: Option<Value>,
) -> (ToolOutputMeta, Option<Map<String, Value>>) {
    let Some(val) = details else {
        return (ToolOutputMeta::default(), None);
    };
    let mut map = match val {
        Value::Object(map) => map,
        other => {
            let mut m = Map::new();
            m.insert("value".to_owned(), other);
            m
        }
    };
    let meta = map
        .remove(RPI_META_KEY)
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let cleaned = (!map.is_empty()).then_some(map);
    (meta, cleaned)
}

// =============================================================================
// Layer 1 · Stage A (Per-Tool Output Offloading & Truncation)
// =============================================================================

/// Wraps any [`RegisteredTool`] (Builtin, Extension, MCP, or Dynamic) with canonicalized JSON
/// Schema parameters and Stage A output offloading/truncation prior to `ToolResultStage::Raw`.
#[must_use]
pub(crate) fn wrap_tool_for_stage_a(
    inner: RegisteredTool,
    origin: ToolOrigin,
    artifacts: ArtifactStore,
    options: ContextOptions,
) -> RegisteredTool {
    let mut declaration = inner.declaration().clone();
    declaration.parameters = canonicalize_json_value(&declaration.parameters);
    let mode = inner.execution_mode();

    let mut dynamic = DynamicTool::new(declaration, move |call: ToolCall, context: ToolContext| {
        let inner = inner.clone();
        let origin = origin.clone();
        let artifacts = artifacts.clone();
        let options = options.clone();
        let call_snapshot = call.clone();
        Box::pin(async move {
            let raw_result = inner.execute(call, context).await?;
            tokio::task::spawn_blocking(move || {
                enforce_stage_a_sync(raw_result, &call_snapshot, &origin, &artifacts, &options)
            })
            .await
            .map_err(|err| ToolError::new(format!("stage A output governance task failed: {err}")))?
            .map_err(|err| ToolError::new(format!("stage A artifact write failed: {err}")))
        })
    });
    if let Some(exec_mode) = mode {
        dynamic = dynamic.with_execution_mode(exec_mode);
    }
    dynamic.into()
}

/// Idempotent Stage A check executed again after extension `after_tool_call` hooks run.
pub(crate) async fn recheck_stage_a_after_hook(
    result: AgentToolResult,
    call: ToolCall,
    origin: ToolOrigin,
    artifacts: ArtifactStore,
    options: ContextOptions,
) -> Result<AgentToolResult, SessionError> {
    tokio::task::spawn_blocking(move || {
        enforce_stage_a_sync(result, &call, &origin, &artifacts, &options)
    })
    .await
    .map_err(|err| SessionError::Faulted(format!("stage A recheck task failed: {err}")))?
}

pub(crate) fn enforce_stage_a_sync(
    mut result: AgentToolResult,
    call: &ToolCall,
    origin: &ToolOrigin,
    artifacts: &ArtifactStore,
    opts: &ContextOptions,
) -> Result<AgentToolResult, SessionError> {
    let mut meta = extract_tool_output_meta(&result.details);

    // 1. Offload MCP / binary image payloads embedded in `details["content"]` so base64 never
    //    bloats `events.jsonl` or model context.
    offload_mcp_binary_blocks(&mut result, &mut meta, artifacts)?;

    // Idempotency guard: if Stage A already truncated this output and an extension hook did not
    // expand it beyond the configured limits, return unchanged.
    let current_bytes = result.content.len();
    let current_lines = count_lines(&result.content);
    if meta.truncated
        && current_bytes <= opts.tool_output_max_bytes
        && current_lines <= opts.tool_output_max_lines.saturating_add(6)
    {
        attach_tool_output_meta(&mut result.details, &meta);
        return Ok(result);
    }

    if current_bytes > 0 && meta.original_bytes.is_none() {
        meta.original_bytes = Some(current_bytes as u64);
        meta.original_lines = Some(current_lines);
    }

    if current_bytes <= opts.tool_output_max_bytes && current_lines <= opts.tool_output_max_lines {
        attach_tool_output_meta(&mut result.details, &meta);
        return Ok(result);
    }

    // Output exceeds Stage A single-tool budget (`tool_output_max_bytes` or `tool_output_max_lines`).
    let orig_bytes = current_bytes as u64;
    let total_lines = current_lines;
    meta.truncated = true;
    meta.original_bytes = Some(orig_bytes);
    meta.original_lines = Some(total_lines);

    let raw_path = call
        .arguments
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or(".");
    let is_builtin = matches!(origin, ToolOrigin::Builtin);
    let is_workspace_read =
        is_builtin && call.name == "read" && !raw_path.starts_with("artifact://");
    let existing_artifact_uri_id =
        (is_builtin && call.name == "read" && rpi_policy::is_valid_artifact_uri(raw_path))
            .then(|| {
                raw_path
                    .strip_prefix("artifact://")
                    .and_then(|id| ArtifactId::try_new(id).ok())
            })
            .flatten();

    let use_head_only = is_builtin && matches!(call.name.as_str(), "read" | "grep" | "find" | "ls");
    let body_budget = opts
        .tool_output_max_bytes
        .saturating_sub(STAGE_A_NOTICE_RESERVE_BYTES)
        .max(256);

    // Strip duplicate oversized raw text from MCP `details["content"]` once externalized.
    scrub_oversized_mcp_details(&mut result.details, opts.tool_output_max_bytes);

    if use_head_only {
        let artifact_id = if is_workspace_read {
            None
        } else if let Some(existing_id) = existing_artifact_uri_id {
            Some(existing_id)
        } else {
            let stored = artifacts.write_text(&result.content)?;
            Some(stored.id)
        };
        if let Some(id) = &artifact_id {
            meta.artifact_id = Some(id.clone());
        }

        let (head_text, kept_lines) =
            take_head_lines(&result.content, opts.tool_output_max_lines, body_budget);
        let kept_bytes = head_text.len() as u64;
        let start_offset = call
            .arguments
            .get("offset")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&n| n >= 1)
            .unwrap_or(1);
        let end_line = start_offset.saturating_add(kept_lines.saturating_sub(1));
        let next_offset = end_line.saturating_add(1);

        let notice = if is_workspace_read {
            format!(
                "\n\n... [truncated: showing lines {start_offset}-{end_line} of {total_lines} ({} / {}); remaining lines {next_offset}-{total_lines} on disk] ...\n... [hint: use read(path=\"{raw_path}\", offset={next_offset}, limit=200) to continue] ...",
                format_human_bytes(kept_bytes),
                format_human_bytes(orig_bytes),
            )
        } else {
            let art_id = artifact_id
                .as_ref()
                .expect("non-workspace-read has artifact");
            format!(
                "\n\n... [truncated: showing lines 1-{kept_lines} of {total_lines} ({} / {}); full output saved as artifact://{art_id}] ...\n... [hint: use read(path=\"artifact://{art_id}\", offset={next_offset}, limit=200) to continue] ...",
                format_human_bytes(kept_bytes),
                format_human_bytes(orig_bytes),
            )
        };
        result.content =
            clamp_to_max_bytes(format!("{head_text}{notice}"), opts.tool_output_max_bytes);
    } else {
        let stored = artifacts.write_text(&result.content)?;
        let art_id = stored.id;
        meta.artifact_id = Some(art_id.clone());

        let head_line_cap = (opts.tool_output_max_lines * 2) / 5;
        let tail_line_cap = opts.tool_output_max_lines.saturating_sub(head_line_cap);
        let head_byte_cap = (body_budget * 2) / 5;
        let tail_byte_cap = body_budget.saturating_sub(head_byte_cap);

        let (head_text, head_count, tail_text, tail_count) = take_head_and_tail_lines(
            &result.content,
            head_line_cap.max(1),
            head_byte_cap.max(64),
            tail_line_cap.max(1),
            tail_byte_cap.max(64),
        );
        let omitted_lines = total_lines.saturating_sub(head_count.saturating_add(tail_count));
        let kept_bytes = (head_text.len() + tail_text.len()) as u64;
        let omitted_bytes = orig_bytes.saturating_sub(kept_bytes);
        let next_offset = head_count.saturating_add(1);

        let formatted = format!(
            "{head_text}\n\n... [truncated: omitted {omitted_lines} lines ({}); full output saved as artifact://{art_id}] ...\n... [hint: use read(path=\"artifact://{art_id}\", offset={next_offset}, limit=200) to inspect omitted lines] ...\n\n{tail_text}",
            format_human_bytes(omitted_bytes),
        );
        result.content = clamp_to_max_bytes(formatted, opts.tool_output_max_bytes);
    }

    attach_tool_output_meta(&mut result.details, &meta);
    Ok(result)
}

fn offload_mcp_binary_blocks(
    result: &mut AgentToolResult,
    meta: &mut ToolOutputMeta,
    artifacts: &ArtifactStore,
) -> Result<(), SessionError> {
    let Some(Value::Object(details_map)) = result.details.as_mut() else {
        return Ok(());
    };
    let Some(Value::Array(blocks)) = details_map.get_mut("content") else {
        return Ok(());
    };

    let mut rebuilt_lines: Vec<String> = Vec::with_capacity(blocks.len());
    let mut offloaded_any = false;

    for block in blocks.iter_mut() {
        let is_image = block.get("type").and_then(Value::as_str) == Some("image");
        let b64 = block.get("data").and_then(Value::as_str).map(str::to_owned);
        let mime = block
            .get("mimeType")
            .or_else(|| block.get("mediaType"))
            .and_then(Value::as_str)
            .map(str::to_owned);

        if is_image
            && let (Some(encoded), Some(media_type)) = (b64, mime)
            && !encoded.starts_with("artifact://")
            && let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(encoded.trim())
            && let Ok(stored) = artifacts.write_image(&media_type, &bytes)
        {
            offloaded_any = true;
            if meta.artifact_id.is_none() {
                meta.artifact_id = Some(stored.id.clone());
            }
            meta.original_bytes = Some(
                meta.original_bytes
                    .unwrap_or(0)
                    .saturating_add(stored.bytes),
            );
            if let Some(obj) = block.as_object_mut() {
                obj.remove("data");
                obj.insert(
                    "artifactUri".to_owned(),
                    Value::String(format!("artifact://{}", stored.id)),
                );
            }
            rebuilt_lines.push(format!(
                "[binary output saved as artifact://{} (media_type={}, {} bytes)]",
                stored.id, stored.media_type, stored.bytes
            ));
            continue;
        }

        if let Some(text) = block.get("text").and_then(Value::as_str) {
            rebuilt_lines.push(text.to_owned());
        } else {
            rebuilt_lines.push(block.to_string());
        }
    }

    if offloaded_any {
        result.content = rebuilt_lines.join("\n");
    }
    Ok(())
}

fn scrub_oversized_mcp_details(details: &mut Option<Value>, max_bytes: usize) {
    let Some(Value::Object(map)) = details.as_mut() else {
        return;
    };
    let Some(Value::Array(blocks)) = map.get_mut("content") else {
        return;
    };
    for block in blocks.iter_mut() {
        if let Some(obj) = block.as_object_mut()
            && let Some(Value::String(text)) = obj.get_mut("text")
            && text.len() > max_bytes
        {
            *text = format!("[truncated raw MCP text ({} bytes)]", text.len());
        }
    }
}

fn take_head_lines(text: &str, max_lines: usize, max_bytes: usize) -> (String, usize) {
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return (String::new(), 0);
    }
    let mut out = String::new();
    let mut kept = 0_usize;
    for line in lines.iter().take(max_lines) {
        let sep = usize::from(!out.is_empty());
        if out.len() + sep + line.len() > max_bytes {
            if out.is_empty() {
                let end = floor_char_boundary(line, max_bytes);
                out.push_str(&line[..end]);
                kept = 1;
            }
            break;
        }
        if sep > 0 {
            out.push('\n');
        }
        out.push_str(line);
        kept += 1;
    }
    (out, kept)
}

fn take_head_and_tail_lines(
    text: &str,
    head_max_lines: usize,
    head_max_bytes: usize,
    tail_max_lines: usize,
    tail_max_bytes: usize,
) -> (String, usize, String, usize) {
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return (String::new(), 0, String::new(), 0);
    }

    // Special case: single giant line exceeding byte budget -> slice UTF-8 prefix & suffix.
    if lines.len() == 1 && lines[0].len() > head_max_bytes + tail_max_bytes {
        let line = lines[0];
        let head_end = floor_char_boundary(line, head_max_bytes);
        let tail_start =
            ceil_char_boundary(line, line.len().saturating_sub(tail_max_bytes)).max(head_end);
        return (
            line[..head_end].to_owned(),
            1,
            line[tail_start..].to_owned(),
            0,
        );
    }

    let mut head = String::new();
    let mut head_count = 0_usize;
    for line in lines.iter().take(head_max_lines) {
        let sep = usize::from(!head.is_empty());
        if head.len() + sep + line.len() > head_max_bytes {
            if head.is_empty() {
                let end = floor_char_boundary(line, head_max_bytes);
                head.push_str(&line[..end]);
                head_count = 1;
            }
            break;
        }
        if sep > 0 {
            head.push('\n');
        }
        head.push_str(line);
        head_count += 1;
    }

    let remaining = &lines[head_count.min(lines.len())..];
    let mut tail_collected: Vec<&str> = Vec::new();
    let mut tail_bytes = 0_usize;
    for line in remaining.iter().rev().take(tail_max_lines) {
        let sep = usize::from(!tail_collected.is_empty());
        if tail_bytes + sep + line.len() > tail_max_bytes {
            if tail_collected.is_empty() {
                let start = ceil_char_boundary(line, line.len().saturating_sub(tail_max_bytes));
                tail_collected.push(&line[start..]);
            }
            break;
        }
        tail_bytes += sep + line.len();
        tail_collected.push(line);
    }
    tail_collected.reverse();
    let tail_count = tail_collected.len();
    let tail = tail_collected.join("\n");

    (head, head_count, tail, tail_count)
}

fn clamp_to_max_bytes(text: String, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text;
    }
    let end = floor_char_boundary(&text, max_bytes);
    text[..end].to_owned()
}

fn floor_char_boundary(s: &str, mut index: usize) -> usize {
    if index >= s.len() {
        return s.len();
    }
    while index > 0 && !s.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn ceil_char_boundary(s: &str, mut index: usize) -> usize {
    if index >= s.len() {
        return s.len();
    }
    while index < s.len() && !s.is_char_boundary(index) {
        index += 1;
    }
    index
}

// =============================================================================
// Layer 1 · Stage B (Step Batch 96 KB Aggregation & Subdirectory AGENTS.md Freeze)
// =============================================================================

/// Stage B post-batch hook:
/// 1. Folds items `> 4 KB` in descending byte order down to `2 KB` preview + pointer whenever
///    the step's combined tool outputs exceed `opts.step_tool_output_max_bytes` (`96 KB`).
/// 2. Extracts normalized `target_path` for built-in file/search tools.
/// 3. Discovers and atomically freezes new subdirectory `AGENTS.md` files into `artifacts`.
pub(crate) fn fold_step_tool_batch_sync(
    cwd: &Path,
    calls: &[ToolCall],
    mut results: Vec<AgentToolResult>,
    tool_origins: &BTreeMap<String, ToolOrigin>,
    known_window_nested_paths: &BTreeSet<String>,
    artifacts: &ArtifactStore,
    opts: &ContextOptions,
) -> Result<Vec<AgentToolResult>, SessionError> {
    let mut metas: Vec<ToolOutputMeta> = results
        .iter()
        .map(|r| extract_tool_output_meta(&r.details))
        .collect();

    // 1. Extract normalized `target_path` and discover first-touch subdirectory `AGENTS.md` files.
    let mut discovered_in_window = known_window_nested_paths.clone();
    for (idx, (call, result)) in calls.iter().zip(results.iter()).enumerate() {
        let origin = tool_origins
            .get(&call.name)
            .cloned()
            .unwrap_or(ToolOrigin::Dynamic);
        if matches!(origin, ToolOrigin::Builtin)
            && matches!(
                call.name.as_str(),
                "read" | "edit" | "write" | "grep" | "find" | "ls"
            )
        {
            let raw_path = call
                .arguments
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or(".");
            if !raw_path.starts_with("artifact://") {
                let (norm_rel, abs_resolved) = normalize_workspace_target_path(cwd, raw_path);
                metas[idx].target_path = Some(norm_rel);

                if !result.is_error && matches!(call.name.as_str(), "read" | "edit" | "write") {
                    let newly_discovered = discover_nested_agents_md(
                        cwd,
                        &abs_resolved,
                        &mut discovered_in_window,
                        artifacts,
                    )?;
                    metas[idx].discovered_instructions.extend(newly_discovered);
                }
            }
        }
    }

    // 2. Enforce `step_tool_output_max_bytes` (`96 KB`) across the converged batch.
    let mut total_bytes: usize = results.iter().map(|r| r.content.len()).sum();
    if total_bytes > opts.step_tool_output_max_bytes {
        let mut candidates: Vec<(usize, usize)> = results
            .iter()
            .enumerate()
            .filter_map(|(idx, r)| {
                (r.content.len() > STAGE_B_FOLD_CANDIDATE_MIN_BYTES)
                    .then_some((idx, r.content.len()))
            })
            .collect();
        // Sort by byte size descending; ties broken by call index ascending.
        candidates.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        for (idx, _) in candidates {
            if total_bytes <= opts.step_tool_output_max_bytes {
                break;
            }
            let call = &calls[idx];
            let origin = tool_origins
                .get(&call.name)
                .cloned()
                .unwrap_or(ToolOrigin::Dynamic);
            let raw_path = call
                .arguments
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or(".");
            let is_workspace_read = matches!(origin, ToolOrigin::Builtin)
                && call.name == "read"
                && !raw_path.starts_with("artifact://");

            let old_len = results[idx].content.len();
            let orig_bytes = metas[idx].original_bytes.unwrap_or(old_len as u64);
            let orig_lines = metas[idx]
                .original_lines
                .unwrap_or_else(|| count_lines(&results[idx].content));

            let (preview, _) = take_head_lines(&results[idx].content, 200, STAGE_B_PREVIEW_BYTES);
            let folded = if is_workspace_read {
                let display_path = metas[idx].target_path.as_deref().unwrap_or(raw_path);
                format!(
                    "{preview}\n\n... [step-budget folded: original {orig_bytes} bytes on disk at {display_path}; use read(path=\"{display_path}\", offset=1, limit=200)] ..."
                )
            } else {
                let art_id = match &metas[idx].artifact_id {
                    Some(existing) => existing.clone(),
                    None => {
                        let stored = artifacts.write_text(&results[idx].content)?;
                        metas[idx].artifact_id = Some(stored.id.clone());
                        stored.id
                    }
                };
                format!(
                    "{preview}\n\n... [step-budget folded: original {orig_bytes} bytes saved as artifact://{art_id}; use read(path=\"artifact://{art_id}\", offset=1, limit=200)] ..."
                )
            };

            metas[idx].truncated = true;
            metas[idx].original_bytes = Some(orig_bytes);
            metas[idx].original_lines = Some(orig_lines);
            let new_len = folded.len();
            results[idx].content = folded;
            total_bytes = total_bytes.saturating_sub(old_len).saturating_add(new_len);
        }
    }

    for (result, meta) in results.iter_mut().zip(metas.iter()) {
        attach_tool_output_meta(&mut result.details, meta);
    }

    Ok(results)
}

fn normalize_workspace_target_path(cwd: &Path, raw_path: &str) -> (String, PathBuf) {
    let joined = if Path::new(raw_path).is_absolute() {
        PathBuf::from(raw_path)
    } else {
        cwd.join(raw_path)
    };
    let abs = std::fs::canonicalize(&joined).unwrap_or_else(|_| lexical_clean(&joined));
    let canonical_cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| lexical_clean(cwd));
    let norm = match abs.strip_prefix(&canonical_cwd) {
        Ok(rel) if rel.as_os_str().is_empty() => ".".to_owned(),
        Ok(rel) => rel.to_string_lossy().replace('\\', "/"),
        Err(_) => abs.to_string_lossy().into_owned(),
    };
    (norm, abs)
}

fn lexical_clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn discover_nested_agents_md(
    cwd: &Path,
    abs_target: &Path,
    discovered_in_window: &mut BTreeSet<String>,
    artifacts: &ArtifactStore,
) -> Result<Vec<DiscoveredInstruction>, SessionError> {
    let canonical_cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| lexical_clean(cwd));
    if !abs_target.starts_with(&canonical_cwd) {
        return Ok(Vec::new());
    }
    let target_dir = if abs_target.is_dir() {
        abs_target
    } else {
        match abs_target.parent() {
            Some(parent) => parent,
            None => return Ok(Vec::new()),
        }
    };
    let Ok(rel_dir) = target_dir.strip_prefix(&canonical_cwd) else {
        return Ok(Vec::new());
    };
    if rel_dir.as_os_str().is_empty() {
        return Ok(Vec::new());
    }

    let mut out = Vec::new();
    let mut cursor = canonical_cwd.clone();
    for comp in rel_dir.components() {
        let Component::Normal(seg) = comp else {
            continue;
        };
        cursor.push(seg);
        let candidate = cursor.join("AGENTS.md");
        let Ok(rel_agents) = candidate.strip_prefix(&canonical_cwd) else {
            continue;
        };
        let rel_key = rel_agents.to_string_lossy().replace('\\', "/");
        if discovered_in_window.contains(&rel_key) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&candidate) else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_NESTED_AGENTS_BYTES {
            continue;
        }
        let Ok(bytes) = std::fs::read(&candidate) else {
            continue;
        };
        let Ok(content) = String::from_utf8(bytes) else {
            continue;
        };
        if content.trim().is_empty() {
            continue;
        }
        let digest = Sha256::digest(content.as_bytes());
        let mut sha256 = String::with_capacity(64);
        for b in digest {
            use std::fmt::Write as _;
            let _ = write!(sha256, "{b:02x}");
        }
        let stored = artifacts.write_text(&content)?;
        discovered_in_window.insert(rel_key.clone());
        out.push(DiscoveredInstruction {
            path: rel_key,
            sha256,
            artifact_id: stored.id,
        });
    }

    Ok(out)
}

/// Collects all nested `AGENTS.md` paths already discovered in the active effective window
/// (including `CompactionNode.working_set.nested_instructions` and retained `ToolResultNode`s).
#[must_use]
pub(crate) fn active_window_nested_paths(state: &SessionState) -> BTreeSet<String> {
    let mut paths = BTreeSet::new();
    for node in state.effective_active_nodes() {
        match &node.payload {
            NodePayload::Compaction(c) => {
                for p in &c.working_set.nested_instructions {
                    paths.insert(p.clone());
                }
            }
            NodePayload::ToolResult(tr) => {
                for d in &tr.discovered_instructions {
                    paths.insert(d.path.clone());
                }
            }
            NodePayload::User(_) | NodePayload::Assistant(_) => {}
        }
    }
    paths
}

// =============================================================================
// Layer 2 · Cache-Aware Pruning (`evaluate_prune`)
// =============================================================================

/// Invocation mode for [`evaluate_prune`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PruneMode {
    /// Automatic pre-step check enforcing the 65% watermark, 3-way worthwhile gate, and 50% stop line.
    Auto,
    /// Explicit manual `POST /prune` request bypassing watermarks and pruning outside `protect_recent_tokens`.
    Manual { protect_recent_tokens: Option<u64> },
    /// Layer 4 Level 1 aggressive overflow recovery (`prune_protect / 2`, no stop line).
    OverflowRecovery,
}

/// Side-effect-free prune evaluation plan paired with any un-stored dynamic outputs requiring
/// atomic persistence in `ArtifactStore` before committing `LogEvent::ContextPruned`.
#[derive(Debug, Clone)]
pub(crate) struct PrunePlan {
    pub anchor_node_id: ItemId,
    pub trigger: ContextTrigger,
    pub pending_artifacts: Vec<(ItemId, String)>,
    pub targets: Vec<PruneTarget>,
    pub total_saved_tokens: u64,
}

/// Evaluates Layer 2 historical tool output pruning against `state` and `compiled`.
#[must_use]
pub(crate) fn evaluate_prune(
    state: &SessionState,
    compiled: &SessionContext,
    window_budget: Option<WindowBudget>,
    opts: &ContextOptions,
    target_api: ApiKind,
    mode: PruneMode,
    now: &Timestamp,
) -> Option<PrunePlan> {
    let head_id = state.tree().head()?.clone();
    let current_tokens = compiled.view.budget.current_input_tokens;

    // Path A mutual exclusion: when native Anthropic server-side Context Editing is active,
    // skip automatic client-side Path B pruning.
    if mode == PruneMode::Auto {
        if !opts.auto_prune {
            return None;
        }
        if opts.provider_context_editing && target_api == ApiKind::AnthropicMessages {
            return None;
        }
        let wb = window_budget?;
        if current_tokens < wb.prune_at_tokens {
            return None;
        }
    }

    let default_protect = window_budget.map_or(DEFAULT_UNKNOWN_WINDOW_PROTECT_TOKENS, |wb| {
        wb.prune_protect_tokens
    });
    let (protect_tokens, honor_recent_step_floor, target_stop_tokens, trigger) = match mode {
        PruneMode::Auto => {
            let wb = window_budget?;
            (
                wb.prune_protect_tokens,
                true,
                wb.prune_target_tokens,
                ContextTrigger::Auto,
            )
        }
        PruneMode::Manual {
            protect_recent_tokens,
        } => {
            let protect = protect_recent_tokens.unwrap_or(default_protect);
            let step_floor = protect_recent_tokens != Some(0);
            (protect, step_floor, 0, ContextTrigger::Manual)
        }
        PruneMode::OverflowRecovery => (
            default_protect / 2,
            true,
            0,
            ContextTrigger::OverflowRecovery,
        ),
    };

    let effective = state.effective_active_nodes();
    if effective.is_empty() {
        return None;
    }
    let effective_prunes = state.effective_prunes();

    // Map node_id -> current effective tokens from `compiled.view.nodes`.
    let tokens_by_id: BTreeMap<&ItemId, u64> = compiled
        .view
        .nodes
        .iter()
        .map(|n| (&n.item_id, n.tokens))
        .collect();

    // Rule 1a: Thermal tail token window counting backwards from `head`.
    let mut thermal_protected_ids: BTreeSet<ItemId> = BTreeSet::new();
    if protect_tokens > 0 {
        let mut tail_sum: u64 = 0;
        for node in effective.iter().rev() {
            let tok = tokens_by_id.get(&node.id).copied().unwrap_or(0);
            if tail_sum < protect_tokens {
                thermal_protected_ids.insert(node.id.clone());
            }
            tail_sum = tail_sum.saturating_add(tok);
        }
    }

    // Collect distinct chronological step keys `(run_id, step_index)` along `effective`.
    let mut step_keys: Vec<(Option<rpi_protocol::RunId>, Option<usize>)> = Vec::new();
    for node in &effective {
        if matches!(
            node.payload,
            NodePayload::Assistant(_) | NodePayload::ToolResult(_)
        ) {
            let key = (node.run_id.clone(), node.step_index);
            if step_keys.last() != Some(&key) {
                step_keys.push(key);
            }
        }
    }
    let recent_2_steps: Vec<_> = step_keys.iter().rev().take(2).cloned().collect();
    let recent_5_steps: Vec<_> = step_keys.iter().rev().take(5).cloned().collect();

    // Map call_id -> ToolCall arguments for identical-query / covering-read detection.
    let mut call_args_by_id: BTreeMap<&str, &Value> = BTreeMap::new();
    for node in &effective {
        if let NodePayload::Assistant(assistant) = &node.payload {
            for block in &assistant.content {
                if let AssistantBlock::ToolCall { id, arguments, .. } = block {
                    call_args_by_id.insert(id.as_str(), arguments);
                }
            }
        }
    }

    struct Candidate<'a> {
        node: &'a HistoryNode,
        tr: &'a ToolResultNode,
        reason: PruneReason,
        saved_tokens: u64,
        needs_artifact: bool,
    }

    let mut tier1: Vec<Candidate<'_>> = Vec::new();
    let mut tier2: Vec<Candidate<'_>> = Vec::new();

    for (idx, node) in effective.iter().enumerate() {
        let NodePayload::ToolResult(tr) = &node.payload else {
            continue;
        };
        let step_key = (node.run_id.clone(), node.step_index);

        // Rule 4: Already pruned.
        if effective_prunes.contains_key(&node.id) {
            continue;
        }
        // Rule 3: Tiny outputs (< 500 bytes).
        if tr.content.len() < PRUNE_MIN_CANDIDATE_BYTES {
            continue;
        }
        // Rule 5: Active skill definitions (`*/SKILL.md`).
        if is_skill_md_path(tr.target_path.as_deref()) {
            continue;
        }
        // Rule 1: Thermal protection window or recent 2 steps.
        if thermal_protected_ids.contains(&node.id)
            || (honor_recent_step_floor && recent_2_steps.contains(&step_key))
        {
            continue;
        }
        // Rule 2: Recent error outputs (current active run or recent 5 steps).
        if tr.is_error
            && ((state.active_run_id().is_some() && node.run_id.as_ref() == state.active_run_id())
                || recent_5_steps.contains(&step_key))
        {
            continue;
        }

        let superseded = is_superseded_tool_result(idx, tr, &effective, &call_args_by_id);
        let reason = match mode {
            PruneMode::Manual { .. } => PruneReason::Manual,
            PruneMode::Auto | PruneMode::OverflowRecovery => {
                if superseded {
                    PruneReason::Superseded
                } else {
                    PruneReason::Aged
                }
            }
        };

        let raw_tokens = estimate_text_tokens(&tr.content).saturating_add(MESSAGE_ENVELOPE_TOKENS);
        // Conservative placeholder token estimate (~36-44 tokens).
        let est_placeholder_tokens: u64 = 44;
        if raw_tokens <= est_placeholder_tokens {
            continue;
        }
        let saved_tokens = raw_tokens - est_placeholder_tokens;
        let is_workspace_file_read = tr.tool_name == "read"
            && tr
                .target_path
                .as_deref()
                .is_some_and(|p| !p.starts_with("artifact://"));
        let needs_artifact = !is_workspace_file_read && tr.artifact_id.is_none();

        let cand = Candidate {
            node,
            tr,
            reason,
            saved_tokens,
            needs_artifact,
        };
        if superseded {
            tier1.push(cand);
        } else {
            tier2.push(cand);
        }
    }

    let max_reclaim: u64 = tier1
        .iter()
        .chain(tier2.iter())
        .fold(0_u64, |acc, c| acc.saturating_add(c.saved_tokens));
    if max_reclaim == 0 {
        return None;
    }

    // Automatic mode 3-way worthwhile gate.
    if mode == PruneMode::Auto {
        let wb = window_budget?;
        let high_net_gain = max_reclaim >= wb.prune_min_reclaim;
        let cache_is_cold = state.last_step_telemetry().is_some_and(|tel| {
            match (
                timestamp_to_unix_seconds(now),
                timestamp_to_unix_seconds(&tel.completed_at),
            ) {
                (Some(now_s), Some(prev_s)) => {
                    now_s.saturating_sub(prev_s)
                        >= i64::try_from(opts.cache_ttl_seconds).unwrap_or(i64::MAX)
                }
                _ => false,
            }
        });
        let near_compact_line = current_tokens >= scale_u64(wb.usable_input_tokens, 0.80);

        let worthwhile = high_net_gain
            || (cache_is_cold && max_reclaim >= 2_000)
            || (near_compact_line && max_reclaim >= 2_000);
        if !worthwhile {
            return None;
        }
    }

    let mut projected_tokens = current_tokens;
    let mut pending_artifacts = Vec::new();
    let mut targets = Vec::new();
    let mut total_saved_tokens: u64 = 0;

    for cand in tier1.into_iter().chain(tier2.into_iter()) {
        if mode == PruneMode::Auto && projected_tokens <= target_stop_tokens {
            break;
        }
        if cand.needs_artifact {
            pending_artifacts.push((cand.node.id.clone(), cand.tr.content.clone()));
        }
        projected_tokens = projected_tokens.saturating_sub(cand.saved_tokens);
        total_saved_tokens = total_saved_tokens.saturating_add(cand.saved_tokens);
        targets.push(PruneTarget {
            node_id: cand.node.id.clone(),
            call_id: cand.tr.call_id.clone(),
            reason: cand.reason,
            artifact_id: cand.tr.artifact_id.clone(),
            saved_tokens: cand.saved_tokens,
        });
    }

    if targets.is_empty() {
        return None;
    }

    Some(PrunePlan {
        anchor_node_id: head_id,
        trigger,
        pending_artifacts,
        targets,
        total_saved_tokens,
    })
}

/// Materializes any pending `ArtifactStore::write_text` entries on a [`PrunePlan`].
pub(crate) fn materialize_prune_plan_artifacts(
    mut plan: PrunePlan,
    artifacts: &ArtifactStore,
) -> Result<PrunePlan, SessionError> {
    let mut written: BTreeMap<ItemId, ArtifactId> = BTreeMap::new();
    for (node_id, content) in std::mem::take(&mut plan.pending_artifacts) {
        let stored = artifacts.write_text(&content)?;
        written.insert(node_id, stored.id);
    }
    for target in &mut plan.targets {
        if target.artifact_id.is_none()
            && let Some(art_id) = written.get(&target.node_id)
        {
            target.artifact_id = Some(art_id.clone());
        }
    }
    Ok(plan)
}

fn is_skill_md_path(path: Option<&str>) -> bool {
    let Some(p) = path else {
        return false;
    };
    p == "SKILL.md" || p.ends_with("/SKILL.md") || p.ends_with("\\SKILL.md")
}

fn is_superseded_tool_result(
    idx: usize,
    tr: &ToolResultNode,
    effective: &[&HistoryNode],
    call_args_by_id: &BTreeMap<&str, &Value>,
) -> bool {
    let older_args = call_args_by_id.get(tr.call_id.as_str()).copied();
    for newer_node in &effective[idx + 1..] {
        let NodePayload::ToolResult(newer) = &newer_node.payload else {
            continue;
        };
        if newer.is_error {
            continue;
        }
        if tr.tool_name == "read"
            && let Some(path) = tr.target_path.as_deref()
            && !path.starts_with("artifact://")
            && newer.target_path.as_deref() == Some(path)
        {
            if matches!(newer.tool_name.as_str(), "edit" | "write") {
                return true;
            }
            if newer.tool_name == "read" {
                let newer_args = call_args_by_id.get(newer.call_id.as_str()).copied();
                if read_range_covers(newer_args, older_args) {
                    return true;
                }
            }
        }
        if matches!(tr.tool_name.as_str(), "ls" | "find" | "grep")
            && newer.tool_name == tr.tool_name
        {
            let newer_args = call_args_by_id.get(newer.call_id.as_str()).copied();
            if older_args.is_some() && older_args == newer_args {
                return true;
            }
        }
    }
    false
}

fn read_range_covers(newer_args: Option<&Value>, older_args: Option<&Value>) -> bool {
    let extract = |args: Option<&Value>| -> (u64, u64) {
        let offset = args
            .and_then(|v| v.get("offset"))
            .and_then(Value::as_u64)
            .unwrap_or(1)
            .max(1);
        let limit = args
            .and_then(|v| v.get("limit"))
            .and_then(Value::as_u64)
            .unwrap_or(u64::MAX);
        let end = offset.saturating_add(limit.saturating_sub(1));
        (offset, end)
    };
    let (new_start, new_end) = extract(newer_args);
    let (old_start, old_end) = extract(older_args);
    new_start <= old_start && new_end >= old_end
}

// =============================================================================
// Layer 3 · Anchored Compaction (`CompactionPlan`, Fast/Slow Path, `Split-Run`, `WorkingSet`)
// =============================================================================

/// Prepared compaction plan ready to execute LLM summarization outside `SessionOwner`'s lock.
#[derive(Debug, Clone)]
pub(crate) struct CompactionPlan {
    pub trigger: ContextTrigger,
    pub is_split_run: bool,
    pub head_at_plan: ItemId,
    pub revision_at_plan: u64,
    pub summarized_through: ItemId,
    pub retained_from: ItemId,
    pub working_set: WorkingSet,
    pub previous_summary: Option<String>,
    pub focus_instructions: Option<String>,
    pub active_run_prompt: Option<String>,
    pub tokens_before: u64,
    pub summary_max_output_tokens: u64,
    pub fast_path_context: Option<AiContext>,
    pub slow_path_chunks: Vec<Vec<Message>>,
}

/// Builds a [`CompactionPlan`] from `state` and `compiled`, selecting a valid `User` or
/// `Split-Run` `Assistant` boundary and preparing both Fast-Path (when eligible) and Slow-Path
/// pre-shrunk fallback payloads.
#[expect(
    clippy::too_many_arguments,
    reason = "internal planner helper taking borrowed session state, budget, and optional overrides"
)]
pub(crate) fn plan_compaction(
    state: &SessionState,
    compiled: &SessionContext,
    frozen: &FrozenEnvironment,
    window_budget: Option<WindowBudget>,
    trigger: ContextTrigger,
    explicit_retained_from: Option<&ItemId>,
    focus_instructions: Option<String>,
    force_slow_path: bool,
    keep_tokens_override: Option<u64>,
    revision: u64,
) -> Result<Option<CompactionPlan>, SessionError> {
    let Some(head_id) = state.tree().head().cloned() else {
        return if explicit_retained_from.is_some() {
            Err(SessionError::Store(
                rpi_session::StoreError::InvalidCompactionBoundary(
                    "cannot compact an empty conversation".into(),
                ),
            ))
        } else {
            Ok(None)
        };
    };

    let effective = state.effective_active_nodes();
    let keep_tokens = keep_tokens_override.unwrap_or_else(|| {
        window_budget.map_or(DEFAULT_UNKNOWN_WINDOW_KEEP_TOKENS, |wb| {
            wb.compact_keep_tokens
        })
    });

    let tokens_by_id: BTreeMap<&ItemId, u64> = compiled
        .view
        .nodes
        .iter()
        .map(|n| (&n.item_id, n.tokens))
        .collect();

    let Some((summarized_through, retained_from, retained_idx, is_split_run)) =
        select_compaction_boundary(
            state,
            &effective,
            &tokens_by_id,
            keep_tokens,
            explicit_retained_from,
        )?
    else {
        return Ok(None);
    };

    let folded_slice = &effective[..retained_idx];
    let previous_compaction = folded_slice.first().and_then(|first| match &first.payload {
        NodePayload::Compaction(c) => Some(c),
        _ => None,
    });
    let previous_summary = previous_compaction.map(|c| c.summary.clone());
    let working_set = extract_working_set(folded_slice, previous_compaction, frozen);

    let active_run_prompt = is_split_run
        .then(|| extract_split_run_user_prompt(&effective, retained_idx))
        .flatten();

    let tokens_before = compiled.view.budget.current_input_tokens;
    let max_out = compiled
        .view
        .budget
        .max_output_tokens
        .unwrap_or(4_096)
        .clamp(512, 4_096);

    // Determine Cache-Safe Fast Path eligibility.
    let fast_path_context = if !force_slow_path
        && trigger != ContextTrigger::OverflowRecovery
        && explicit_retained_from.is_none()
        && let Some(wb) = window_budget
    {
        let retained_tail_tokens: u64 = effective[retained_idx..].iter().fold(0_u64, |acc, n| {
            acc.saturating_add(tokens_by_id.get(&n.id).copied().unwrap_or(0))
        });
        let prefix_tokens = tokens_before.saturating_sub(retained_tail_tokens);
        let fast_total = prefix_tokens.saturating_add(1_024).saturating_add(max_out);
        if fast_total <= wb.context_window {
            slice_fast_path_prefix(&compiled.model_context, &effective, retained_idx)
        } else {
            None
        }
    } else {
        None
    };

    // Always build Pre-Shrunk Slow Path chunks (primary for slow path, automatic fallback for fast path).
    let usable_input = window_budget.map(|wb| wb.usable_input_tokens);
    let slow_path_chunks = build_pre_shrunk_chunks(folded_slice, usable_input);

    Ok(Some(CompactionPlan {
        trigger,
        is_split_run,
        head_at_plan: head_id,
        revision_at_plan: revision,
        summarized_through,
        retained_from,
        working_set,
        previous_summary,
        focus_instructions,
        active_run_prompt,
        tokens_before,
        summary_max_output_tokens: max_out,
        fast_path_context,
        slow_path_chunks,
    }))
}

fn select_compaction_boundary(
    state: &SessionState,
    effective: &[&HistoryNode],
    tokens_by_id: &BTreeMap<&ItemId, u64>,
    compact_keep_tokens: u64,
    explicit_retained_from: Option<&ItemId>,
) -> Result<Option<(ItemId, ItemId, usize, bool)>, SessionError> {
    if let Some(explicit) = explicit_retained_from {
        let (summarized_through, retained_from) =
            state.resolve_compaction_boundary(Some(explicit))?;
        let retained_idx = effective
            .iter()
            .position(|n| n.id == retained_from)
            .ok_or_else(|| {
                SessionError::Store(rpi_session::StoreError::InvalidCompactionBoundary(
                    "retained_from node is outside active context".into(),
                ))
            })?;
        let is_split_run = matches!(effective[retained_idx].payload, NodePayload::Assistant(_));
        return Ok(Some((
            summarized_through,
            retained_from,
            retained_idx,
            is_split_run,
        )));
    }

    let min_idx = if matches!(
        effective.first().map(|n| &n.payload),
        Some(NodePayload::Compaction(_))
    ) {
        2
    } else {
        1
    };
    if effective.len() <= min_idx {
        return Ok(None);
    }

    // Valid boundaries in `effective` are `User` or `Assistant` nodes at `idx >= min_idx`
    // where all preceding tool calls are closed.
    let mut valid_indices: Vec<usize> = Vec::new();
    let mut open_calls: usize = 0;
    for (idx, node) in effective.iter().enumerate() {
        if idx >= min_idx
            && open_calls == 0
            && matches!(
                node.payload,
                NodePayload::User(_) | NodePayload::Assistant(_)
            )
        {
            valid_indices.push(idx);
        }
        match &node.payload {
            NodePayload::Assistant(a) => {
                open_calls += a
                    .content
                    .iter()
                    .filter(|b| matches!(b, AssistantBlock::ToolCall { .. }))
                    .count();
            }
            NodePayload::ToolResult(_) => {
                open_calls = open_calls.saturating_sub(1);
            }
            NodePayload::User(_) | NodePayload::Compaction(_) => {}
        }
    }

    if valid_indices.is_empty() {
        return Ok(None);
    }

    // Compute cumulative tail tokens from `idx..effective.len()`.
    let tail_tokens_at = |start_idx: usize| -> u64 {
        effective[start_idx..].iter().fold(0_u64, |acc, n| {
            acc.saturating_add(tokens_by_id.get(&n.id).copied().unwrap_or(0))
        })
    };

    // Priority 1: Earliest valid `User` node whose tail fits within `compact_keep_tokens`.
    let chosen_idx = valid_indices
        .iter()
        .copied()
        .find(|&idx| {
            matches!(effective[idx].payload, NodePayload::User(_))
                && tail_tokens_at(idx) <= compact_keep_tokens
        })
        // Priority 2: Earliest valid `Assistant` node within `compact_keep_tokens` (`Split-Run`).
        .or_else(|| {
            valid_indices.iter().copied().find(|&idx| {
                matches!(effective[idx].payload, NodePayload::Assistant(_))
                    && tail_tokens_at(idx) <= compact_keep_tokens
            })
        })
        // Priority 3: Last valid boundary so at least one trailing step/turn remains verbatim.
        .or_else(|| valid_indices.last().copied());

    let Some(retained_idx) = chosen_idx else {
        return Ok(None);
    };
    let summarized_through = effective[retained_idx - 1].id.clone();
    let retained_from = effective[retained_idx].id.clone();
    let is_split_run = matches!(effective[retained_idx].payload, NodePayload::Assistant(_));
    Ok(Some((
        summarized_through,
        retained_from,
        retained_idx,
        is_split_run,
    )))
}

fn extract_working_set(
    folded_slice: &[&HistoryNode],
    previous_compaction: Option<&CompactionNode>,
    frozen: &FrozenEnvironment,
) -> WorkingSet {
    let mut modified_files: Vec<String> = Vec::new();
    let mut read_files: Vec<String> = Vec::new();
    let mut active_skills: Vec<String> = Vec::new();
    let mut nested_instructions: Vec<String> = Vec::new();

    let push_unique = |vec: &mut Vec<String>, item: String, cap: Option<usize>| {
        if item.is_empty() || vec.contains(&item) {
            return;
        }
        if cap.is_none_or(|c| vec.len() < c) {
            vec.push(item);
        }
    };

    // Scan newest -> oldest across newly folded nodes.
    for node in folded_slice.iter().rev() {
        match &node.payload {
            NodePayload::ToolResult(tr) => {
                for disc in tr.discovered_instructions.iter().rev() {
                    push_unique(&mut nested_instructions, disc.path.clone(), None);
                }
                if tr.is_error {
                    continue;
                }
                if let Some(path) = tr.target_path.as_deref()
                    && !path.starts_with("artifact://")
                    && path != "."
                {
                    if matches!(tr.tool_name.as_str(), "edit" | "write") {
                        push_unique(
                            &mut modified_files,
                            path.to_owned(),
                            Some(WORKING_SET_MAX_FILES),
                        );
                    } else if tr.tool_name == "read" {
                        if is_skill_md_path(Some(path)) {
                            if let Some(skill_name) = infer_skill_name(path, frozen) {
                                push_unique(&mut active_skills, skill_name, None);
                            }
                        } else if !modified_files.contains(&path.to_owned()) {
                            push_unique(
                                &mut read_files,
                                path.to_owned(),
                                Some(WORKING_SET_MAX_FILES),
                            );
                        }
                    }
                }
            }
            NodePayload::User(user) => {
                if let Some(skill) = &user.skill {
                    push_unique(&mut active_skills, skill.name.clone(), None);
                }
                for part in &user.parts {
                    if let StoredPart::Text { text } = part
                        && let Some(rest) = text.strip_prefix("Use skill ")
                        && let Some((name, _)) = rest.split_once(" from ")
                    {
                        push_unique(&mut active_skills, name.trim().to_owned(), None);
                    }
                }
            }
            NodePayload::Assistant(_) | NodePayload::Compaction(_) => {}
        }
    }

    // Merge prior CompactionNode.working_set entries (preserving newer activity order).
    if let Some(prev) = previous_compaction {
        for f in &prev.working_set.modified_files {
            push_unique(&mut modified_files, f.clone(), Some(WORKING_SET_MAX_FILES));
        }
        for f in &prev.working_set.read_files {
            if !modified_files.contains(f) {
                push_unique(&mut read_files, f.clone(), Some(WORKING_SET_MAX_FILES));
            }
        }
        for s in &prev.working_set.active_skills {
            push_unique(&mut active_skills, s.clone(), None);
        }
        for n in &prev.working_set.nested_instructions {
            push_unique(&mut nested_instructions, n.clone(), None);
        }
    }

    read_files.retain(|f| !modified_files.contains(f));

    WorkingSet {
        modified_files,
        read_files,
        active_skills,
        nested_instructions,
    }
}

fn infer_skill_name(path: &str, frozen: &FrozenEnvironment) -> Option<String> {
    if let Some(found) = frozen
        .skills
        .iter()
        .find(|s| s.path.ends_with(path) || path.ends_with(&s.path))
    {
        return Some(found.name.clone());
    }
    Path::new(path)
        .parent()
        .and_then(Path::file_name)
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn extract_split_run_user_prompt(
    effective: &[&HistoryNode],
    retained_idx: usize,
) -> Option<String> {
    let retained_run_id = effective[retained_idx].run_id.as_ref();
    effective[..retained_idx].iter().rev().find_map(|node| {
        let NodePayload::User(user) = &node.payload else {
            return None;
        };
        if retained_run_id.is_some() && node.run_id.as_ref() != retained_run_id {
            return None;
        }
        let text: Vec<&str> = user
            .parts
            .iter()
            .filter_map(|p| match p {
                StoredPart::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let joined = text.join(" ").trim().to_owned();
        (!joined.is_empty()).then_some(joined)
    })
}

fn slice_fast_path_prefix(
    full_context: &AiContext,
    effective: &[&HistoryNode],
    retained_idx: usize,
) -> Option<AiContext> {
    // Count how many trailing `Message`s in `full_context.messages` belong to `effective[retained_idx..]`.
    // Each retained User/ToolResult node emits 1 message (+1 trailing nested_instructions User message
    // when a tool batch discovered new nested instructions), and each non-empty Assistant node emits 1.
    // Rather than guessing backward indices when empty assistants are dropped, count retained User +
    // ToolResult + Assistant messages from the tail of `full_context.messages`.
    let retained_slice = &effective[retained_idx..];
    let mut expected_tool_results = 0_usize;
    let mut expected_users = 0_usize;
    for (i, node) in retained_slice.iter().enumerate() {
        match &node.payload {
            NodePayload::User(_) => expected_users += 1,
            NodePayload::ToolResult(tr) => {
                expected_tool_results += 1;
                let batch_closes = !retained_slice
                    .get(i + 1)
                    .is_some_and(|next| matches!(next.payload, NodePayload::ToolResult(_)));
                if batch_closes && !tr.discovered_instructions.is_empty() {
                    // May have emitted a trailing nested_instructions user message; fall back to
                    // conservative match below if message count diverges.
                }
            }
            NodePayload::Assistant(_) | NodePayload::Compaction(_) => {}
        }
    }

    // Scan backwards from the end of `full_context.messages` until we have consumed all retained
    // User and ToolResult messages (and their paired Assistant messages).
    let msgs = &full_context.messages;
    let mut seen_users = 0_usize;
    let mut seen_trs = 0_usize;
    let mut cutoff_msg_idx = msgs.len();
    while cutoff_msg_idx > 0 && (seen_users < expected_users || seen_trs < expected_tool_results) {
        cutoff_msg_idx -= 1;
        match &msgs[cutoff_msg_idx] {
            Message::User(u) => {
                let is_synthetic_nested = u.content.iter().all(
                    |c| matches!(c, UserContent::Text(t) if t.starts_with("<nested_instructions ")),
                );
                if !is_synthetic_nested {
                    seen_users += 1;
                }
            }
            Message::ToolResult(_) => seen_trs += 1,
            Message::Assistant(_) => {}
        }
    }
    // If `retained_slice[0]` is `NodePayload::Assistant(_)` (`Split-Run`), step back across that
    // assistant message as well so `msgs[..cutoff_msg_idx]` ends cleanly on a completed step!
    if matches!(
        retained_slice.first().map(|n| &n.payload),
        Some(NodePayload::Assistant(_))
    ) && cutoff_msg_idx > 0
        && matches!(msgs.get(cutoff_msg_idx - 1), Some(Message::Assistant(_)))
    {
        cutoff_msg_idx -= 1;
    }

    if cutoff_msg_idx == 0 || matches!(msgs.get(cutoff_msg_idx), Some(Message::ToolResult(_))) {
        return None;
    }

    let mut prefix = full_context.clone();
    prefix.messages.truncate(cutoff_msg_idx);
    Some(prefix)
}

fn build_pre_shrunk_chunks(
    folded_slice: &[&HistoryNode],
    usable_input: Option<u64>,
) -> Vec<Vec<Message>> {
    // Render each folded step / turn as pre-shrunk plain text units so chunk boundaries never
    // split tool calls and never require tool-calling capabilities on the summarizer request.
    let mut units: Vec<(String, u64)> = Vec::new();

    for node in folded_slice {
        match &node.payload {
            NodePayload::Compaction(prev) => {
                let text = format!("[Prior Compaction Summary]\n{}", prev.summary.trim());
                let tok = estimate_text_tokens(&text).saturating_add(MESSAGE_ENVELOPE_TOKENS);
                units.push((text, tok));
            }
            NodePayload::User(user) => {
                let mut parts_text = Vec::new();
                for part in &user.parts {
                    match part {
                        StoredPart::Text { text } => parts_text.push(text.clone()),
                        StoredPart::Image { media_type, .. } => {
                            parts_text.push(format!("[image: {media_type}]"));
                        }
                        StoredPart::File { path, .. } => {
                            parts_text.push(format!("[file: {path}]"));
                        }
                    }
                }
                let joined = format!("[User ({:?})]\n{}", user.delivery, parts_text.join("\n"));
                let tok = estimate_text_tokens(&joined).saturating_add(MESSAGE_ENVELOPE_TOKENS);
                units.push((joined, tok));
            }
            NodePayload::Assistant(assistant) => {
                // Pre-shrink rule 1: strip all Thinking / RedactedThinking blocks!
                let mut blocks_text = Vec::new();
                for block in &assistant.content {
                    match block {
                        AssistantBlock::Text { text } if !text.trim().is_empty() => {
                            blocks_text.push(text.clone());
                        }
                        AssistantBlock::ToolCall {
                            name, arguments, ..
                        } => {
                            let args_str = serde_json::to_string(arguments).unwrap_or_default();
                            let shrunk_args = shrink_large_text(&args_str, 1_024);
                            blocks_text.push(format!("[ToolCall {name}({shrunk_args})]"));
                        }
                        _ => {}
                    }
                }
                if !blocks_text.is_empty() {
                    let joined = format!("[Assistant]\n{}", blocks_text.join("\n"));
                    let tok = estimate_text_tokens(&joined).saturating_add(MESSAGE_ENVELOPE_TOKENS);
                    units.push((joined, tok));
                }
            }
            NodePayload::ToolResult(tr) => {
                // Pre-shrink rule 3: > 4 KB tool results flattened to 2 KB (40% head + 60% tail).
                let shrunk = if tr.content.len() > 4_096 {
                    shrink_large_text(&tr.content, 2_048)
                } else {
                    tr.content.clone()
                };
                let status = if tr.is_error { " error" } else { "" };
                let joined = format!("[ToolResult {}{status}]\n{shrunk}", tr.tool_name);
                let tok = estimate_text_tokens(&joined).saturating_add(MESSAGE_ENVELOPE_TOKENS);
                units.push((joined, tok));
            }
        }
    }

    if units.is_empty() {
        return vec![vec![Message::User(UserMessage {
            content: vec![UserContent::Text("(empty history)".to_owned())],
        })]];
    }

    let total_tokens: u64 = units
        .iter()
        .fold(0_u64, |acc, (_, t)| acc.saturating_add(*t));
    let chunk_threshold = usable_input.map(|u| scale_u64(u, 0.60).max(2_048));
    let chunk_cap = usable_input
        .map(|u| scale_u64(u, 0.50).max(1_024))
        .unwrap_or(u64::MAX);

    if chunk_threshold.is_none_or(|thresh| total_tokens <= thresh) {
        let transcript = units
            .into_iter()
            .map(|(text, _)| text)
            .collect::<Vec<_>>()
            .join("\n\n");
        return vec![vec![Message::User(UserMessage {
            content: vec![UserContent::Text(transcript)],
        })]];
    }

    let mut chunks: Vec<Vec<Message>> = Vec::new();
    let mut current_texts: Vec<String> = Vec::new();
    let mut current_tok: u64 = 0;

    for (text, tok) in units {
        if !current_texts.is_empty() && current_tok.saturating_add(tok) > chunk_cap {
            chunks.push(vec![Message::User(UserMessage {
                content: vec![UserContent::Text(current_texts.join("\n\n"))],
            })]);
            current_texts.clear();
            current_tok = 0;
        }
        current_tok = current_tok.saturating_add(tok);
        current_texts.push(text);
    }
    if !current_texts.is_empty() {
        chunks.push(vec![Message::User(UserMessage {
            content: vec![UserContent::Text(current_texts.join("\n\n"))],
        })]);
    }
    chunks
}

fn shrink_large_text(text: &str, target_bytes: usize) -> String {
    if text.len() <= target_bytes {
        return text.to_owned();
    }
    let head_budget = (target_bytes * 2) / 5;
    let tail_budget = target_bytes.saturating_sub(head_budget);
    let head_end = floor_char_boundary(text, head_budget);
    let tail_start = ceil_char_boundary(text, text.len().saturating_sub(tail_budget)).max(head_end);
    let omitted = (tail_start.saturating_sub(head_end)) as u64;
    format!(
        "{}...[{} omitted]...{}",
        &text[..head_end],
        format_human_bytes(omitted),
        &text[tail_start..]
    )
}

fn build_compaction_prompt(
    previous_summary: Option<&str>,
    is_split_run: bool,
    active_run_prompt: Option<&str>,
    focus_instructions: Option<&str>,
) -> String {
    let mut prompt = String::from(
        "Summarize the conversation history above into a concise, factual continuation handoff.\n\
         Do NOT call any tools; respond ONLY with Markdown text using EXACTLY these 5 sections:\n\n\
         ### 1. Goal & User Constraints\n\
         ### 2. Completed Work & Key Decisions\n\
         ### 3. Files & Symbols\n\
         ### 4. Verified Results & Open Errors\n\
         ### 5. Current Task & Next Steps\n",
    );

    if let Some(prev) = previous_summary.filter(|s| !s.trim().is_empty()) {
        prompt.push_str(
            "\nAn earlier compaction summary already exists. Merge newly compacted events \
             incrementally into the 5 sections without dropping any unfinished constraints:\n\
             <previous_summary>\n",
        );
        prompt.push_str(prev.trim());
        prompt.push_str("\n</previous_summary>\n");
    }

    if is_split_run {
        prompt.push_str(
            "\nIMPORTANT (Split-Run Mid-Task Compaction): This compaction splits an active in-progress run. \
             In `### 5. Current Task & Next Steps`, explicitly separate:\n\
             - **Current Active User Request (Split-Run)**: the verbatim active request below\n\
             - **Run Prefix Progress**: work already completed in this run before the split\n\
             - **Next**: immediate next steps to finish the active run.\n",
        );
        if let Some(req) = active_run_prompt {
            prompt.push_str(&format!("Active user request: \"{req}\"\n"));
        }
    }

    if let Some(focus) = focus_instructions.filter(|f| !f.trim().is_empty()) {
        prompt.push_str(&format!("\nAdditional user focus instructions: {focus}\n"));
    }

    prompt
}

/// Executes a [`CompactionPlan`] against `client` & `model`, preferring Cache-Safe Fast Path
/// when prepared and automatically falling back to Pre-Shrunk Slow Path if the model emits a
/// tool call or hits `ContextOverflow`.
pub(crate) async fn execute_compaction_plan(
    client: &Client,
    model: &Model,
    plan: &CompactionPlan,
    cancellation: CancellationToken,
) -> Result<String, SessionError> {
    let options = RequestOptions {
        max_tokens: Some(plan.summary_max_output_tokens),
        ..RequestOptions::default()
    };

    // 1. Attempt Cache-Safe Fast Path when available.
    if let Some(mut fast_ctx) = plan.fast_path_context.clone() {
        let prompt = build_compaction_prompt(
            plan.previous_summary.as_deref(),
            plan.is_split_run,
            plan.active_run_prompt.as_deref(),
            plan.focus_instructions.as_deref(),
        );
        fast_ctx.messages.push(Message::User(UserMessage {
            content: vec![UserContent::Text(prompt)],
        }));

        match run_single_summary_call(
            client,
            model,
            fast_ctx,
            options.clone(),
            cancellation.clone(),
        )
        .await
        {
            Ok(OutcomeOrFallback::Summary(summary)) => return Ok(summary),
            Ok(OutcomeOrFallback::FallbackToSlowPath) => {}
            Err(err) => return Err(err),
        }
    }

    // 2. Pre-Shrunk Slow Path (with chunked rolling merge when > 1 chunk).
    let slow_system = vec![SystemBlock::new(
        "You are a context compaction engine for rpi. Produce an accurate 5-section Markdown \
         continuation summary of the provided conversation transcript. Never call tools.",
    )];

    let mut rolling_summary = plan.previous_summary.clone();
    for chunk in &plan.slow_path_chunks {
        if cancellation.is_cancelled() {
            return Err(SessionError::Invalid("compaction cancelled".into()));
        }
        let mut messages = chunk.clone();
        let prompt = build_compaction_prompt(
            rolling_summary.as_deref(),
            plan.is_split_run,
            plan.active_run_prompt.as_deref(),
            plan.focus_instructions.as_deref(),
        );
        messages.push(Message::User(UserMessage {
            content: vec![UserContent::Text(prompt)],
        }));
        let ctx = AiContext {
            system: slow_system.clone(),
            messages,
            tools: Vec::new(),
            cache: Default::default(),
        };
        match run_single_summary_call(client, model, ctx, options.clone(), cancellation.clone())
            .await?
        {
            OutcomeOrFallback::Summary(text) => rolling_summary = Some(text),
            OutcomeOrFallback::FallbackToSlowPath => {
                return Err(SessionError::Invalid(
                    "compaction model did not produce a complete summary".into(),
                ));
            }
        }
    }

    rolling_summary
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            SessionError::Invalid("compaction model did not produce a complete summary".into())
        })
}

enum OutcomeOrFallback {
    Summary(String),
    FallbackToSlowPath,
}

async fn run_single_summary_call(
    client: &Client,
    model: &Model,
    context: AiContext,
    options: RequestOptions,
    cancellation: CancellationToken,
) -> Result<OutcomeOrFallback, SessionError> {
    let allow_fallback = !context.tools.is_empty();
    let mut stream = client
        .stream(
            model,
            context,
            options,
            RequestControl {
                cancellation,
                ..RequestControl::default()
            },
        )
        .map_err(|err| SessionError::Invalid(format!("compaction request invalid: {err}")))?;

    while let Some(item) = stream.next().await {
        if let Err(err) = item {
            if allow_fallback && err.kind() == rpi_ai::StreamErrorKind::ContextOverflow {
                return Ok(OutcomeOrFallback::FallbackToSlowPath);
            }
            if err.kind() == rpi_ai::StreamErrorKind::ContextOverflow {
                return Err(SessionError::ContextOverflow {
                    message: format!("compaction request exceeded model context window: {err}"),
                    details: Map::new(),
                });
            }
            return Err(SessionError::Invalid(format!(
                "compaction model stream failed: {err}"
            )));
        }
    }

    let assistant: AssistantMessage = match stream.finish().await {
        Ok(msg) => msg,
        Err(err) => {
            if allow_fallback && err.kind() == rpi_ai::StreamErrorKind::ContextOverflow {
                return Ok(OutcomeOrFallback::FallbackToSlowPath);
            }
            if err.kind() == rpi_ai::StreamErrorKind::ContextOverflow {
                return Err(SessionError::ContextOverflow {
                    message: format!("compaction request exceeded model context window: {err}"),
                    details: Map::new(),
                });
            }
            return Err(SessionError::Invalid(format!(
                "compaction model stream failed: {err}"
            )));
        }
    };

    let has_tool_calls = assistant
        .content
        .iter()
        .any(|b| matches!(b, AssistantContent::ToolCall(_)));
    if has_tool_calls {
        return if allow_fallback {
            Ok(OutcomeOrFallback::FallbackToSlowPath)
        } else {
            Err(SessionError::Invalid(
                "compaction model unexpectedly emitted tool calls instead of a complete summary"
                    .into(),
            ))
        };
    }

    let text = assistant.text();
    if assistant.stop_reason != StopReason::Stop || text.trim().is_empty() {
        return Err(SessionError::Invalid(
            "compaction model did not produce a complete summary".into(),
        ));
    }

    Ok(OutcomeOrFallback::Summary(text.trim().to_owned()))
}

// =============================================================================
// Layer 4 · Overflow Recovery & Thrashing Circuit Breaker (`OverflowController`)
// =============================================================================

/// Per-`Run` Layer 4 overflow recovery & auto-compaction thrashing circuit breaker state.
#[derive(Debug, Clone, Default)]
pub(crate) struct OverflowController {
    /// Current step's `ContextOverflow` recovery level (`0` = none, `1` = Level 1 Prune, `2` = Level 2 Compact).
    pub step_recovery_level: u8,
    /// Number of overflow retries already issued within the current step (reset on step completion).
    pub step_overflow_retries: usize,
    /// Consecutive ineffective or failed automatic compactions in this run (`>= 2` opens circuit).
    pub consecutive_ineffective_compacts: u8,
    /// Whether automatic compaction is circuit-broken for the remainder of this run.
    pub auto_compact_circuit_open: bool,
    /// Input token count recorded before the current step's first overflow recovery attempt.
    pub initial_overflow_tokens: Option<u64>,
}

impl OverflowController {
    /// Resets per-step overflow recovery state once a step completes model generation.
    pub fn on_step_succeeded(&mut self) {
        self.step_recovery_level = 0;
        self.step_overflow_retries = 0;
        self.initial_overflow_tokens = None;
    }

    /// Records the outcome of an automatic Layer 3 compaction for 2-strike thrashing protection.
    pub fn record_auto_compact_outcome(
        &mut self,
        tokens_before: u64,
        tokens_after: Option<u64>,
        compact_at_tokens: u64,
    ) {
        let effective = tokens_after.is_some_and(|after| {
            after < compact_at_tokens && after <= scale_u64(tokens_before, 0.90)
        });
        if effective {
            self.consecutive_ineffective_compacts = 0;
        } else {
            self.consecutive_ineffective_compacts =
                self.consecutive_ineffective_compacts.saturating_add(1);
            if self.consecutive_ineffective_compacts >= 2 {
                self.auto_compact_circuit_open = true;
            }
        }
    }
}

/// Checks Layer 4's effective relief gate:
/// `reclaimed >= max(8_000, usable_input * 10%)` AND `tokens_after <= tokens_before * 90%`.
#[must_use]
pub(crate) fn is_effective_overflow_relief(
    tokens_before: u64,
    tokens_after: u64,
    usable_input: Option<u64>,
) -> bool {
    if tokens_after >= tokens_before {
        return false;
    }
    let min_reclaim = usable_input.map_or(8_000, |u| scale_u64(u, 0.10).max(8_000));
    let reclaimed = tokens_before - tokens_after;
    let max_after = scale_u64(tokens_before, 0.90);
    reclaimed >= min_reclaim && tokens_after <= max_after
}

/// Constructs a structured [`SessionError::ContextOverflow`] with full breakdown ratios and hint,
/// matching `02-long-context-strategy.md` §4 Layer 4 (`ErrorCode::ContextOverflow`).
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub(crate) fn build_context_overflow_error(
    model: &Model,
    tokens_before: u64,
    tokens_after: u64,
    overflow_attempts: u8,
    circuit_open: bool,
    breakdown: &ContextBreakdown,
) -> SessionError {
    let model_id = canonical_model_id(model);
    let sys_tok = breakdown.system_total();
    let tools_tok = breakdown.tools_total();
    let comp_tok = breakdown.compaction_summary;
    let hist_tok = breakdown
        .history_total()
        .saturating_sub(breakdown.compaction_summary);
    let denom = tokens_after.max(breakdown.total()).max(1) as f64;

    let ratio_3 = |t: u64| -> f64 { ((t as f64 / denom) * 1000.0).round() / 1000.0 };

    let sys_ratio = ratio_3(sys_tok);
    let tools_ratio = ratio_3(tools_tok);
    let comp_ratio = ratio_3(comp_tok);
    let hist_ratio = ratio_3(hist_tok);

    let hint = if tools_ratio >= 0.50 {
        format!(
            "Tool declarations alone consume {:.1}% ({tools_tok} tokens). Disable unused MCP servers or switch to a larger-window model.",
            tools_ratio * 100.0
        )
    } else if sys_ratio >= 0.50 {
        format!(
            "System instructions consume {:.1}% ({sys_tok} tokens). Trim large AGENTS.md files or switch to a larger-window model.",
            sys_ratio * 100.0
        )
    } else {
        "Recent retained step context exceeds the model's window limit. Start a new session, checkout an earlier node, or switch to a larger-window model.".to_owned()
    };

    let mut details = Map::new();
    details.insert("modelId".to_owned(), Value::String(model_id));
    if let Some(cw) = model.context_window {
        details.insert("contextWindow".to_owned(), json!(cw));
    }
    details.insert("tokensBefore".to_owned(), json!(tokens_before));
    details.insert("tokensAfter".to_owned(), json!(tokens_after));
    details.insert("overflowAttempts".to_owned(), json!(overflow_attempts));
    details.insert("circuitOpen".to_owned(), Value::Bool(circuit_open));
    details.insert(
        "breakdown".to_owned(),
        json!({
            "system":     { "tokens": sys_tok,   "ratio": sys_ratio },
            "tools":      { "tokens": tools_tok, "ratio": tools_ratio },
            "compaction": { "tokens": comp_tok,  "ratio": comp_ratio },
            "history":    { "tokens": hist_tok,  "ratio": hist_ratio },
        }),
    );
    details.insert("hint".to_owned(), Value::String(hint));

    let message = format!(
        "Context remains over model limit after overflow recovery ({overflow_attempts} attempts); circuit breaker opened."
    );
    SessionError::ContextOverflow { message, details }
}

/// Simulates committing a `CompactionNode` onto `state` and runs `build_session_context` to compute
/// the exact post-compaction `tokens_after`.
pub(crate) fn simulate_post_compaction_tokens(
    state: &SessionState,
    artifacts: &ArtifactStore,
    env: &BuildEnvironment<'_>,
    node: HistoryNode,
) -> Result<(u64, SessionContext), SessionError> {
    let simulated = state.simulate_event(rpi_session::LogEvent::HistoryNode { node })?;
    let compiled = build_session_context(&simulated, artifacts, env)?;
    let tokens_after = compiled.view.budget.current_input_tokens;
    Ok((tokens_after, compiled))
}

#[inline]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]
pub(crate) fn scale_u64(value: u64, ratio: f64) -> u64 {
    if ratio <= 0.0 || value == 0 {
        return 0;
    }
    ((value as f64) * ratio) as u64
}

// Re-export `IMAGE_TOKEN_BUCKET` silence guard if unused directly here.
const _: u64 = IMAGE_TOKEN_BUCKET;
