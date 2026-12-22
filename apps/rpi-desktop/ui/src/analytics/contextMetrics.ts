import type {
  ContextBreakdownView,
  ContextBudgetView,
  ContextNodeView,
  ContextToolGroupView,
  EnvironmentSource,
  Item,
  ModelInfo,
  Run,
  RuntimeBlockView,
  Session,
  SessionContextView,
  SessionTreeView,
  StepSummary,
  SystemBlockView,
} from "../protocol/types";
import type { SessionViewState } from "../store";

// =============================================================================
// Palette & Formatting Helpers
// =============================================================================

export const BLOCK_COLORS = {
  // 4-Block Request Architecture
  system: "#6366f1",
  tools: "#f59e0b",
  runtime: "#a855f7",
  messages: "#10b981",

  // 12-Way Authoritative Breakdown
  systemBase: "#6366f1",
  instructions: "#818cf8",
  skillsCatalog: "#f97316",
  toolsBuiltin: "#f59e0b",
  toolsExtension: "#fbbf24",
  toolsMcp: "#ea580c",
  runtimeContext: "#a855f7",
  compactionSummary: "#d97706",
  userMessages: "#22c55e",
  assistantText: "#3b82f6",
  assistantThinking: "#8b5cf6",
  toolResults: "#10b981",

  // Telemetry & Cache
  cacheRead: "#10b981",
  cacheWrite: "#6366f1",
  uncachedInput: "#f59e0b",
  outputText: "#3b82f6",
  reasoningOutput: "#8b5cf6",

  // Step Timing (Honest finishReason grouping)
  toolStep: "#10b981",
  replyStep: "#3b82f6",
  retryStep: "#f59e0b",
  errorStep: "#ef4444",
} as const;

export const CHIP_PALETTE = [
  "#10b981",
  "#3b82f6",
  "#8b5cf6",
  "#f59e0b",
  "#ec4899",
  "#06b6d4",
  "#f97316",
  "#6366f1",
] as const;

export function formatCompactTokens(n?: number | null): string {
  if (n === null || n === undefined || !Number.isFinite(n)) return "—";
  const abs = Math.abs(n);
  if (abs >= 1_000_000) return `${(n / 1_000_000).toFixed(abs >= 10_000_000 ? 1 : 2)}M`;
  if (abs >= 1_000) return `${(n / 1_000).toFixed(1)}k`;
  return `${Math.round(n)}`;
}

export function formatBytes(bytes?: number | null): string {
  if (bytes === null || bytes === undefined || !Number.isFinite(bytes)) return "—";
  if (bytes >= 1_048_576) return `${(bytes / 1_048_576).toFixed(1)} MB`;
  if (bytes >= 1_024) return `${(bytes / 1_024).toFixed(1)} KB`;
  return `${Math.round(bytes)} B`;
}

export function formatDurationMs(ms?: number | null): string {
  if (ms === null || ms === undefined || !Number.isFinite(ms) || ms < 0) return "—";
  if (ms < 1_000) return `${Math.round(ms)}ms`;
  const totalSec = ms / 1_000;
  if (totalSec < 60) return `${totalSec < 10 ? totalSec.toFixed(1) : Math.round(totalSec)}s`;
  const mins = Math.floor(totalSec / 60);
  const secs = Math.round(totalSec % 60);
  if (mins < 60) return secs > 0 ? `${mins}m${secs}s` : `${mins}m`;
  const hours = Math.floor(mins / 60);
  return `${hours}h${mins % 60}m`;
}

export function formatPct(ratio: number | null | undefined): string {
  if (ratio === null || ratio === undefined || !Number.isFinite(ratio) || ratio <= 0) return "0%";
  const pct = ratio * 100;
  return pct < 0.1 ? "<0.1%" : `${pct.toFixed(1)}%`;
}

