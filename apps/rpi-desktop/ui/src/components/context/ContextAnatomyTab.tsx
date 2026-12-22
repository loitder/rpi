import {
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  ExternalLink,
  FileCode2,
  GitBranch,
  Layers,
  Scissors,
  Sparkles,
  Wrench,
  Zap,
} from "lucide-react";
import { useMemo, useState } from "react";
import {
  BLOCK_COLORS,
  extractContentText,
  formatBytes,
  formatCompactTokens,
  formatPct,
  type FourBlockKey,
  type InspectorAnalytics,
} from "../../analytics/contextMetrics";
import type { ContextNodeView, Session } from "../../protocol/types";
import { useDesktopStore } from "../../store";
import { DonutChart, type DonutSlice } from "./Charts";

type NodeFilter = "active" | "heavy" | "truncated" | "pruned" | "compacted";

interface ContextAnatomyTabProps {
  session: Session;
  analytics: InspectorAnalytics;
  hoveredBlock: FourBlockKey | null;
  onHoverBlock: (key: FourBlockKey | null) => void;
  expandedBlocks: Record<FourBlockKey, boolean>;
  onToggleBlock: (key: FourBlockKey) => void;
}

function CacheBreakpointDivider({ label, active, hash }: { label: string; active: boolean; hash?: string | null }) {
  const [copied, setCopied] = useState(false);

  const handleCopy = async () => {
    if (!hash) return;
    try {
      await navigator.clipboard.writeText(hash);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1400);
    } catch {
      // Ignore clipboard failures.
    }
  };

  return (
    <div className="flex items-center gap-2 py-0.5">
      <div
        className="h-px flex-1 border-t border-dashed"
        style={{ borderColor: active ? "var(--success-solid)" : "var(--border-subtle)" }}
      />
      <span
        className="inline-flex items-center gap-1 rounded-full border px-2 py-0.5 font-mono text-[10px]"
        style={
          active
            ? {
                borderColor: "var(--success-bg)",
                backgroundColor: "var(--success-bg)",
                color: "var(--success-text)",
              }
            : {
                borderColor: "var(--border-subtle)",
                backgroundColor: "var(--bg-surface-subtle)",
                color: "var(--text-muted)",
              }
        }
      >
        <Zap className="h-2.5 w-2.5" />
        {label}
      </span>
      {hash ? (
        <button
          type="button"
          onClick={() => void handleCopy()}
          title="静态前缀哈希 (System + Tools)：哈希不变即代表 KV-Cache 前缀 100% 稳定"
          className="inline-flex items-center gap-1 rounded-full border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)] px-2 py-0.5 font-mono text-[10px] text-[var(--text-secondary)] transition hover:border-[var(--border-default)] hover:text-[var(--text-primary)]"
        >
          <span>prefix {hash.replace(/^sha256:/, "").slice(0, 10)}</span>
          {copied ? <Check className="h-2.5 w-2.5 text-[var(--success-text)]" /> : <Copy className="h-2.5 w-2.5" />}
        </button>
      ) : null}
      <div
        className="h-px flex-1 border-t border-dashed"
        style={{ borderColor: active ? "var(--success-solid)" : "var(--border-subtle)" }}
      />
    </div>
  );
}

