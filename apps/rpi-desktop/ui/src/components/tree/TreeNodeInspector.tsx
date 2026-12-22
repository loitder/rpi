import {
  BarChart3,
  BookOpen,
  Check,
  Copy,
  ExternalLink,
  FileCode2,
  GitFork,
  Layers,
  Terminal,
  Wrench,
} from "lucide-react";
import { useState } from "react";
import {
  BLOCK_COLORS,
  formatBytes,
  formatClockTime,
  formatCompactTokens,
  formatDurationMs,
  formatPct,
} from "../../analytics/contextMetrics";
import type {
  ContextNodeView,
  HistoryNode,
  Session,
  SessionTreeNode,
  StepSummary,
  TreeNodeKind,
} from "../../protocol/types";
import { useDesktopStore } from "../../store";

export type ContextScopeState = "in_context" | "compacted" | "inactive";

interface TreeNodeInspectorProps {
  session: Session;
  node: SessionTreeNode | null;
  fullNode: HistoryNode | null;
  loadingNode: boolean;
  isHead: boolean;
  isIdle: boolean;
  scope: ContextScopeState;
  contextNode: ContextNodeView | null;
  stepSummary: StepSummary | null;
  globalStepIndex: number | null;
  runIndex: number | null;
  onSelectNodeId: (nodeId: string) => void;
}

function nodeKindMeta(kind: TreeNodeKind): { label: string; color: string } {
  switch (kind) {
    case "user":
      return { label: "user", color: BLOCK_COLORS.userMessages };
    case "assistant":
      return { label: "assistant", color: BLOCK_COLORS.assistantText };
    case "tool_result":
      return { label: "tool_result", color: BLOCK_COLORS.toolResults };
    case "compaction":
      return { label: "compaction", color: BLOCK_COLORS.compactionSummary };
    default:
      return { label: kind, color: BLOCK_COLORS.runtime };
  }
}

function scopeBadgeMeta(scope: ContextScopeState): { label: string; bg: string; color: string } {
  switch (scope) {
    case "in_context":
      return { label: "当前上下文", bg: "var(--success-bg)", color: "var(--success-text)" };
    case "compacted":
      return { label: "Compacted 已折叠", bg: "var(--warning-bg)", color: "var(--warning-text)" };
    case "inactive":
      return { label: "Inactive 侧分支", bg: "var(--bg-surface-subtle)", color: "var(--text-muted)" };
  }
}