export function formatShortPct(ratio: number | null | undefined): string {
  if (ratio === null || ratio === undefined || !Number.isFinite(ratio) || ratio <= 0) return "0%";
  const pct = ratio * 100;
  return pct < 1 ? (pct < 0.1 ? "<1%" : `${pct.toFixed(1)}%`) : `${Math.round(pct)}%`;
}

export function formatClockTime(iso?: string | null): string {
  if (!iso) return "—";
  const d = new Date(iso);
  return Number.isNaN(d.getTime())
    ? "—"
    : d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" });
}

export function extractContentText(parts?: Array<{ type: string; text?: string; mediaType?: string | null; name?: string | null; path?: string | null; uri?: string | null; kind?: string }> | null): string {
  if (!parts || parts.length === 0) return "";
  return parts
    .map((p) => {
      if (p.type === "text") return p.text ?? "";
      if (p.type === "image") return `[image: ${p.mediaType ?? "image"}]`;
      if (p.type === "file") return `[file: ${p.name ?? p.path ?? p.uri ?? "attachment"}]`;
      return `[custom:${p.kind ?? "part"}]`;
    })
    .join("\n");
}

export function lookupNodeContext(
  ctx: SessionContextView | null,
  itemId: string
): ContextNodeView | null {
  if (!ctx) return null;
  return ctx.nodes.find((n) => n.itemId === itemId) ?? null;
}

// =============================================================================
// Authoritative View Models (100% Derived from rpi Protocol, Zero Fake Data)
// =============================================================================

export type FourBlockKey = "system" | "tools" | "runtime" | "messages";

export interface BreakdownEntry {
  key: keyof ContextBreakdownView;
  block: FourBlockKey;
  label: string;
  tokens: number;
  share: number;
  color: string;
}

export interface FourBlockSummary {
  key: FourBlockKey;
  label: string;
  sublabel: string;
  tokens: number;
  share: number;
  color: string;
  cacheBreakpoint: boolean;
}

export interface GovernanceArtifactEntry {
  itemId: string;
  artifactId: string;
  toolName: string;
  status: "truncated" | "pruned";
  tokens: number;
  originalBytes?: number | null;
  originalLines?: number | null;
  originalTokens?: number | null;
  pruneReason?: string | null;
}

export interface GovernanceSummary {
  truncatedCount: number;
  truncatedOriginalBytes: number;
  prunedCount: number;
  prunedSupersededCount: number;
  prunedAgedCount: number;
  prunedManualCount: number;
  prunedSavedTokens: number;
  compactedNodeCount: number;
  compactionCheckpointsCount: number;
  latestCompactionItemId: string | null;
  latestRetainedFromItemId: string | null;
  thinkingRetainedCount: number;
  thinkingStrippedCount: number;
  artifacts: GovernanceArtifactEntry[];
}

export interface NamedCount {
  name: string;
  count: number;
  color: string;
}

export interface OrderedStep {
  globalStepIndex: number;
  runIndex: number;
  run: Run;
  step: StepSummary;
  items: Item[];
  durationMs: number;
  inputTokens: number;
  outputTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens: number;
  uncachedInputTokens: number;
  reasoningTokens: number;
  cacheHitRate: number | null;
  deltaInputTokens: number;
  toolCallCount: number;
  hasCompaction: boolean;
  stepKind: "tool" | "reply" | "retry" | "error";
}

export interface RunTelemetryPoint {
  runIndex: number;
  run: Run;
  stepCount: number;
  lastGlobalStepIndex: number;
  finalInputTokens: number;
  peakInputTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens: number;
  uncachedInputTokens: number;
  outputTokens: number;
  reasoningTokens: number;
  durationMs: number;
  retryCount: number;
  toolCallCount: number;
  hasCompaction: boolean;
  deltaInputTokens: number;
}