export function ContextAnatomyTab({
  session,
  analytics,
  hoveredBlock,
  onHoverBlock,
  expandedBlocks,
  onToggleBlock,
}: ContextAnatomyTabProps) {
  const openArtifactViewer = useDesktopStore((s) => s.openArtifactViewer);
  const jumpToTreeNode = useDesktopStore((s) => s.jumpToTreeNode);
  const jumpToChatItem = useDesktopStore((s) => s.jumpToChatItem);

  const [nodeFilter, setNodeFilter] = useState<NodeFilter>("active");
  const [expandedItems, setExpandedItems] = useState<Record<string, boolean>>({});
  const [copiedId, setCopiedId] = useState<string | null>(null);

  const toggleItem = (id: string) =>
    setExpandedItems((prev) => ({ ...prev, [id]: !prev[id] }));

  const handleCopy = async (id: string, text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      setCopiedId(id);
      window.setTimeout(() => setCopiedId(null), 1400);
    } catch {
      // Ignore clipboard failures.
    }
  };

  const filteredNodes = useMemo(() => {
    const nodes = analytics.contextNodes;
    if (nodeFilter === "active") return nodes.filter((n) => n.status !== "compacted");
    if (nodeFilter === "truncated") return nodes.filter((n) => n.status === "truncated");
    if (nodeFilter === "pruned") return nodes.filter((n) => n.status === "pruned");
    if (nodeFilter === "compacted") return nodes.filter((n) => n.status === "compacted");
    // heavy: top active nodes sorted by token desc
    return [...nodes]
      .filter((n) => n.status !== "compacted")
      .sort((a, b) => b.tokens - a.tokens)
      .slice(0, 20);
  }, [analytics.contextNodes, nodeFilter]);

  const donutSlices: DonutSlice[] = analytics.fourBlocks.map((b) => ({
    key: b.key,
    label: b.label.replace(/^\d+\.\s*/, ""),
    value: b.tokens,
    share: b.share,
    color: b.color,
  }));

  const currentInput =
    analytics.budget?.currentInputTokens ??
    analytics.fourBlocks.reduce((s, b) => s + b.tokens, 0);

  const sysBlock = analytics.fourBlocks[0];
  const toolsBlock = analytics.fourBlocks[1];
  const runtimeBlock = analytics.fourBlocks[2];
  const messagesBlock = analytics.fourBlocks[3];

  const renderNodeRow = (node: ContextNodeView) => {
    const isOpen = Boolean(expandedItems[node.itemId]);
    const item = analytics.itemsById.get(node.itemId);
    const fullBody =
      item && "content" in item
        ? extractContentText(item.content)
        : item?.type === "compaction"
        ? item.summary
        : node.preview ?? `[${node.nodeKind}]`;

    const kindColor =
      node.nodeKind === "user"
        ? BLOCK_COLORS.userMessages
        : node.nodeKind === "assistant"
        ? BLOCK_COLORS.assistantText
        : node.nodeKind === "tool_result"
        ? BLOCK_COLORS.toolResults
        : BLOCK_COLORS.compactionSummary;

    const title =
      node.nodeKind === "tool_result"
        ? `${node.toolName ?? "tool"} → result`
        : node.nodeKind === "compaction"
        ? "Compaction Checkpoint"
        : node.nodeKind === "assistant" && (node.toolCalls?.length ?? 0) > 0
        ? `Assistant → ${node.toolCalls!.join(", ")}`
        : (node.preview ?? fullBody).replace(/\s+/g, " ").slice(0, 76);

    const savedTokens =
      node.status === "pruned" && node.originalTokens && node.originalTokens > node.tokens
        ? node.originalTokens - node.tokens
        : null;

    return (
      <div
        key={node.itemId}
        className="overflow-hidden rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)]/50 transition hover:border-[var(--border-default)]"
      >
        <div className="flex items-center gap-2 px-3 py-2">
          <button
            type="button"
            onClick={() => toggleItem(node.itemId)}
            className="flex min-w-0 flex-1 items-center gap-2 text-left"
          >
            {isOpen ? (
              <ChevronDown className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
            ) : (
              <ChevronRight className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
            )}
            <span
              className="shrink-0 rounded px-1.5 py-0.5 font-mono text-[9.5px] font-semibold"
              style={{ backgroundColor: `${kindColor}1f`, color: kindColor }}
            >
              {node.nodeKind === "tool_result" ? "tool" : node.nodeKind}
            </span>
            <span className="min-w-0 flex-1 truncate text-xs text-[var(--text-primary)]">
              {title}
            </span>
          </button>

          {/* Disposition Badges */}
          <div className="flex shrink-0 items-center gap-1.5">
            {node.delivery && node.delivery !== "prompt" ? (
              <span className="rounded bg-[var(--accent-soft)] px-1.5 py-0.5 font-mono text-[9.5px] text-[var(--accent-text)]">
                {node.delivery}
              </span>
            ) : null}
            {node.thinkingStatus && node.thinkingStatus !== "none" ? (
              <span
                className="rounded px-1.5 py-0.5 font-mono text-[9.5px]"
                style={{
                  backgroundColor:
                    node.thinkingStatus === "retained" ? "rgba(139,92,246,0.14)" : "var(--bg-surface)",
                  color:
                    node.thinkingStatus === "retained" ? BLOCK_COLORS.assistantThinking : "var(--text-muted)",
                }}
              >
                think:{node.thinkingStatus}
              </span>
            ) : null}
            {node.status === "truncated" ? (
              <span className="rounded bg-[var(--warning-bg)] px-1.5 py-0.5 font-mono text-[9.5px] text-[var(--warning-text)]">
                truncated {node.originalLines ? `· ${node.originalLines}L` : ""}
              </span>
            ) : null}
            {node.status === "pruned" ? (
              <span className="rounded bg-[var(--success-bg)] px-1.5 py-0.5 font-mono text-[9.5px] text-[var(--success-text)]">
                pruned:{node.pruneReason ?? "aged"}
                {savedTokens ? ` -${formatCompactTokens(savedTokens)}` : ""}
              </span>
            ) : null}
            {node.status === "compacted" ? (
              <span className="rounded bg-[var(--bg-surface)] px-1.5 py-0.5 font-mono text-[9.5px] text-[var(--text-muted)]">
                compacted
              </span>
            ) : null}
            {node.artifactId ? (
              <button
                type="button"
                onClick={() =>
                  openArtifactViewer(session.id, node.artifactId!, `${node.toolName ?? node.nodeKind} (${node.itemId})`)
                }
                title="分页查看 ArtifactStore 完整原始输出"
                className="inline-flex items-center gap-1 rounded border border-[var(--accent-border)] bg-[var(--accent-soft)] px-1.5 py-0.5 font-mono text-[9.5px] font-medium text-[var(--accent-text)] transition hover:brightness-95"
              >
                <FileCode2 className="h-2.5 w-2.5" />
                {node.artifactId}
              </button>
            ) : null}
            <span className="w-14 text-right font-mono text-[11px] font-semibold text-[var(--text-primary)] tabular-nums">
              {formatCompactTokens(node.tokens)}
            </span>
          </div>
        </div>

        {isOpen ? (
          <div className="border-t border-[var(--border-subtle)] bg-[var(--bg-surface)] px-3 py-2.5">
            <div className="mb-2 flex flex-wrap items-center justify-between gap-2 text-[10.5px] text-[var(--text-muted)]">
              <div className="flex flex-wrap items-center gap-2 font-mono">
                <span>{node.itemId}</span>
                {node.originalBytes ? <span>原始 {formatBytes(node.originalBytes)}</span> : null}
                {node.originalTokens ? <span>原 {formatCompactTokens(node.originalTokens)} tok</span> : null}
              </div>
              <div className="flex items-center gap-1.5">
                <button
                  type="button"
                  onClick={() => void handleCopy(node.itemId, fullBody)}
                  className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
                >
                  {copiedId === node.itemId ? <Check className="h-3 w-3 text-[var(--success-text)]" /> : <Copy className="h-3 w-3" />}
                  复制
                </button>
                <button
                  type="button"
                  onClick={() => jumpToTreeNode(node.itemId)}
                  className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
                >
                  <GitBranch className="h-3 w-3" />
                  在 Tree 中定位
                </button>
                {node.status !== "compacted" ? (
                  <button
                    type="button"
                    onClick={() => jumpToChatItem(node.itemId)}
                    className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
                  >
                    <ExternalLink className="h-3 w-3" />
                    跳回对话
                  </button>
                ) : null}
              </div>
            </div>
            <pre className="max-h-56 overflow-auto whitespace-pre-wrap break-words rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-code)] p-2.5 font-mono text-[11px] leading-relaxed text-[var(--text-secondary)]">
              {fullBody}
            </pre>
          </div>
        ) : null}
      </div>
    );
  };

  return (
    <div className="grid grid-cols-1 gap-4 xl:grid-cols-12">
      {/* =================================================================
          LEFT (7 cols): 4-Block Request Assembly Pipeline
         ================================================================= */}
      <div className="flex flex-col gap-2.5 xl:col-span-7">
        {/* BLOCK 1: System */}
        <section
          onMouseEnter={() => onHoverBlock("system")}
          onMouseLeave={() => onHoverBlock(null)}
          className="overflow-hidden rounded-2xl border bg-[var(--bg-surface)] transition"
          style={{
            borderColor: hoveredBlock === "system" ? BLOCK_COLORS.system : "var(--border-subtle)",
            boxShadow: "var(--shadow-xs)",
          }}
        >
          <button
            type="button"
            onClick={() => onToggleBlock("system")}
            className="flex w-full items-center justify-between gap-2 px-4 py-3 text-left transition hover:bg-[var(--bg-surface-hover)]/40"
          >
            <div className="flex items-center gap-2.5">
              {expandedBlocks.system ? (
                <ChevronDown className="h-4 w-4 text-[var(--text-muted)]" />
              ) : (
                <ChevronRight className="h-4 w-4 text-[var(--text-muted)]" />
              )}
              <span className="h-2.5 w-2.5 rounded-xs" style={{ backgroundColor: BLOCK_COLORS.system }} />
              <div>
                <div className="text-[13px] font-semibold text-[var(--text-primary)]">
                  1. System · 静态系统前缀
                </div>
                <div className="text-[11px] text-[var(--text-muted)]">
                  会话期间恒定不变（Base · AGENTS.md 祖先链 · Skills 目录索引）
                </div>
              </div>
            </div>
            <div className="text-right font-mono tabular-nums">
              <div className="text-xs font-semibold text-[var(--text-primary)]">
                {formatCompactTokens(sysBlock.tokens)} tok
              </div>
              <div className="text-[10.5px] text-[var(--text-muted)]">{formatPct(sysBlock.share)}</div>
            </div>
          </button>

          {expandedBlocks.system ? (
            <div className="space-y-2 border-t border-[var(--border-subtle)] px-4 py-3">
              {analytics.systemBlocks.length === 0 ? (
                <div className="text-xs text-[var(--text-muted)]">暂无 System 分段信息</div>
              ) : (
                analytics.systemBlocks.map((blk, idx) => {
                  const itemKey = `sys:${idx}`;
                  const isOpen = Boolean(expandedItems[itemKey]);
                  const title =
                    blk.kind === "base"
                      ? "Base System Prompt"
                      : blk.kind === "agents_md"
                      ? blk.path ?? "AGENTS.md"
                      : `Skills Catalog (${blk.count ?? 0} skills)`;
                  return (
                    <div
                      key={itemKey}
                      className="overflow-hidden rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)]/50"
                    >
                      <button
                        type="button"
                        onClick={() => toggleItem(itemKey)}
                        className="flex w-full items-center justify-between gap-2 px-3 py-2 text-left text-xs hover:bg-[var(--bg-surface-hover)]/50"
                      >
                        <div className="flex min-w-0 items-center gap-2">
                          {isOpen ? <ChevronDown className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" /> : <ChevronRight className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />}
                          <span className="shrink-0 rounded bg-[var(--bg-surface)] px-1.5 py-0.5 font-mono text-[10px] text-[var(--text-secondary)]">
                            {blk.kind}
                          </span>
                          <span className="truncate font-mono text-[11.5px] text-[var(--text-primary)]">
                            {title}
                          </span>
                        </div>
                        <span className="shrink-0 font-mono text-[11px] text-[var(--text-secondary)] tabular-nums">
                          {formatBytes(blk.bytes)} · {formatCompactTokens(blk.tokens)} tok
                        </span>
                      </button>
                      {isOpen && blk.text ? (
                        <div className="border-t border-[var(--border-subtle)] bg-[var(--bg-surface)] p-2.5">
                          <pre className="max-h-52 overflow-auto whitespace-pre-wrap break-words rounded-lg bg-[var(--bg-code)] p-2.5 font-mono text-[11px] leading-relaxed text-[var(--text-secondary)]">
                            {blk.text}
                          </pre>
                        </div>
                      ) : null}
                    </div>
                  );
                })
              )}
            </div>
          ) : null}
        </section>

        <CacheBreakpointDivider label="Cache Breakpoint #1 · System" active={sysBlock.cacheBreakpoint} />

        {/* BLOCK 2: Tools */}
        <section
          onMouseEnter={() => onHoverBlock("tools")}
          onMouseLeave={() => onHoverBlock(null)}
          className="overflow-hidden rounded-2xl border bg-[var(--bg-surface)] transition"
          style={{
            borderColor: hoveredBlock === "tools" ? BLOCK_COLORS.tools : "var(--border-subtle)",
            boxShadow: "var(--shadow-xs)",
          }}
        >
          <button
            type="button"
            onClick={() => onToggleBlock("tools")}
            className="flex w-full items-center justify-between gap-2 px-4 py-3 text-left transition hover:bg-[var(--bg-surface-hover)]/40"
          >
            <div className="flex items-center gap-2.5">
              {expandedBlocks.tools ? (
                <ChevronDown className="h-4 w-4 text-[var(--text-muted)]" />
              ) : (
                <ChevronRight className="h-4 w-4 text-[var(--text-muted)]" />
              )}
              <span className="h-2.5 w-2.5 rounded-xs" style={{ backgroundColor: BLOCK_COLORS.tools }} />
              <div>
                <div className="text-[13px] font-semibold text-[var(--text-primary)]">
                  2. Tools · 确定性工具声明 ({analytics.toolsTotalCount})
                </div>
                <div className="text-[11px] text-[var(--text-muted)]">
                  固定顺序 Builtin → Extension → MCP，JSON Schema 键序规范化防缓存漂移
                </div>
              </div>
            </div>
            <div className="text-right font-mono tabular-nums">
              <div className="text-xs font-semibold text-[var(--text-primary)]">
                {formatCompactTokens(toolsBlock.tokens)} tok
              </div>
              <div className="text-[10.5px] text-[var(--text-muted)]">{formatPct(toolsBlock.share)}</div>
            </div>
          </button>

          {expandedBlocks.tools ? (
            <div className="space-y-2 border-t border-[var(--border-subtle)] px-4 py-3">
              {analytics.toolGroups.length === 0 ? (
                <div className="text-xs text-[var(--text-muted)]">无工具声明</div>
              ) : (
                analytics.toolGroups.map((grp, idx) => {
                  const label =
                    grp.origin === "mcp"
                      ? `mcp:${grp.server}`
                      : grp.origin === "extension"
                      ? `ext:${grp.extension}`
                      : grp.origin;
                  return (
                    <div
                      key={`${label}-${idx}`}
                      className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)]/50 px-3 py-2"
                    >
                      <div className="flex items-center justify-between gap-2 text-xs">
                        <span className="inline-flex items-center gap-1.5 font-mono font-semibold text-[var(--text-primary)]">
                          <Wrench className="h-3 w-3 text-[var(--text-muted)]" />
                          {label}
                          <span className="font-normal text-[var(--text-muted)]">({grp.count})</span>
                        </span>
                        <span className="font-mono text-[11px] text-[var(--text-secondary)] tabular-nums">
                          {formatCompactTokens(grp.tokens)} tok
                        </span>
                      </div>
                      <div className="mt-1.5 flex flex-wrap gap-1">
                        {grp.names.map((n) => (
                          <span
                            key={n}
                            className="rounded bg-[var(--bg-surface)] px-1.5 py-0.5 font-mono text-[10px] text-[var(--text-secondary)]"
                          >
                            {n}
                          </span>
                        ))}
                      </div>
                    </div>
                  );
                })
              )}
            </div>
          ) : null}
        </section>

        <CacheBreakpointDivider
          label="Cache Breakpoint #2 · Static Prefix End"
          active={toolsBlock.cacheBreakpoint}
          hash={analytics.prefixHash}
        />

        {/* BLOCK 3: Runtime Context */}
        <section
          onMouseEnter={() => onHoverBlock("runtime")}
          onMouseLeave={() => onHoverBlock(null)}
          className="overflow-hidden rounded-2xl border bg-[var(--bg-surface)] transition"
          style={{
            borderColor: hoveredBlock === "runtime" ? BLOCK_COLORS.runtime : "var(--border-subtle)",
            boxShadow: "var(--shadow-xs)",
          }}
        >
          <button
            type="button"
            onClick={() => onToggleBlock("runtime")}
            className="flex w-full items-center justify-between gap-2 px-4 py-3 text-left transition hover:bg-[var(--bg-surface-hover)]/40"
          >
            <div className="flex items-center gap-2.5">
              {expandedBlocks.runtime ? (
                <ChevronDown className="h-4 w-4 text-[var(--text-muted)]" />
              ) : (
                <ChevronRight className="h-4 w-4 text-[var(--text-muted)]" />
              )}
              <span className="h-2.5 w-2.5 rounded-xs" style={{ backgroundColor: BLOCK_COLORS.runtime }} />
              <div>
                <div className="text-[13px] font-semibold text-[var(--text-primary)]">
                  3. Runtime Context · 动态环境与增量规范
                </div>
                <div className="text-[11px] text-[var(--text-muted)]">
                  窗口起点冻结基线 &lt;environment_context&gt; · 变更 &lt;environment_delta&gt; · 子目录 &lt;nested_instructions&gt;
                </div>
              </div>
            </div>
            <div className="text-right font-mono tabular-nums">
              <div className="text-xs font-semibold text-[var(--text-primary)]">
                {formatCompactTokens(runtimeBlock.tokens)} tok
              </div>
              <div className="text-[10.5px] text-[var(--text-muted)]">{formatPct(runtimeBlock.share)}</div>
            </div>
          </button>

          {expandedBlocks.runtime ? (
            <div className="space-y-2 border-t border-[var(--border-subtle)] px-4 py-3 text-xs text-[var(--text-secondary)]">
              {analytics.environmentSource === "unavailable" ? (
                <div
                  className="rounded-xl border px-3 py-2 text-[11px]"
                  style={{
                    borderColor: "var(--warning-border)",
                    backgroundColor: "var(--warning-bg)",
                    color: "var(--warning-text)",
                  }}
                >
                  该离线会话尚未写入 FrozenEnvironment 快照，加载会话到内存后可查看完整的静态前缀与动态环境基线。
                </div>
              ) : null}
              {analytics.runtimeBlocks.length > 0 ? (
                analytics.runtimeBlocks.map((rb, idx) => (
                  <details
                    key={`rb-${rb.kind}-${rb.itemId ?? idx}`}
                    className="overflow-hidden rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)]/50"
                  >
                    <summary className="flex cursor-pointer items-center justify-between gap-2 px-3 py-2 font-mono text-[11px] hover:bg-[var(--bg-surface-hover)]/50">
                      <span className="truncate text-[var(--text-primary)]">
                        {rb.kind}
                        {rb.path ? ` · ${rb.path}` : ""}
                        {rb.itemId ? ` (${rb.itemId})` : ""}
                      </span>
                      <span className="shrink-0 text-[10.5px] text-[var(--text-muted)] tabular-nums">
                        {formatCompactTokens(rb.tokens)} tok · {formatBytes(rb.bytes)}
                      </span>
                    </summary>
                    {rb.text ? (
                      <pre className="max-h-56 overflow-auto whitespace-pre-wrap break-words border-t border-[var(--border-subtle)] bg-[var(--bg-code)] p-3 font-mono text-[11px] leading-relaxed text-[var(--text-secondary)]">
                        {rb.text}
                      </pre>
                    ) : null}
                  </details>
                ))
              ) : (
                <div className="rounded-xl bg-[var(--bg-surface-subtle)] p-3 font-mono text-[11px] leading-relaxed">
                  <div>cwd: {session.cwd}</div>
                  <div>model: {analytics.modelId}</div>
                  <div className="mt-1.5 font-sans text-[11px] text-[var(--text-muted)]">
                    当前窗口尚未注入动态环境块（首次 Run 启动时会在窗口起点冻结基线环境）。
                  </div>
                </div>
              )}
            </div>
          ) : null}
        </section>

        {/* BLOCK 4: Messages (Active Branch Nodes) */}
        <section
          onMouseEnter={() => onHoverBlock("messages")}
          onMouseLeave={() => onHoverBlock(null)}
          className="overflow-hidden rounded-2xl border bg-[var(--bg-surface)] transition"
          style={{
            borderColor: hoveredBlock === "messages" ? BLOCK_COLORS.messages : "var(--border-subtle)",
            boxShadow: "var(--shadow-xs)",
          }}
        >
          <button
            type="button"
            onClick={() => onToggleBlock("messages")}
            className="flex w-full items-center justify-between gap-2 px-4 py-3 text-left transition hover:bg-[var(--bg-surface-hover)]/40"
          >
            <div className="flex items-center gap-2.5">
              {expandedBlocks.messages ? (
                <ChevronDown className="h-4 w-4 text-[var(--text-muted)]" />
              ) : (
                <ChevronRight className="h-4 w-4 text-[var(--text-muted)]" />
              )}
              <span className="h-2.5 w-2.5 rounded-xs" style={{ backgroundColor: BLOCK_COLORS.messages }} />
              <div>
                <div className="text-[13px] font-semibold text-[var(--text-primary)]">
                  4. Messages · 活动分支对话流 ({analytics.contextNodes.filter((n) => n.status !== "compacted").length} 活跃节点)
                </div>
                <div className="text-[11px] text-[var(--text-muted)]">
                  只追加历史，尾部挂第 3 处缓存断点；支持节点级回读 Artifact 与 Tree 联动
                </div>
              </div>
            </div>
            <div className="text-right font-mono tabular-nums">
              <div className="text-xs font-semibold text-[var(--text-primary)]">
                {formatCompactTokens(messagesBlock.tokens)} tok
              </div>
              <div className="text-[10.5px] text-[var(--text-muted)]">{formatPct(messagesBlock.share)}</div>
            </div>
          </button>

          {expandedBlocks.messages ? (
            <div className="border-t border-[var(--border-subtle)] px-4 py-3">
              {/* Filter Pills */}
              <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
                <div className="flex flex-wrap items-center gap-1 text-[11px]">
                  {(
                    [
                      ["active", `上下文内 (${analytics.contextNodes.filter((n) => n.status !== "compacted").length})`],
                      ["heavy", "高耗 Top"],
                      ["truncated", `已截断 (${analytics.governance.truncatedCount})`],
                      ["pruned", `已清理 (${analytics.governance.prunedCount})`],
                      ["compacted", `已折叠 (${analytics.governance.compactedNodeCount})`],
                    ] as Array<[NodeFilter, string]>
                  ).map(([k, lbl]) => (
                    <button
                      key={k}
                      type="button"
                      onClick={() => setNodeFilter(k)}
                      className={`rounded-md px-2 py-0.5 font-medium transition ${
                        nodeFilter === k
                          ? "bg-[var(--accent)] text-[var(--accent-fg)]"
                          : "bg-[var(--bg-surface-subtle)] text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
                      }`}
                    >
                      {lbl}
                    </button>
                  ))}
                </div>
              </div>

              {filteredNodes.length === 0 ? (
                <div className="rounded-xl border border-dashed border-[var(--border-subtle)] py-6 text-center text-xs text-[var(--text-muted)]">
                  当前筛选条件下无节点
                </div>
              ) : (
                <div className="max-h-[460px] space-y-1.5 overflow-y-auto pr-0.5">
                  {filteredNodes.map(renderNodeRow)}
                </div>
              )}
            </div>
          ) : null}
        </section>

        <CacheBreakpointDivider label="Cache Breakpoint #3 · History Tail" active={messagesBlock.cacheBreakpoint} />
      </div>

      {/* =================================================================
          RIGHT (5 cols): 12-Way Authoritative Breakdown + 4-Layer Governance
         ================================================================= */}
      <div className="flex flex-col gap-3.5 xl:col-span-5">
        {/* Card A: 12-Way Breakdown */}
        <section
          className="rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4"
          style={{ boxShadow: "var(--shadow-xs)" }}
        >
          <div className="flex items-center justify-between">
            <div className="flex items-center gap-2">
              <Layers className="h-4 w-4 text-[var(--text-secondary)]" />
              <h3 className="text-[13px] font-semibold text-[var(--text-primary)]">
                上下文 12 细项分解
              </h3>
            </div>
            <span className="font-mono text-[11px] text-[var(--text-muted)] tabular-nums">
              {formatCompactTokens(currentInput)} tok
            </span>
          </div>

          <div className="mt-3.5 flex flex-col items-center gap-4 sm:flex-row">
            <DonutChart
              slices={donutSlices}
              centerValue={formatCompactTokens(currentInput)}
              centerLabel="下步输入"
              hoveredKey={hoveredBlock}
              onHover={(k) => onHoverBlock(k as FourBlockKey | null)}
            />

            <div className="w-full flex-1 space-y-1">
              {analytics.twelveBreakdown.map((entry) => {
                const isBlockHovered = hoveredBlock === entry.block;
                return (
                  <div
                    key={entry.key}
                    onMouseEnter={() => onHoverBlock(entry.block)}
                    onMouseLeave={() => onHoverBlock(null)}
                    className={`flex items-center justify-between gap-2 rounded-md px-1.5 py-0.5 text-[11.5px] transition ${
                      isBlockHovered ? "bg-[var(--bg-surface-hover)]" : ""
                    }`}
                  >
                    <span className="inline-flex min-w-0 items-center gap-1.5 text-[var(--text-primary)]">
                      <span className="h-2 w-2 shrink-0 rounded-xs" style={{ backgroundColor: entry.color }} />
                      <span className="truncate">{entry.label}</span>
                    </span>
                    <span className="shrink-0 font-mono text-[11px] tabular-nums">
                      <span className="text-[var(--text-primary)]">{formatCompactTokens(entry.tokens)}</span>
                      <span className="ml-1.5 text-[var(--text-muted)]">{formatPct(entry.share)}</span>
                    </span>
                  </div>
                );
              })}
            </div>
          </div>
        </section>

        {/* Card B: 4-Layer Long-Context Governance */}
        <section
          className="rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4"
          style={{ boxShadow: "var(--shadow-xs)" }}
        >
          <div className="flex items-center gap-2">
            <Sparkles className="h-4 w-4 text-[var(--text-secondary)]" />
            <h3 className="text-[13px] font-semibold text-[var(--text-primary)]">
              四层长上下文治理实态
            </h3>
          </div>

          <div className="mt-3 space-y-2.5 text-xs">
            {/* Layer 1 */}
            <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)]/50 p-3">
              <div className="flex items-center justify-between">
                <span className="font-medium text-[var(--text-primary)]">Layer 1 · 工具输出截断外置</span>
                <span className="font-mono text-[11px] font-semibold text-[var(--text-primary)] tabular-nums">
                  {analytics.governance.truncatedCount} 处
                </span>
              </div>
              <div className="mt-1 text-[11px] text-[var(--text-muted)]">
                超限输出写入同会话 ArtifactStore，保留头 40% + 尾 60% 并提供 <code className="font-mono">artifact://</code> 分页回读
                {analytics.governance.truncatedOriginalBytes > 0
                  ? `（累计原载荷 ${formatBytes(analytics.governance.truncatedOriginalBytes)}）`
                  : ""}
              </div>
              {analytics.governance.artifacts.length > 0 ? (
                <div className="mt-2 flex flex-wrap gap-1.5">
                  {analytics.governance.artifacts.slice(0, 6).map((art) => (
                    <button
                      key={art.artifactId}
                      type="button"
                      onClick={() => openArtifactViewer(session.id, art.artifactId, `${art.toolName} (${art.itemId})`)}
                      className="inline-flex items-center gap-1 rounded-md border border-[var(--accent-border)] bg-[var(--accent-soft)] px-2 py-0.5 font-mono text-[10px] text-[var(--accent-text)] hover:brightness-95"
                    >
                      <FileCode2 className="h-2.5 w-2.5" />
                      {art.toolName} · {art.artifactId}
                    </button>
                  ))}
                </div>
              ) : null}
            </div>

            {/* Layer 2 */}
            <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)]/50 p-3">
              <div className="flex items-center justify-between">
                <span className="inline-flex items-center gap-1.5 font-medium text-[var(--text-primary)]">
                  <Scissors className="h-3.5 w-3.5 text-[var(--accent)]" />
                  Layer 2 · 缓存感知 Prune
                </span>
                <span className="font-mono text-[11px] font-semibold tabular-nums" style={{ color: "var(--success-text)" }}>
                  已回收 {formatCompactTokens(analytics.governance.prunedSavedTokens)} tok
                </span>
              </div>
              <div className="mt-1 flex flex-wrap items-center gap-x-3 gap-y-0.5 font-mono text-[10.5px] text-[var(--text-muted)] tabular-nums">
                <span>总清理 {analytics.governance.prunedCount}</span>
                <span>superseded {analytics.governance.prunedSupersededCount}</span>
                <span>aged {analytics.governance.prunedAgedCount}</span>
                <span>manual {analytics.governance.prunedManualCount}</span>
              </div>
            </div>

            {/* Layer 3 */}
            <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)]/50 p-3">
              <div className="flex items-center justify-between">
                <span className="font-medium text-[var(--text-primary)]">Layer 3 · 锚定式 Compact 检查点</span>
                <span className="font-mono text-[11px] font-semibold text-[var(--text-primary)] tabular-nums">
                  {analytics.governance.compactionCheckpointsCount} 次 · 折叠 {analytics.governance.compactedNodeCount} 节点
                </span>
              </div>
              {analytics.governance.latestRetainedFromItemId ? (
                <div className="mt-1.5 flex items-center justify-between gap-2 text-[11px] text-[var(--text-secondary)]">
                  <span className="font-mono">
                    保留起点 retainedFrom: <strong>{analytics.governance.latestRetainedFromItemId}</strong>
                  </span>
                  <button
                    type="button"
                    onClick={() => jumpToTreeNode(analytics.governance.latestRetainedFromItemId!)}
                    className="inline-flex items-center gap-1 text-[var(--accent-text)] hover:underline"
                  >
                    <GitBranch className="h-3 w-3" />
                    在 Tree 查看边界
                  </button>
                </div>
              ) : (
                <div className="mt-1 text-[11px] text-[var(--text-muted)]">
                  尚未触发检查点压缩，当前活动分支完整保留在上下文中
                </div>
              )}
            </div>

            {/* Layer 4 / Thinking */}
            <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)]/50 p-3">
              <div className="flex items-center justify-between">
                <span className="font-medium text-[var(--text-primary)]">跨协议思考块 &amp; 前缀缓存健康</span>
                <span className="font-mono text-[11px] text-[var(--text-secondary)] tabular-nums">
                  {analytics.budget?.lastStepCache
                    ? `上步命中 ${formatPct(analytics.budget.lastStepCache.hitRate)}`
                    : "暂无缓存统计"}
                </span>
              </div>
              <div className="mt-1 flex flex-wrap items-center gap-x-3 gap-y-0.5 font-mono text-[10.5px] text-[var(--text-muted)] tabular-nums">
                <span>thinking retained {analytics.governance.thinkingRetainedCount}</span>
                <span>stripped {analytics.governance.thinkingStrippedCount}</span>
                {analytics.budget?.lastStepCache ? (
                  <>
                    <span>read {formatCompactTokens(analytics.budget.lastStepCache.cacheReadTokens)}</span>
                    <span>write {formatCompactTokens(analytics.budget.lastStepCache.cacheWriteTokens)}</span>
                  </>
                ) : null}
              </div>
            </div>
          </div>
        </section>
      </div>
    </div>
  );
}