export function TreeNodeInspector({
  session,
  node,
  fullNode,
  loadingNode,
  isHead,
  isIdle,
  scope,
  contextNode,
  stepSummary,
  globalStepIndex,
  runIndex,
  onSelectNodeId,
}: TreeNodeInspectorProps) {
  const checkoutBranch = useDesktopStore((s) => s.checkoutBranch);
  const forkSession = useDesktopStore((s) => s.forkSession);
  const compactSession = useDesktopStore((s) => s.compactSession);
  const jumpToChatItem = useDesktopStore((s) => s.jumpToChatItem);
  const jumpToInspectorStep = useDesktopStore((s) => s.jumpToInspectorStep);
  const openArtifactViewer = useDesktopStore((s) => s.openArtifactViewer);

  const [copiedKey, setCopiedKey] = useState<string | null>(null);

  const handleCopy = async (key: string, text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      setCopiedKey(key);
      window.setTimeout(() => setCopiedKey(null), 1400);
    } catch {
      // Ignore clipboard failures.
    }
  };

  if (!node) {
    return (
      <div className="flex flex-1 items-center justify-center p-6 text-xs text-[var(--text-muted)]">
        在左侧选择任意节点查看完整 HistoryNode 内容、上下文状态并执行分支操作
      </div>
    );
  }

  const meta = nodeKindMeta(node.kind);
  const scopeMeta = scopeBadgeMeta(scope);

  const stepDurationMs =
    stepSummary?.startedAt && stepSummary?.completedAt
      ? Math.max(0, Date.parse(stepSummary.completedAt) - Date.parse(stepSummary.startedAt))
      : null;
  const stepCacheHit =
    stepSummary?.usage.inputTokens &&
    stepSummary.usage.inputTokens > 0 &&
    stepSummary.usage.cacheReadTokens !== null &&
    stepSummary.usage.cacheReadTokens !== undefined
      ? Math.min(1, stepSummary.usage.cacheReadTokens / stepSummary.usage.inputTokens)
      : null;

  const savedTokens =
    contextNode?.status === "pruned" &&
    contextNode.originalTokens &&
    contextNode.originalTokens > contextNode.tokens
      ? contextNode.originalTokens - contextNode.tokens
      : null;

  const artifactId =
    contextNode?.artifactId ??
    (fullNode?.kind === "tool_result" ? fullNode.artifactId ?? null : null);

  return (
    <>
      {/* Detail Header */}
      <div className="border-b border-[var(--border-subtle)] px-4 py-3">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex flex-wrap items-center gap-1.5">
            <span className="font-mono text-xs font-semibold text-[var(--text-primary)]">
              {node.id}
            </span>
            <span
              className="rounded px-1.5 py-0.5 font-mono text-[10px] font-semibold"
              style={{ backgroundColor: `${meta.color}1f`, color: meta.color }}
            >
              {meta.label}
            </span>
            <span
              className="rounded px-1.5 py-0.5 font-mono text-[10px] font-medium"
              style={{ backgroundColor: scopeMeta.bg, color: scopeMeta.color }}
            >
              {scopeMeta.label}
            </span>
            {isHead ? (
              <span
                className="rounded px-1.5 py-0.5 font-mono text-[10px] font-bold"
                style={{ backgroundColor: "var(--success-bg)", color: "var(--success-text)" }}
              >
                HEAD
              </span>
            ) : null}
          </div>
          <span className="font-mono text-[10.5px] text-[var(--text-muted)]">
            {formatClockTime(node.createdAt)}
          </span>
        </div>

        {/* Authoritative Context & Step Telemetry Strip */}
        <div className="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1 font-mono text-[10.5px] text-[var(--text-secondary)] tabular-nums">
          {runIndex && node.stepIndex ? (
            <span className="font-semibold text-[var(--text-primary)]">
              R{runIndex}·S{node.stepIndex}
            </span>
          ) : null}
          {contextNode ? (
            <span>
              上下文:{" "}
              <strong className="text-[var(--text-primary)]">
                {formatCompactTokens(contextNode.tokens)} tok
              </strong>{" "}
              · {contextNode.status}
            </span>
          ) : null}
          {stepDurationMs !== null ? (
            <span>
              步耗时 {formatDurationMs(stepDurationMs)}
              {stepSummary?.modelDurationMs !== null && stepSummary?.modelDurationMs !== undefined
                ? ` (模型 ${formatDurationMs(stepSummary.modelDurationMs)}${
                    stepSummary.toolDurationMs !== null && stepSummary.toolDurationMs !== undefined
                      ? ` / 工具 ${formatDurationMs(stepSummary.toolDurationMs)}`
                      : ""
                  })`
                : ""}
            </span>
          ) : null}
          {stepCacheHit !== null ? (
            <span style={{ color: "var(--success-text)" }}>缓存 {formatPct(stepCacheHit)}</span>
          ) : null}
          {globalStepIndex !== null ? (
            <button
              type="button"
              onClick={() => jumpToInspectorStep(globalStepIndex)}
              className="inline-flex items-center gap-1 text-[var(--accent-text)] hover:underline"
            >
              <BarChart3 className="h-3 w-3" />
              步遥测
            </button>
          ) : null}
        </div>

        {/* Governance Disposition Banner (truncated / pruned / thinking / artifact) */}
        {(contextNode &&
          (contextNode.status === "truncated" ||
            contextNode.status === "pruned" ||
            (contextNode.thinkingStatus && contextNode.thinkingStatus !== "none"))) ||
        artifactId ? (
          <div className="mt-2.5 flex flex-wrap items-center justify-between gap-2 rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)] px-3 py-2 text-[11px]">
            <div className="flex flex-wrap items-center gap-2 font-mono text-[var(--text-secondary)]">
              {contextNode?.status === "truncated" ||
              (fullNode?.kind === "tool_result" && fullNode.truncated) ? (
                <span style={{ color: "var(--warning-text)" }}>
                  truncated · 原{" "}
                  {contextNode?.originalLines ??
                    (fullNode?.kind === "tool_result" ? fullNode.originalLines : null) ??
                    "?"}{" "}
                  行 (
                  {formatBytes(
                    contextNode?.originalBytes ??
                      (fullNode?.kind === "tool_result" ? fullNode.originalBytes : null)
                  )}
                  )
                </span>
              ) : null}
              {contextNode?.status === "pruned" ? (
                <span style={{ color: "var(--success-text)" }}>
                  pruned:{contextNode.pruneReason ?? "aged"}
                  {savedTokens ? ` · 回收 ${formatCompactTokens(savedTokens)} tok` : ""}
                </span>
              ) : null}
              {contextNode?.thinkingStatus && contextNode.thinkingStatus !== "none" ? (
                <span>thinking: {contextNode.thinkingStatus}</span>
              ) : null}
            </div>
            {artifactId ? (
              <button
                type="button"
                onClick={() =>
                  openArtifactViewer(
                    session.id,
                    artifactId,
                    `${
                      contextNode?.toolName ??
                      (fullNode?.kind === "tool_result" ? fullNode.toolName : node.kind)
                    } (${node.id})`
                  )
                }
                className="inline-flex items-center gap-1 rounded-md border border-[var(--accent-border)] bg-[var(--accent-soft)] px-2 py-0.5 font-mono text-[10.5px] font-medium text-[var(--accent-text)] transition hover:brightness-95"
              >
                <FileCode2 className="h-3 w-3" />
                查看完整 Artifact ({artifactId})
              </button>
            ) : null}
          </div>
        ) : null}
      </div>

      {/* Specialized Body by Authoritative HistoryNode (4 Variants, Zero Projection Drift) */}
      <div className="min-h-0 flex-1 space-y-3 overflow-y-auto p-4 text-xs">
        {loadingNode && !fullNode ? (
          <div className="text-[var(--text-muted)]">正在按需加载节点真相 (`GET /nodes/{node.id}`)...</div>
        ) : fullNode?.kind === "user" ? (
          <div className="space-y-3">
            <div className="flex flex-wrap items-center gap-2 font-mono text-[10.5px] text-[var(--text-secondary)]">
              <span className="rounded bg-[var(--accent-soft)] px-1.5 py-0.5 text-[var(--accent-text)]">
                delivery: {fullNode.delivery}
              </span>
              {fullNode.skill ? (
                <span className="rounded bg-[var(--bg-surface-subtle)] px-1.5 py-0.5">
                  skill: /{fullNode.skill.name}
                </span>
              ) : null}
              {fullNode.envDelta ? (
                <span className="rounded bg-[var(--bg-surface-subtle)] px-1.5 py-0.5">
                  env_delta:{" "}
                  {[
                    fullNode.envDelta.gitBranch ? `branch=${fullNode.envDelta.gitBranch}` : null,
                    fullNode.envDelta.permissionMode
                      ? `mode=${fullNode.envDelta.permissionMode}`
                      : null,
                    fullNode.envDelta.sandbox ? `sandbox=${fullNode.envDelta.sandbox}` : null,
                  ]
                    .filter(Boolean)
                    .join(" · ")}
                </span>
              ) : null}
            </div>
            {fullNode.parts.map((part, idx) => {
              if (part.type === "text") {
                return (
                  <div key={`user-part-${idx}`}>
                    <div className="mb-1 flex items-center justify-between text-[11px] font-medium text-[var(--text-secondary)]">
                      <span>User Text</span>
                      <button
                        type="button"
                        onClick={() => void handleCopy(`u-${idx}`, part.text)}
                        className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[10px] hover:bg-[var(--bg-surface-hover)]"
                      >
                        {copiedKey === `u-${idx}` ? (
                          <Check className="h-3 w-3 text-[var(--success-text)]" />
                        ) : (
                          <Copy className="h-3 w-3" />
                        )}
                        复制
                      </button>
                    </div>
                    <pre className="max-h-[420px] overflow-auto whitespace-pre-wrap break-words rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-code)] p-3 font-mono text-[11.5px] leading-relaxed text-[var(--text-primary)]">
                      {part.text}
                    </pre>
                  </div>
                );
              }
              if (part.type === "image") {
                return (
                  <div
                    key={`user-img-${idx}`}
                    className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)] px-3 py-2 font-mono text-[11px] text-[var(--text-secondary)]"
                  >
                    [image: {part.mediaType} · {formatBytes(part.bytes)} · {part.artifactId}]
                  </div>
                );
              }
              return (
                <div
                  key={`user-file-${idx}`}
                  className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)] px-3 py-2 font-mono text-[11px] text-[var(--text-secondary)]"
                >
                  [file: {part.path}]
                </div>
              );
            })}
          </div>
        ) : fullNode?.kind === "assistant" ? (
          <div className="space-y-3">
            <div className="flex flex-wrap items-center gap-2 font-mono text-[10.5px] text-[var(--text-muted)]">
              <span>
                origin: {fullNode.origin.provider}/{fullNode.origin.model} ({fullNode.origin.api})
              </span>
              <span>· {fullNode.content.length} blocks</span>
            </div>
            {fullNode.content.map((block, idx) => {
              if (block.type === "thinking" || block.type === "redacted_thinking") {
                const body =
                  block.type === "thinking" ? block.thinking : "[redacted provider thinking]";
                return (
                  <details
                    key={`asst-think-${idx}`}
                    className="overflow-hidden rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)]/40"
                  >
                    <summary className="flex cursor-pointer items-center justify-between px-3 py-2 text-[11px] font-medium text-[var(--text-secondary)] hover:text-[var(--text-primary)]">
                      <span>Reasoning / Thinking</span>
                      {contextNode?.thinkingStatus ? (
                        <span className="font-mono text-[10px] text-[var(--text-muted)]">
                          {contextNode.thinkingStatus}
                        </span>
                      ) : null}
                    </summary>
                    <pre className="max-h-60 overflow-auto whitespace-pre-wrap break-words border-t border-[var(--border-subtle)] bg-[var(--bg-code)] p-3 font-mono text-[11px] leading-relaxed text-[var(--text-secondary)]">
                      {body}
                    </pre>
                  </details>
                );
              }
              if (block.type === "tool_call") {
                const argsText = JSON.stringify(block.arguments ?? {}, null, 2);
                return (
                  <div
                    key={`asst-call-${block.id}-${idx}`}
                    className="space-y-2 rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)]/40 p-3"
                  >
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <div className="flex items-center gap-2 font-mono font-semibold text-[var(--text-primary)]">
                        <Wrench className="h-3.5 w-3.5 text-[var(--accent)]" />
                        <span>{block.name}</span>
                        <span className="text-[10px] font-normal text-[var(--text-muted)]">
                          {block.id}
                        </span>
                      </div>
                      <button
                        type="button"
                        onClick={() => void handleCopy(`args-${idx}`, argsText)}
                        className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[10px] text-[var(--text-secondary)] hover:bg-[var(--bg-surface-hover)]"
                      >
                        {copiedKey === `args-${idx}` ? (
                          <Check className="h-3 w-3 text-[var(--success-text)]" />
                        ) : (
                          <Copy className="h-3 w-3" />
                        )}
                        复制入参
                      </button>
                    </div>
                    <pre className="max-h-52 overflow-auto rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-code)] p-2.5 font-mono text-[11px] leading-relaxed text-[var(--text-secondary)]">
                      {argsText}
                    </pre>
                  </div>
                );
              }
              return (
                <div key={`asst-text-${idx}`}>
                  <div className="mb-1 flex items-center justify-between text-[11px] font-medium text-[var(--text-secondary)]">
                    <span>Assistant Text</span>
                    <button
                      type="button"
                      onClick={() => void handleCopy(`text-${idx}`, block.text)}
                      className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[10px] hover:bg-[var(--bg-surface-hover)]"
                    >
                      {copiedKey === `text-${idx}` ? (
                        <Check className="h-3 w-3 text-[var(--success-text)]" />
                      ) : (
                        <Copy className="h-3 w-3" />
                      )}
                      复制
                    </button>
                  </div>
                  <pre className="max-h-[420px] overflow-auto whitespace-pre-wrap break-words rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-code)] p-3 font-mono text-[11.5px] leading-relaxed text-[var(--text-primary)]">
                    {block.text}
                  </pre>
                </div>
              );
            })}
          </div>
        ) : fullNode?.kind === "tool_result" ? (
          <div className="space-y-3">
            <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)]/50 px-3 py-2">
              <div className="flex flex-wrap items-center gap-2 font-mono text-[11px]">
                <Terminal className="h-3.5 w-3.5 text-[var(--accent)]" />
                <span className="font-semibold text-[var(--text-primary)]">
                  {fullNode.toolName}
                </span>
                <span className="text-[10px] text-[var(--text-muted)]">{fullNode.callId}</span>
                {fullNode.targetPath ? (
                  <span className="rounded bg-[var(--bg-surface)] px-1.5 py-0.5 text-[10px] text-[var(--text-secondary)]">
                    {fullNode.targetPath}
                  </span>
                ) : null}
              </div>
              <span
                className="rounded px-1.5 py-0.5 font-mono text-[10px] font-semibold"
                style={{
                  backgroundColor: fullNode.isError ? "var(--danger-bg)" : "var(--success-bg)",
                  color: fullNode.isError ? "var(--danger-text)" : "var(--success-text)",
                }}
              >
                {fullNode.isError ? "error" : "ok"}
              </span>
            </div>

            <div>
              <div className="mb-1 flex items-center justify-between text-[11px] font-medium text-[var(--text-secondary)]">
                <span>Tool Output</span>
                <button
                  type="button"
                  onClick={() => void handleCopy("tool-out", fullNode.content)}
                  className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[10px] hover:bg-[var(--bg-surface-hover)]"
                >
                  {copiedKey === "tool-out" ? (
                    <Check className="h-3 w-3 text-[var(--success-text)]" />
                  ) : (
                    <Copy className="h-3 w-3" />
                  )}
                  复制输出
                </button>
              </div>
              <pre className="max-h-[420px] overflow-auto whitespace-pre-wrap break-words rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-code)] p-3 font-mono text-[11px] leading-relaxed text-[var(--text-primary)]">
                {fullNode.content || "(empty output)"}
              </pre>
            </div>

            {fullNode.discoveredInstructions && fullNode.discoveredInstructions.length > 0 ? (
              <div className="space-y-1.5 rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)]/40 p-3">
                <div className="flex items-center gap-1.5 text-[11px] font-semibold text-[var(--text-primary)]">
                  <BookOpen className="h-3.5 w-3.5 text-[var(--accent)]" />
                  发现的子目录规范 (AGENTS.md)
                </div>
                {fullNode.discoveredInstructions.map((disc) => (
                  <div
                    key={disc.artifactId}
                    className="flex items-center justify-between gap-2 font-mono text-[10.5px]"
                  >
                    <span className="truncate text-[var(--text-secondary)]">{disc.path}</span>
                    <button
                      type="button"
                      onClick={() =>
                        openArtifactViewer(session.id, disc.artifactId, disc.path)
                      }
                      className="shrink-0 text-[var(--accent-text)] hover:underline"
                    >
                      {disc.artifactId}
                    </button>
                  </div>
                ))}
              </div>
            ) : null}
          </div>
        ) : fullNode?.kind === "compaction" ? (
          <div
            className="space-y-3 rounded-xl border p-3"
            style={{
              borderColor: "var(--warning-border)",
              backgroundColor: "var(--warning-bg)",
            }}
          >
            <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
              <span className="font-semibold" style={{ color: "var(--warning-text)" }}>
                Compaction Checkpoint ({fullNode.trigger}
                {fullNode.isSplitRun ? " · split-run" : ""})
              </span>
              <button
                type="button"
                onClick={() => onSelectNodeId(fullNode.retainedFrom)}
                className="rounded-md bg-[var(--bg-surface)] px-2 py-0.5 font-mono text-[10.5px] text-[var(--accent-text)] hover:underline"
              >
                retainedFrom → {fullNode.retainedFrom}
              </button>
            </div>
            {fullNode.tokensBefore || fullNode.tokensAfter ? (
              <div className="font-mono text-[10.5px] text-[var(--text-secondary)]">
                压缩前后: {formatCompactTokens(fullNode.tokensBefore)} →{" "}
                {formatCompactTokens(fullNode.tokensAfter)} tok
              </div>
            ) : null}
            <pre className="max-h-[360px] overflow-auto whitespace-pre-wrap break-words rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-3 font-mono text-[11.5px] leading-relaxed text-[var(--text-primary)]">
              {fullNode.summary}
            </pre>
            {fullNode.workingSet &&
            ((fullNode.workingSet.modifiedFiles?.length ?? 0) > 0 ||
              (fullNode.workingSet.readFiles?.length ?? 0) > 0 ||
              (fullNode.workingSet.activeSkills?.length ?? 0) > 0) ? (
              <div className="space-y-1 rounded-lg bg-[var(--bg-surface)] p-2.5 font-mono text-[10.5px] text-[var(--text-secondary)]">
                {(fullNode.workingSet.modifiedFiles?.length ?? 0) > 0 ? (
                  <div>modified: {fullNode.workingSet.modifiedFiles?.join(", ")}</div>
                ) : null}
                {(fullNode.workingSet.readFiles?.length ?? 0) > 0 ? (
                  <div>read: {fullNode.workingSet.readFiles?.join(", ")}</div>
                ) : null}
                {(fullNode.workingSet.activeSkills?.length ?? 0) > 0 ? (
                  <div>skills: {fullNode.workingSet.activeSkills?.join(", ")}</div>
                ) : null}
              </div>
            ) : null}
          </div>
        ) : node.preview ? (
          <pre className="overflow-auto whitespace-pre-wrap break-words rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-code)] p-3 font-mono text-[11.5px] leading-relaxed text-[var(--text-primary)]">
            {node.preview}
          </pre>
        ) : (
          <div className="text-[var(--text-muted)]">暂无可展示内容</div>
        )}
      </div>

      {/* Action Footer */}
      <div className="border-t border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)]/50 p-3.5">
        <div className="grid grid-cols-2 gap-2">
          <button
            type="button"
            disabled={!isIdle || isHead || !node.checkoutable}
            title={
              !node.checkoutable
                ? "该节点位于未闭合的并行工具批次中间，请选择整批结束的最后一个 tool_result 或整步聚合行"
                : "将活动分支 HEAD 切换到此节点"
            }
            onClick={() => void checkoutBranch(session.id, node.id)}
            className="inline-flex items-center justify-center gap-1.5 rounded-xl bg-[var(--accent)] px-3 py-2 text-xs font-medium text-[var(--accent-fg)] transition hover:bg-[var(--accent-hover)] disabled:opacity-40"
          >
            <Check className="h-3.5 w-3.5" />
            Checkout 此处
          </button>
          <button
            type="button"
            disabled={!node.checkoutable}
            title={
              !node.checkoutable
                ? "该节点位于未闭合的并行工具批次中间，无法在此分叉"
                : "从此节点分叉为新会话"
            }
            onClick={() => void forkSession(session.id, node.id)}
            className="inline-flex items-center justify-center gap-1.5 rounded-xl border border-[var(--border-default)] bg-[var(--bg-surface)] px-3 py-2 text-xs font-medium text-[var(--text-primary)] transition hover:bg-[var(--bg-surface-hover)] disabled:opacity-40"
          >
            <GitFork className="h-3.5 w-3.5" />
            Fork 新会话
          </button>
          <button
            type="button"
            disabled={!isIdle || !node.onActivePath}
            onClick={() => void compactSession(session.id, undefined, node.id)}
            title="压缩此节点之前的历史，从此节点开始完整保留"
            className="inline-flex items-center justify-center gap-1.5 rounded-xl border border-[var(--border-default)] bg-[var(--bg-surface)] px-3 py-2 text-xs font-medium text-[var(--text-secondary)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)] disabled:opacity-40"
          >
            <Layers className="h-3.5 w-3.5 text-[var(--accent)]" />
            压缩此前历史
          </button>
          <button
            type="button"
            disabled={!node.onActivePath}
            onClick={() => jumpToChatItem(node.id)}
            className="inline-flex items-center justify-center gap-1.5 rounded-xl border border-[var(--border-default)] bg-[var(--bg-surface)] px-3 py-2 text-xs font-medium text-[var(--text-secondary)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)] disabled:opacity-40"
          >
            <ExternalLink className="h-3.5 w-3.5" />
            定位到对话
          </button>
        </div>
      </div>
    </>
  );
}