export interface CumulativeUsageSummary {
  totalTokens: number;
  inputTokens: number;
  outputTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens: number;
  uncachedInputTokens: number;
  reasoningTokens: number;
  visibleOutputTokens: number;
  cumulativeCacheHitRate: number | null;
  lastStepCacheHitRate: number | null;
  avgInputPerStep: number | null;
  avgOutputPerStep: number | null;
}

export interface TimingSummary {
  activeDurationMs: number;
  avgStepMs: number | null;
  maxStepMs: number | null;
  outputTokensPerSec: number | null;
  totalRetries: number;
  toolStepCount: number;
  toolStepMs: number;
  replyStepCount: number;
  replyStepMs: number;
}

export interface ActivitySummary {
  runCount: number;
  stepCount: number;
  userMessagesCount: number;
  assistantRepliesCount: number;
  toolCallsTotal: number;
  fileReadsCount: number;
  fileWritesCount: number;
  imagesCount: number;
  shellExecTotal: number;
  branchesCount: number;
  toolBreakdown: NamedCount[];
  shellCommands: NamedCount[];
}

export interface InspectorAnalytics {
  // Model & Budget (Authoritative from SessionContextView)
  modelId: string;
  modelProvider: string | null;
  modelApi: string | null;
  environmentSource: EnvironmentSource | null;
  prefixHash: string | null;
  budget: ContextBudgetView | null;
  breakdown: ContextBreakdownView | null;
  systemBlocks: SystemBlockView[];
  toolGroups: ContextToolGroupView[];
  toolsTotalCount: number;
  toolsCacheBreakpoint: boolean;
  runtimeBlocks: RuntimeBlockView[];
  contextNodes: ContextNodeView[];
  itemsById: Map<string, Item>;

  // 4-Block & 12-Way Anatomy
  fourBlocks: FourBlockSummary[];
  twelveBreakdown: BreakdownEntry[];
  governance: GovernanceSummary;

  // Telemetry & Trends (Authoritative from Run + StepSummary)
  orderedRuns: Run[];
  orderedSteps: OrderedStep[];
  runPoints: RunTelemetryPoint[];
  cumulativeUsage: CumulativeUsageSummary;
  timing: TimingSummary;
  activity: ActivitySummary;
  lastActivityTime: string | null;
}

// =============================================================================
// Projection Implementation
// =============================================================================

const READ_TOOLS = new Set(["read", "file_read", "grep", "find", "ls"]);
const WRITE_TOOLS = new Set(["write", "edit", "file_write", "file_edit"]);
const SHELL_TOOLS = new Set(["bash", "shell", "shell_exec"]);

function extractShellBins(command: string): string[] {
  const bins: string[] = [];
  for (const rawSeg of command.split(/(?:&&|\|\||[;|\n])/)) {
    const seg = rawSeg.trim();
    if (!seg || seg.startsWith("#")) continue;
    for (const tok of seg.split(/\s+/)) {
      const clean = tok.replace(/^[({]+/, "");
      if (!clean || /^[A-Za-z_][A-Za-z0-9_]*=/.test(clean)) continue;
      if (clean === "env" || clean === "sudo" || clean === "command" || clean === "time") continue;
      const bin = clean.includes("/") ? clean.split("/").pop() || clean : clean;
      if (/^[A-Za-z0-9._-]+$/.test(bin)) bins.push(bin);
      break;
    }
  }
  return bins;
}

function parseIsoMs(iso?: string | null): number | null {
  if (!iso) return null;
  const ms = Date.parse(iso);
  return Number.isNaN(ms) ? null : ms;
}

export function computeInspectorAnalytics(
  session: Session,
  view: SessionViewState,
  models: ModelInfo[]
): InspectorAnalytics {
  const items = view.items ?? [];
  const tree: SessionTreeView | null = view.tree;
  const ctx: SessionContextView | null = view.context;

  const modelId = ctx?.modelId ?? session.model.id;
  const modelInfo =
    models.find((m) => m.id === modelId) ??
    models.find((m) => m.id.endsWith(`/${modelId}`)) ??
    null;

  const itemsById = new Map<string, Item>(items.map((it) => [it.id, it]));
  const itemsByRunStep = new Map<string, Item[]>();
  for (const item of items) {
    if ("runId" in item && item.runId && "stepIndex" in item && item.stepIndex) {
      const k = `${item.runId}:${item.stepIndex}`;
      const list = itemsByRunStep.get(k);
      if (list) list.push(item);
      else itemsByRunStep.set(k, [item]);
    }
  }

  // 1. 4-Block & 12-Way Context Breakdown (1:1 from SessionContextView)
  const b = ctx?.breakdown ?? null;
  const systemTokens = b ? b.systemBase + b.instructions + b.skillsCatalog : 0;
  const toolsTokens = b ? b.toolsBuiltin + b.toolsExtension + b.toolsMcp : 0;
  const runtimeTokens = b ? b.runtimeContext : 0;
  const messagesTokens = b
    ? b.compactionSummary + b.userMessages + b.assistantText + b.assistantThinking + b.toolResults
    : 0;
  const breakdownTotal = systemTokens + toolsTokens + runtimeTokens + messagesTokens;

  const systemHasBreakpoint = (ctx?.system ?? []).some((blk) => Boolean(blk.cacheBreakpoint));
  const toolsHasBreakpoint = Boolean(ctx?.tools.cacheBreakpoint);
  const messagesHasBreakpoint = (ctx?.nodes ?? []).some((n) => n.status !== "compacted");

  const fourBlocks: FourBlockSummary[] = [
    {
      key: "system",
      label: "1. System",
      sublabel: "Base · AGENTS.md · Skills",
      tokens: systemTokens,
      share: breakdownTotal > 0 ? systemTokens / breakdownTotal : 0,
      color: BLOCK_COLORS.system,
      cacheBreakpoint: systemHasBreakpoint,
    },
    {
      key: "tools",
      label: "2. Tools",
      sublabel: `${ctx?.tools.totalCount ?? 0} declarations`,
      tokens: toolsTokens,
      share: breakdownTotal > 0 ? toolsTokens / breakdownTotal : 0,
      color: BLOCK_COLORS.tools,
      cacheBreakpoint: toolsHasBreakpoint,
    },
    {
      key: "runtime",
      label: "3. Runtime",
      sublabel: "Frozen env · Deltas · Nested",
      tokens: runtimeTokens,
      share: breakdownTotal > 0 ? runtimeTokens / breakdownTotal : 0,
      color: BLOCK_COLORS.runtime,
      cacheBreakpoint: false,
    },
    {
      key: "messages",
      label: "4. Messages",
      sublabel: "Active branch history",
      tokens: messagesTokens,
      share: breakdownTotal > 0 ? messagesTokens / breakdownTotal : 0,
      color: BLOCK_COLORS.messages,
      cacheBreakpoint: messagesHasBreakpoint,
    },
  ];

  const twelveBreakdown: BreakdownEntry[] = b
    ? (
        [
          ["systemBase", "system", "Base System", b.systemBase, BLOCK_COLORS.systemBase],
          ["instructions", "system", "AGENTS.md 规范", b.instructions, BLOCK_COLORS.instructions],
          ["skillsCatalog", "system", "Skills 目录索引", b.skillsCatalog, BLOCK_COLORS.skillsCatalog],
          ["toolsBuiltin", "tools", "Builtin 工具", b.toolsBuiltin, BLOCK_COLORS.toolsBuiltin],
          ["toolsExtension", "tools", "Extension 工具", b.toolsExtension, BLOCK_COLORS.toolsExtension],
          ["toolsMcp", "tools", "MCP 工具", b.toolsMcp, BLOCK_COLORS.toolsMcp],
          ["runtimeContext", "runtime", "Runtime 环境上下文", b.runtimeContext, BLOCK_COLORS.runtimeContext],
          ["compactionSummary", "messages", "Compaction 摘要", b.compactionSummary, BLOCK_COLORS.compactionSummary],
          ["userMessages", "messages", "用户消息", b.userMessages, BLOCK_COLORS.userMessages],
          ["assistantText", "messages", "助手文本与调用", b.assistantText, BLOCK_COLORS.assistantText],
          ["assistantThinking", "messages", "助手思考块", b.assistantThinking, BLOCK_COLORS.assistantThinking],
          ["toolResults", "messages", "工具结果", b.toolResults, BLOCK_COLORS.toolResults],
        ] as Array<[keyof ContextBreakdownView, FourBlockKey, string, number, string]>
      ).map(([key, block, label, tokens, color]) => ({
        key,
        block,
        label,
        tokens,
        share: breakdownTotal > 0 ? tokens / breakdownTotal : 0,
        color,
      }))
    : [];

  // 2. 4-Layer Governance Summary
  let truncatedCount = 0;
  let truncatedOriginalBytes = 0;
  let prunedCount = 0;
  let prunedSupersededCount = 0;
  let prunedAgedCount = 0;
  let prunedManualCount = 0;
  let prunedSavedTokens = 0;
  let compactedNodeCount = 0;
  let thinkingRetainedCount = 0;
  let thinkingStrippedCount = 0;
  const artifacts: GovernanceArtifactEntry[] = [];

  for (const node of ctx?.nodes ?? []) {
    if (node.status === "truncated") {
      truncatedCount += 1;
      truncatedOriginalBytes += node.originalBytes ?? 0;
      if (node.artifactId) {
        artifacts.push({
          itemId: node.itemId,
          artifactId: node.artifactId,
          toolName: node.toolName ?? "tool",
          status: "truncated",
          tokens: node.tokens,
          originalBytes: node.originalBytes,
          originalLines: node.originalLines,
        });
      }
    } else if (node.status === "pruned") {
      prunedCount += 1;
      if (node.pruneReason === "superseded") prunedSupersededCount += 1;
      else if (node.pruneReason === "aged") prunedAgedCount += 1;
      else if (node.pruneReason === "manual") prunedManualCount += 1;
      if (node.originalTokens && node.originalTokens > node.tokens) {
        prunedSavedTokens += node.originalTokens - node.tokens;
      }
      if (node.artifactId) {
        artifacts.push({
          itemId: node.itemId,
          artifactId: node.artifactId,
          toolName: node.toolName ?? "tool",
          status: "pruned",
          tokens: node.tokens,
          originalTokens: node.originalTokens,
          pruneReason: node.pruneReason,
        });
      }
    } else if (node.status === "compacted") {
      compactedNodeCount += 1;
    }

    if (node.thinkingStatus === "retained") thinkingRetainedCount += 1;
    else if (node.thinkingStatus === "stripped") thinkingStrippedCount += 1;
  }

  const compactionItems = items.filter(
    (it): it is Extract<Item, { type: "compaction" }> => it.type === "compaction"
  );
  const latestCompaction = compactionItems[compactionItems.length - 1] ?? null;

  const governance: GovernanceSummary = {
    truncatedCount,
    truncatedOriginalBytes,
    prunedCount,
    prunedSupersededCount,
    prunedAgedCount,
    prunedManualCount,
    prunedSavedTokens,
    compactedNodeCount,
    compactionCheckpointsCount: compactionItems.length,
    latestCompactionItemId: latestCompaction?.id ?? null,
    latestRetainedFromItemId: latestCompaction?.retainedFromItemId ?? null,
    thinkingRetainedCount,
    thinkingStrippedCount,
    artifacts,
  };

  // 3. Ordered Runs & Steps (Authoritative StepSummary Telemetry)
  const orderedRuns = [...(view.runs ?? [])].sort((a, b) => a.createdAt.localeCompare(b.createdAt));
  const orderedSteps: OrderedStep[] = [];
  let globalIdx = 0;
  let prevInput = 0;

  for (let rIdx = 0; rIdx < orderedRuns.length; rIdx++) {
    const run = orderedRuns[rIdx];
    const runSteps = [...(view.stepsByRun[run.id] ?? [])].sort((a, b) => a.stepIndex - b.stepIndex);
    for (const step of runSteps) {
      globalIdx += 1;
      const startMs = parseIsoMs(step.startedAt);
      const endMs = parseIsoMs(step.completedAt);
      const durationMs = startMs !== null && endMs !== null ? Math.max(0, endMs - startMs) : 0;

      const inputTokens = step.usage.inputTokens ?? 0;
      const outputTokens = step.usage.outputTokens ?? 0;
      const cacheReadTokens = step.usage.cacheReadTokens ?? 0;
      const cacheWriteTokens = step.usage.cacheWriteTokens ?? 0;
      const uncachedInputTokens = Math.max(0, inputTokens - cacheReadTokens - cacheWriteTokens);
      const reasoningTokens = step.usage.reasoningTokens ?? 0;
      const cacheHitRate =
        inputTokens > 0 && (step.usage.cacheReadTokens !== null && step.usage.cacheReadTokens !== undefined)
          ? Math.min(1, cacheReadTokens / inputTokens)
          : null;

      const stepItems = itemsByRunStep.get(`${run.id}:${step.stepIndex}`) ?? [];
      const toolCallCount = stepItems.filter((i) => i.type === "tool_call").length;
      const hasCompaction = stepItems.some((i) => i.type === "compaction");
      const deltaInputTokens = globalIdx === 1 ? inputTokens : inputTokens - prevInput;
      prevInput = inputTokens;

      const stepKind: OrderedStep["stepKind"] =
        step.status === "failed" || step.finishReason === "error"
          ? "error"
          : step.retryCount > 0
          ? "retry"
          : step.finishReason === "tool_calls" || toolCallCount > 0
          ? "tool"
          : "reply";

      orderedSteps.push({
        globalStepIndex: globalIdx,
        runIndex: rIdx + 1,
        run,
        step,
        items: stepItems,
        durationMs,
        inputTokens,
        outputTokens,
        cacheReadTokens,
        cacheWriteTokens,
        uncachedInputTokens,
        reasoningTokens,
        cacheHitRate,
        deltaInputTokens,
        toolCallCount,
        hasCompaction,
        stepKind,
      });
    }
  }

  // Group Steps by Run
  const runPoints: RunTelemetryPoint[] = [];
  let prevRunFinalInput = 0;
  for (let rIdx = 0; rIdx < orderedRuns.length; rIdx++) {
    const run = orderedRuns[rIdx];
    const rSteps = orderedSteps.filter((s) => s.run.id === run.id);
    if (rSteps.length === 0) continue;
    const last = rSteps[rSteps.length - 1];
    const finalInputTokens = last.inputTokens;
    const peakInputTokens = Math.max(...rSteps.map((s) => s.inputTokens));
    const deltaInputTokens = runPoints.length === 0 ? finalInputTokens : finalInputTokens - prevRunFinalInput;
    prevRunFinalInput = finalInputTokens;

    runPoints.push({
      runIndex: rIdx + 1,
      run,
      stepCount: rSteps.length,
      lastGlobalStepIndex: last.globalStepIndex,
      finalInputTokens,
      peakInputTokens,
      cacheReadTokens: rSteps.reduce((s, x) => s + x.cacheReadTokens, 0),
      cacheWriteTokens: rSteps.reduce((s, x) => s + x.cacheWriteTokens, 0),
      uncachedInputTokens: rSteps.reduce((s, x) => s + x.uncachedInputTokens, 0),
      outputTokens: rSteps.reduce((s, x) => s + x.outputTokens, 0),
      reasoningTokens: rSteps.reduce((s, x) => s + x.reasoningTokens, 0),
      durationMs: rSteps.reduce((s, x) => s + x.durationMs, 0),
      retryCount: rSteps.reduce((s, x) => s + x.step.retryCount, 0),
      toolCallCount: rSteps.reduce((s, x) => s + x.toolCallCount, 0),
      hasCompaction: rSteps.some((s) => s.hasCompaction),
      deltaInputTokens,
    });
  }

  // 4. Cumulative Usage (Authoritative Session Billable View)
  const sumIn = orderedSteps.reduce((s, x) => s + x.inputTokens, 0);
  const sumOut = orderedSteps.reduce((s, x) => s + x.outputTokens, 0);
  const sumCacheR = orderedSteps.reduce((s, x) => s + x.cacheReadTokens, 0);
  const sumCacheW = orderedSteps.reduce((s, x) => s + x.cacheWriteTokens, 0);
  const sumReason = orderedSteps.reduce((s, x) => s + x.reasoningTokens, 0);

  const inputTokens = session.usage.inputTokens ?? sumIn;
  const outputTokens = session.usage.outputTokens ?? sumOut;
  const cacheReadTokens = session.usage.cacheReadTokens ?? sumCacheR;
  const cacheWriteTokens = session.usage.cacheWriteTokens ?? sumCacheW;
  const reasoningTokens = session.usage.reasoningTokens ?? sumReason;
  const uncachedInputTokens = Math.max(0, inputTokens - cacheReadTokens - cacheWriteTokens);
  const visibleOutputTokens = Math.max(0, outputTokens - reasoningTokens);
  const totalTokens = session.usage.totalTokens ?? inputTokens + outputTokens;

  const cumulativeUsage: CumulativeUsageSummary = {
    totalTokens,
    inputTokens,
    outputTokens,
    cacheReadTokens,
    cacheWriteTokens,
    uncachedInputTokens,
    reasoningTokens,
    visibleOutputTokens,
    cumulativeCacheHitRate:
      inputTokens > 0 && cacheReadTokens > 0 ? Math.min(1, cacheReadTokens / inputTokens) : null,
    lastStepCacheHitRate:
      ctx?.budget.lastStepCache?.hitRate ??
      (orderedSteps.length > 0 ? orderedSteps[orderedSteps.length - 1].cacheHitRate : null),
    avgInputPerStep: orderedSteps.length > 0 ? Math.round(sumIn / orderedSteps.length) : null,
    avgOutputPerStep: orderedSteps.length > 0 ? Math.round(sumOut / orderedSteps.length) : null,
  };

  // 5. Timing Summary (Honest Step Wall-Clock Durations)
  let activeDurationMs = 0;
  let maxStepMs = 0;
  let totalRetries = 0;
  let toolStepCount = 0;
  let toolStepMs = 0;
  let replyStepCount = 0;
  let replyStepMs = 0;

  for (const os of orderedSteps) {
    activeDurationMs += os.durationMs;
    if (os.durationMs > maxStepMs) maxStepMs = os.durationMs;
    totalRetries += os.step.retryCount;
    if (os.stepKind === "tool") {
      toolStepCount += 1;
      toolStepMs += os.durationMs;
    } else {
      replyStepCount += 1;
      replyStepMs += os.durationMs;
    }
  }

  const timing: TimingSummary = {
    activeDurationMs,
    avgStepMs: orderedSteps.length > 0 ? Math.round(activeDurationMs / orderedSteps.length) : null,
    maxStepMs: orderedSteps.length > 0 ? maxStepMs : null,
    outputTokensPerSec:
      outputTokens > 0 && activeDurationMs > 200
        ? Math.round(outputTokens / (activeDurationMs / 1_000))
        : null,
    totalRetries,
    toolStepCount,
    toolStepMs,
    replyStepCount,
    replyStepMs,
  };

  // 6. Tool & I/O Activity Summary
  let userMessagesCount = 0;
  let assistantRepliesCount = 0;
  let fileReadsCount = 0;
  let fileWritesCount = 0;
  let imagesCount = 0;
  let shellExecTotal = 0;
  const toolCounts = new Map<string, number>();
  const shellCmdCounts = new Map<string, number>();

  for (const item of items) {
    if (item.type === "user_message") {
      userMessagesCount += 1;
      imagesCount += item.content.filter((p) => p.type === "image").length;
    } else if (item.type === "assistant_message") {
      if (item.phase === "final") assistantRepliesCount += 1;
    } else if (item.type === "tool_call") {
      toolCounts.set(item.toolName, (toolCounts.get(item.toolName) ?? 0) + 1);
      const lower = item.toolName.toLowerCase();
      if (READ_TOOLS.has(lower)) fileReadsCount += 1;
      if (WRITE_TOOLS.has(lower)) fileWritesCount += 1;
      if (SHELL_TOOLS.has(lower)) {
        shellExecTotal += 1;
        const cmd = item.arguments?.command;
        if (typeof cmd === "string") {
          for (const bin of extractShellBins(cmd)) {
            shellCmdCounts.set(bin, (shellCmdCounts.get(bin) ?? 0) + 1);
          }
        }
      }
    }
  }

  let branchesCount = 0;
  if (tree) {
    const childCount = new Map<string, number>();
    for (const node of tree.nodes) {
      const pk = node.parentId ?? "__root__";
      childCount.set(pk, (childCount.get(pk) ?? 0) + 1);
    }
    for (const cnt of childCount.values()) {
      if (cnt > 1) branchesCount += cnt - 1;
    }
  }

  const toolBreakdown: NamedCount[] = [...toolCounts.entries()]
    .sort((a, b) => b[1] - a[1])
    .map(([name, count], idx) => ({ name, count, color: CHIP_PALETTE[idx % CHIP_PALETTE.length] }));
  const shellCommands: NamedCount[] = [...shellCmdCounts.entries()]
    .sort((a, b) => b[1] - a[1])
    .map(([name, count], idx) => ({ name, count, color: CHIP_PALETTE[(idx + 3) % CHIP_PALETTE.length] }));

  const activity: ActivitySummary = {
    runCount: orderedRuns.length || (session.runCount ?? 0),
    stepCount: orderedSteps.length,
    userMessagesCount,
    assistantRepliesCount,
    toolCallsTotal: toolBreakdown.reduce((s, t) => s + t.count, 0),
    fileReadsCount,
    fileWritesCount,
    imagesCount,
    shellExecTotal,
    branchesCount,
    toolBreakdown,
    shellCommands,
  };

  const lastActivityTime =
    orderedSteps[orderedSteps.length - 1]?.step.completedAt ??
    orderedSteps[orderedSteps.length - 1]?.step.startedAt ??
    session.updatedAt;

  return {
    modelId,
    modelProvider: modelInfo?.provider ?? session.model.provider ?? null,
    modelApi: modelInfo?.api ?? null,
    environmentSource: ctx?.environmentSource ?? null,
    prefixHash: ctx?.prefixHash ?? null,
    budget: ctx?.budget ?? null,
    breakdown: b,
    systemBlocks: ctx?.system ?? [],
    toolGroups: ctx?.tools.groups ?? [],
    toolsTotalCount: ctx?.tools.totalCount ?? 0,
    toolsCacheBreakpoint: toolsHasBreakpoint,
    runtimeBlocks: ctx?.runtime ?? [],
    contextNodes: ctx?.nodes ?? [],
    itemsById,
    fourBlocks,
    twelveBreakdown,
    governance,
    orderedRuns,
    orderedSteps,
    runPoints,
    cumulativeUsage,
    timing,
    activity,
    lastActivityTime,
  };
}
