import type {
  ContentPart,
  ContextBudgetView,
  ContextNodeView,
  Item,
  ModelInfo,
  Run,
  Session,
  SessionContextView,
  SessionTreeView,
  StepSummary,
} from "../protocol/types";
import type { SessionViewState } from "../store";

// =============================================================================
// Color Palette & Formatting Helpers
// =============================================================================

export const CATEGORY_COLORS = {
  systemPrompt: "#6366f1",
  toolDefs: "#f59e0b",
  userMessages: "#22c55e",
  injected: "#a855f7",
  skills: "#f97316",
  assistantMessages: "#3b82f6",
  reasoning: "#8b5cf6",
  assistantReply: "#ec4899",
  toolCalls: "#14b8a6",
  toolResults: "#10b981",
  modelWait: "#3b82f6",
  toolExec: "#10b981",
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

export function formatPct(ratio: number): string {
  if (!Number.isFinite(ratio) || ratio <= 0) return "0%";
  const pct = ratio * 100;
  return pct < 0.1 ? "<0.1%" : `${pct.toFixed(1)}%`;
}

export function formatShortPct(ratio: number): string {
  if (!Number.isFinite(ratio) || ratio <= 0) return "0%";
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

export function extractContentText(parts?: ContentPart[] | null): string {
  if (!parts || parts.length === 0) return "";
  return parts
    .map((p) => {
      if (p.type === "text") return p.text;
      if (p.type === "image") return `[image: ${p.mediaType}]`;
      if (p.type === "file") return `[file: ${p.name ?? p.path ?? p.uri ?? "attachment"}]`;
      return `[custom:${p.kind}]`;
    })
    .join("\n");
}

// =============================================================================
// Public Analytics View Models (Projected Directly from SessionContextView)
// =============================================================================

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
}

export interface SessionOverviewStats {
  runCount: number;
  stepCount: number;
  skillsLoadedCount: number;
  assistantRepliesCount: number;
  injectionsCount: number;
  compactionsCount: number;
  prunedCount: number;
  truncatedCount: number;
  branchesCount: number;
  ioTotal: number;
  userMessagesCount: number;
  fileReadsCount: number;
  fileWritesCount: number;
  imagesCount: number;
  toolCallsTotal: number;
  toolBreakdown: NamedCount[];
  shellExecTotal: number;
  shellCommands: NamedCount[];
}

export interface DonutSlice {
  key: string;
  label: string;
  value: number;
  share: number;
  color: string;
  sublabel?: string;
}

export interface TokenAnalytics {
  totalTokens: number;
  inputTokens: number;
  outputTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens: number;
  reasoningTokens: number;
  cacheHitRate: number | null;
  slices: DonutSlice[];
}

export interface TimelineGanttSegment {
  globalStepIndex: number;
  phase: "model_wait" | "tool_exec";
  label: string;
  durationMs: number;
  color: string;
}

export interface TimingAnalytics {
  activeDurationMs: number;
  totalWallMs: number;
  outputTokensPerSec: number | null;
  slices: DonutSlice[];
  ganttSegments: TimelineGanttSegment[];
}

export type ContextCategoryKey =
  | "system_prompt"
  | "tool_defs"
  | "user_messages"
  | "injected"
  | "skills"
  | "assistant_messages"
  | "tool_results";

export interface ContextBrowserItem {
  id: string;
  title: string;
  subtitle?: string;
  tokens: number;
  content: string;
  itemId?: string;
  badge?: string;
  isError?: boolean;
  durationMs?: number | null;
}

export interface ContextCategoryGroup {
  key: ContextCategoryKey;
  label: string;
  color: string;
  tokens: number;
  share: number;
  count: number;
  items: ContextBrowserItem[];
  deltaCount?: number;
  deltaTokens?: number;
}

export interface ContextSnapshot {
  key: string;
  label: string;
  timestamp?: string | null;
  estimatedTotalTokens: number;
  actualTotalTokens: number | null;
  categories: ContextCategoryGroup[];
}

export interface TrendPoint {
  key: string;
  label: string;
  shortLabel: string;
  runIndex: number;
  globalStepIndex: number;
  timestamp?: string | null;
  systemPrompt: number;
  toolDefs: number;
  userMessages: number;
  injected: number;
  skills: number;
  assistantMessages: number;
  toolResults: number;
  estimatedTotal: number;
  actualInputTokens: number | null;
  outputTokens: number;
  cacheReadTokens: number;
  deltaTokens: number;
  durationMs: number;
  toolCallCount: number;
  compacted: boolean;
}

export interface SessionAnalytics {
  orderedRuns: Run[];
  orderedSteps: OrderedStep[];
  overview: SessionOverviewStats;
  tokens: TokenAnalytics;
  timing: TimingAnalytics;
  modelName: string;
  modelProvider: string | null;
  modelApi: string | null;
  contextWindow: number | null;
  budget: ContextBudgetView | null;
  currentSnapshot: ContextSnapshot;
  stepSnapshots: Record<number, ContextSnapshot>;
  stepTrend: TrendPoint[];
  runTrend: TrendPoint[];
  lastActivityTime: string | null;
}

// =============================================================================
// Authoritative Projection Helpers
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

function buildAuthoritativeCurrentSnapshot(
  session: Session,
  ctx: SessionContextView | null,
  itemsById: Map<string, Item>
): ContextSnapshot {
  const b = ctx?.breakdown;
  const sysItems: ContextBrowserItem[] = [];
  const toolDefItems: ContextBrowserItem[] = [];
  const userItems: ContextBrowserItem[] = [];
  const injectedItems: ContextBrowserItem[] = [];
  const skillItems: ContextBrowserItem[] = [];
  const assistantItems: ContextBrowserItem[] = [];
  const toolResultItems: ContextBrowserItem[] = [];

  for (const [idx, block] of (ctx?.system ?? []).entries()) {
    if (block.kind === "base") {
      sysItems.push({
        id: `sys:base:${idx}`,
        title: "Base System Prompt",
        subtitle: `${block.bytes.toLocaleString()} bytes${block.cacheBreakpoint ? " · cache breakpoint" : ""}`,
        tokens: block.tokens,
        content: block.text ?? "[base system prompt]",
      });
    } else if (block.kind === "agents_md") {
      const p = block.path ?? "AGENTS.md";
      injectedItems.push({
        id: `sys:agents:${idx}`,
        title: p.split("/").slice(-2).join("/") || p,
        subtitle: p,
        tokens: block.tokens,
        content: block.text ?? p,
        badge: "AGENTS.md",
      });
    } else if (block.kind === "skills_catalog") {
      skillItems.push({
        id: `sys:skills:${idx}`,
        title: `Skills Catalog (${block.count ?? 0})`,
        subtitle: `${block.bytes.toLocaleString()} bytes`,
        tokens: block.tokens,
        content: block.text ?? `${block.count ?? 0} discovered skills`,
        badge: "catalog",
      });
    }
  }

  for (const [idx, grp] of (ctx?.tools.groups ?? []).entries()) {
    const badge = grp.server ? `mcp:${grp.server}` : grp.extension ? `ext:${grp.extension}` : grp.origin;
    toolDefItems.push({
      id: `tools:${badge}:${idx}`,
      title: `${badge} (${grp.count} tools)`,
      subtitle: grp.names.slice(0, 6).join(", "),
      tokens: grp.tokens,
      content: grp.names.join("\n"),
      badge: grp.origin,
    });
  }

  if (b && b.runtimeContext > 0) {
    injectedItems.push({
      id: "runtime:env",
      title: "<environment_context> & runtime blocks",
      subtitle: "Frozen window baseline & deltas",
      tokens: b.runtimeContext,
      content: `cwd: ${session.cwd}`,
      badge: "runtime",
    });
  }

  for (const node of ctx?.nodes ?? []) {
    if (node.status === "compacted") continue;
    const item = node.itemId ? itemsById.get(node.itemId) : undefined;
    const itemText =
      item && ("content" in item) ? extractContentText(item.content) : item?.type === "compaction" ? item.summary : "";
    const body = itemText || node.preview || `[${node.nodeKind}]`;

    if (node.nodeKind === "user") {
      const entry: ContextBrowserItem = {
        id: node.itemId,
        itemId: node.itemId,
        title: (node.preview ?? body).slice(0, 72) || "[user]",
        subtitle: `${node.delivery ?? "prompt"} · ${node.itemId}`,
        tokens: node.tokens,
        content: body,
        badge: node.delivery && node.delivery !== "prompt" ? node.delivery : undefined,
      };
      if (node.delivery === "steer" || node.delivery === "follow_up") injectedItems.push(entry);
      else userItems.push(entry);
    } else if (node.nodeKind === "compaction") {
      injectedItems.push({
        id: node.itemId,
        itemId: node.itemId,
        title: "Compaction Checkpoint",
        subtitle: node.itemId,
        tokens: node.tokens,
        content: body,
        badge: "compaction",
      });
    } else if (node.nodeKind === "assistant") {
      const calls = node.toolCalls ?? [];
      assistantItems.push({
        id: node.itemId,
        itemId: node.itemId,
        title: calls.length > 0 ? `Assistant → ${calls.join(", ")}` : (node.preview ?? "Assistant reply").slice(0, 72),
        subtitle: `${node.itemId}${node.thinkingStatus && node.thinkingStatus !== "none" ? ` · thinking:${node.thinkingStatus}` : ""}`,
        tokens: node.tokens,
        content: body,
        badge: node.thinkingStatus === "stripped" ? "thinking stripped" : undefined,
      });
    } else if (node.nodeKind === "tool_result") {
      const badge =
        node.status === "pruned"
          ? `pruned:${node.pruneReason ?? "aged"}`
          : node.status === "truncated"
          ? "truncated"
          : node.origin ?? undefined;
      const details = [
        node.itemId,
        node.originalTokens ? `orig ${formatCompactTokens(node.originalTokens)} tok` : null,
        node.originalLines ? `${node.originalLines} lines` : null,
        node.artifactId ? node.artifactId : null,
      ]
        .filter(Boolean)
        .join(" · ");
      toolResultItems.push({
        id: node.itemId,
        itemId: node.itemId,
        title: `${node.toolName ?? "tool"} → result`,
        subtitle: details,
        tokens: node.tokens,
        content: node.preview ?? body,
        badge,
      });
    }
  }

  const rawGroups: Array<{
    key: ContextCategoryKey;
    label: string;
    color: string;
    tokens: number;
    items: ContextBrowserItem[];
  }> = [
    { key: "system_prompt", label: "系统提示词", color: CATEGORY_COLORS.systemPrompt, tokens: b?.systemBase ?? 0, items: sysItems },
    {
      key: "tool_defs",
      label: "工具定义",
      color: CATEGORY_COLORS.toolDefs,
      tokens: b ? b.toolsBuiltin + b.toolsExtension + b.toolsMcp : 0,
      items: toolDefItems,
    },
    { key: "user_messages", label: "用户消息", color: CATEGORY_COLORS.userMessages, tokens: b?.userMessages ?? 0, items: userItems },
    {
      key: "injected",
      label: "注入内容",
      color: CATEGORY_COLORS.injected,
      tokens: b ? b.instructions + b.compactionSummary + b.runtimeContext : 0,
      items: injectedItems,
    },
    { key: "skills", label: "技能目录", color: CATEGORY_COLORS.skills, tokens: b?.skillsCatalog ?? 0, items: skillItems },
    {
      key: "assistant_messages",
      label: "助手消息",
      color: CATEGORY_COLORS.assistantMessages,
      tokens: b ? b.assistantText + b.assistantThinking : 0,
      items: assistantItems,
    },
    { key: "tool_results", label: "工具结果", color: CATEGORY_COLORS.toolResults, tokens: b?.toolResults ?? 0, items: toolResultItems },
  ];

  const breakdownTotal = rawGroups.reduce((s, g) => s + g.tokens, 0);
  const currentInput = ctx?.budget.currentInputTokens ?? breakdownTotal;

  return {
    key: "current",
    label: "当前 · 下一次请求",
    timestamp: session.updatedAt,
    estimatedTotalTokens: breakdownTotal,
    actualTotalTokens: ctx ? currentInput : null,
    categories: rawGroups.map((g) => ({
      key: g.key,
      label: g.label,
      color: g.color,
      tokens: g.tokens,
      share: breakdownTotal > 0 ? g.tokens / breakdownTotal : 0,
      count: g.items.length,
      items: g.items,
    })),
  };
}

export function applySnapshotDiff(
  target: ContextSnapshot,
  baseline: ContextSnapshot | null
): ContextSnapshot {
  if (!baseline) return target;
  const baseByKey = new Map(baseline.categories.map((c) => [c.key, c]));
  return {
    ...target,
    categories: target.categories.map((cat) => {
      const prev = baseByKey.get(cat.key);
      return prev
        ? { ...cat, deltaCount: cat.count - prev.count, deltaTokens: cat.tokens - prev.tokens }
        : cat;
    }),
  };
}

export function computeSessionAnalytics(
  session: Session,
  view: SessionViewState,
  models: ModelInfo[]
): SessionAnalytics {
  const items = view.items ?? [];
  const tree: SessionTreeView | null = view.tree;
  const ctx: SessionContextView | null = view.context;

  const modelInfo =
    models.find((m) => m.id === session.model.id) ??
    models.find((m) => m.id.endsWith(`/${session.model.id}`)) ??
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

  const orderedRuns = [...(view.runs ?? [])].sort((a, b) => a.createdAt.localeCompare(b.createdAt));
  const orderedSteps: OrderedStep[] = [];
  let globalIdx = 0;
  for (let rIdx = 0; rIdx < orderedRuns.length; rIdx++) {
    const run = orderedRuns[rIdx];
    const runSteps = [...(view.stepsByRun[run.id] ?? [])].sort((a, b) => a.stepIndex - b.stepIndex);
    for (const step of runSteps) {
      globalIdx += 1;
      const startMs = parseIsoMs(step.startedAt);
      const endMs = parseIsoMs(step.completedAt);
      const durationMs = startMs !== null && endMs !== null ? Math.max(0, endMs - startMs) : 0;
      orderedSteps.push({
        globalStepIndex: globalIdx,
        runIndex: rIdx + 1,
        run,
        step,
        items: itemsByRunStep.get(`${run.id}:${step.stepIndex}`) ?? [],
        durationMs,
      });
    }
  }

  // Overview counters from authoritative items, tree, and context nodes
  let skillsLoadedCount = 0;
  let assistantRepliesCount = 0;
  let userMessagesCount = 0;
  let fileReadsCount = 0;
  let fileWritesCount = 0;
  let imagesCount = 0;
  let steerOrFollowUpCount = 0;
  let compactionsCount = 0;
  let shellExecTotal = 0;
  const toolCounts = new Map<string, number>();
  const shellCmdCounts = new Map<string, number>();

  for (const item of items) {
    if (item.type === "user_message") {
      userMessagesCount += 1;
      imagesCount += item.content.filter((p) => p.type === "image").length;
      if (item.delivery === "steer" || item.delivery === "follow_up") steerOrFollowUpCount += 1;
      if (extractContentText(item.content).includes("SKILL.md")) skillsLoadedCount += 1;
    } else if (item.type === "assistant_message") {
      if (item.phase === "final") assistantRepliesCount += 1;
    } else if (item.type === "tool_call") {
      toolCounts.set(item.toolName, (toolCounts.get(item.toolName) ?? 0) + 1);
      const lower = item.toolName.toLowerCase();
      if (READ_TOOLS.has(lower)) fileReadsCount += 1;
      if (WRITE_TOOLS.has(lower)) fileWritesCount += 1;
      if (JSON.stringify(item.arguments ?? {}).includes("SKILL.md")) skillsLoadedCount += 1;
      if (SHELL_TOOLS.has(lower)) {
        shellExecTotal += 1;
        const cmd = item.arguments?.command;
        if (typeof cmd === "string") {
          for (const bin of extractShellBins(cmd)) {
            shellCmdCounts.set(bin, (shellCmdCounts.get(bin) ?? 0) + 1);
          }
        }
      }
    } else if (item.type === "compaction") {
      compactionsCount += 1;
    }
  }

  let branchesCount = 0;
  if (tree) {
    const childCount = new Map<string, number>();
    for (const node of tree.nodes) {
      const pk = node.parentItemId ?? "__root__";
      childCount.set(pk, (childCount.get(pk) ?? 0) + 1);
    }
    for (const cnt of childCount.values()) {
      if (cnt > 1) branchesCount += cnt - 1;
    }
  }

  const prunedCount = (ctx?.nodes ?? []).filter((n) => n.status === "pruned").length;
  const truncatedCount = (ctx?.nodes ?? []).filter((n) => n.status === "truncated").length;
  const instructionsCount = (ctx?.system ?? []).filter((b) => b.kind === "agents_md").length;

  const toolBreakdown: NamedCount[] = [...toolCounts.entries()]
    .sort((a, b) => b[1] - a[1])
    .map(([name, count], idx) => ({ name, count, color: CHIP_PALETTE[idx % CHIP_PALETTE.length] }));
  const shellCommands: NamedCount[] = [...shellCmdCounts.entries()]
    .sort((a, b) => b[1] - a[1])
    .map(([name, count], idx) => ({ name, count, color: CHIP_PALETTE[(idx + 3) % CHIP_PALETTE.length] }));

  const overview: SessionOverviewStats = {
    runCount: orderedRuns.length || (session.runCount ?? 0),
    stepCount: orderedSteps.length,
    skillsLoadedCount,
    assistantRepliesCount,
    injectionsCount: instructionsCount + steerOrFollowUpCount,
    compactionsCount,
    prunedCount,
    truncatedCount,
    branchesCount,
    ioTotal: userMessagesCount + fileReadsCount + fileWritesCount + imagesCount,
    userMessagesCount,
    fileReadsCount,
    fileWritesCount,
    imagesCount,
    toolCallsTotal: toolBreakdown.reduce((s, t) => s + t.count, 0),
    toolBreakdown,
    shellExecTotal,
    shellCommands,
  };

  const currentSnapshot = buildAuthoritativeCurrentSnapshot(session, ctx, itemsById);

  // Per-step trend points projected from authoritative StepSummary.usage + static prefix breakdown
  const b = ctx?.breakdown;
  const staticSys = b?.systemBase ?? 0;
  const staticTools = b ? b.toolsBuiltin + b.toolsExtension + b.toolsMcp : 0;
  const staticInj = b ? b.instructions + b.runtimeContext : 0;
  const staticSkills = b?.skillsCatalog ?? 0;
  const staticPrefix = staticSys + staticTools + staticInj + staticSkills;
  const histTotal = Math.max(1, (b?.userMessages ?? 0) + (b?.assistantText ?? 0) + (b?.assistantThinking ?? 0) + (b?.toolResults ?? 0) + (b?.compactionSummary ?? 0));
  const userRatio = (b?.userMessages ?? 0) / histTotal;
  const asstRatio = ((b?.assistantText ?? 0) + (b?.assistantThinking ?? 0)) / histTotal;
  const compRatio = (b?.compactionSummary ?? 0) / histTotal;

  const stepSnapshots: Record<number, ContextSnapshot> = {};
  const stepTrend: TrendPoint[] = [];
  let prevTotal = 0;

  for (const os of orderedSteps) {
    const actualInput = os.step.usage.inputTokens ?? null;
    const stepTotal = actualInput ?? currentSnapshot.estimatedTotalTokens;
    const remHistory = Math.max(0, stepTotal - staticPrefix);
    const userT = Math.round(remHistory * userRatio);
    const asstT = Math.round(remHistory * asstRatio);
    const compT = Math.round(remHistory * compRatio);
    const toolResT = Math.max(0, remHistory - userT - asstT - compT);
    const deltaTokens = os.globalStepIndex === 1 ? stepTotal : stepTotal - prevTotal;
    prevTotal = stepTotal;

    stepSnapshots[os.globalStepIndex] = {
      ...currentSnapshot,
      key: `step:${os.globalStepIndex}`,
      label: `第 ${os.runIndex} 轮 · 第 ${os.step.stepIndex} 步`,
      timestamp: os.step.completedAt ?? os.step.startedAt,
      estimatedTotalTokens: stepTotal,
      actualTotalTokens: actualInput,
    };

    stepTrend.push({
      key: `step:${os.globalStepIndex}`,
      label: `第 ${os.runIndex} 轮 · 第 ${os.step.stepIndex} 步`,
      shortLabel: `${os.globalStepIndex}`,
      runIndex: os.runIndex,
      globalStepIndex: os.globalStepIndex,
      timestamp: os.step.completedAt ?? os.step.startedAt,
      systemPrompt: staticSys,
      toolDefs: staticTools,
      userMessages: userT,
      injected: staticInj + compT,
      skills: staticSkills,
      assistantMessages: asstT,
      toolResults: toolResT,
      estimatedTotal: stepTotal,
      actualInputTokens: actualInput,
      outputTokens: os.step.usage.outputTokens ?? 0,
      cacheReadTokens: os.step.usage.cacheReadTokens ?? 0,
      deltaTokens,
      durationMs: os.durationMs,
      toolCallCount: os.items.filter((i) => i.type === "tool_call").length,
      compacted: os.items.some((i) => i.type === "compaction") || (os.globalStepIndex > 1 && deltaTokens < -2000),
    });
  }

  const runTrendMap = new Map<number, TrendPoint>();
  for (const pt of stepTrend) {
    const prev = runTrendMap.get(pt.runIndex);
    runTrendMap.set(
      pt.runIndex,
      prev
        ? {
            ...pt,
            key: `run:${pt.runIndex}`,
            label: `第 ${pt.runIndex} 轮`,
            shortLabel: `R${pt.runIndex}`,
            outputTokens: prev.outputTokens + pt.outputTokens,
            cacheReadTokens: prev.cacheReadTokens + pt.cacheReadTokens,
            durationMs: prev.durationMs + pt.durationMs,
            toolCallCount: prev.toolCallCount + pt.toolCallCount,
            compacted: prev.compacted || pt.compacted,
          }
        : { ...pt, key: `run:${pt.runIndex}`, label: `第 ${pt.runIndex} 轮`, shortLabel: `R${pt.runIndex}` }
    );
  }
  const runTrend = [...runTrendMap.values()].sort((a, b) => a.runIndex - b.runIndex);

  // Token Donut from authoritative breakdown & session.usage
  const sumIn = orderedSteps.reduce((s, o) => s + (o.step.usage.inputTokens ?? 0), 0);
  const sumOut = orderedSteps.reduce((s, o) => s + (o.step.usage.outputTokens ?? 0), 0);
  const sumCacheR = orderedSteps.reduce((s, o) => s + (o.step.usage.cacheReadTokens ?? 0), 0);
  const sumCacheW = orderedSteps.reduce((s, o) => s + (o.step.usage.cacheWriteTokens ?? 0), 0);
  const sumReason = orderedSteps.reduce((s, o) => s + (o.step.usage.reasoningTokens ?? 0), 0);

  const inputTokens = session.usage.inputTokens ?? sumIn;
  const outputTokens = session.usage.outputTokens ?? sumOut;
  const cacheReadTokens = session.usage.cacheReadTokens ?? sumCacheR;
  const cacheWriteTokens = session.usage.cacheWriteTokens ?? sumCacheW;
  const reasoningTokens = session.usage.reasoningTokens ?? sumReason;
  const totalTokens =
    session.usage.totalTokens ?? (inputTokens + outputTokens || (ctx?.budget.currentInputTokens ?? 0));

  const cacheHitRate =
    ctx?.budget.lastStepCache?.hitRate ??
    (inputTokens > 0 && cacheReadTokens > 0 ? Math.min(1, cacheReadTokens / inputTokens) : null);

  const rawSlices = [
    { key: "system_prompt", label: "系统提示词", value: b?.systemBase ?? 0, color: CATEGORY_COLORS.systemPrompt },
    { key: "tool_defs", label: "工具定义", value: staticTools, color: CATEGORY_COLORS.toolDefs },
    { key: "user_messages", label: "用户消息", value: b?.userMessages ?? 0, color: CATEGORY_COLORS.userMessages },
    { key: "injected", label: "注入内容", value: (b?.instructions ?? 0) + (b?.compactionSummary ?? 0) + (b?.runtimeContext ?? 0), color: CATEGORY_COLORS.injected },
    { key: "skills", label: "技能目录", value: b?.skillsCatalog ?? 0, color: CATEGORY_COLORS.skills },
    { key: "tool_results", label: "工具结果", value: b?.toolResults ?? 0, color: CATEGORY_COLORS.toolCalls },
    { key: "reasoning", label: "模型思考", value: (b?.assistantThinking ?? 0) || reasoningTokens, color: CATEGORY_COLORS.reasoning },
    { key: "assistant_reply", label: "模型回复", value: (b?.assistantText ?? 0) || Math.max(0, outputTokens - reasoningTokens), color: CATEGORY_COLORS.assistantReply },
  ];
  const sliceSum = rawSlices.reduce((s, x) => s + x.value, 0);

  const tokens: TokenAnalytics = {
    totalTokens,
    inputTokens,
    outputTokens,
    cacheReadTokens,
    cacheWriteTokens,
    reasoningTokens,
    cacheHitRate,
    slices: rawSlices.map((s) => ({
      ...s,
      share: sliceSum > 0 ? s.value / sliceSum : 0,
    })),
  };

  // Timing Donut & Gantt directly from StepSummary wall durations
  let inferenceMs = 0;
  let toolStepMs = 0;
  let inferenceSteps = 0;
  let toolSteps = 0;
  const ganttSegments: TimelineGanttSegment[] = [];

  for (const os of orderedSteps) {
    if (os.durationMs <= 0) continue;
    const hasTools = os.step.finishReason === "tool_calls" || os.items.some((i) => i.type === "tool_call");
    if (hasTools) {
      toolStepMs += os.durationMs;
      toolSteps += 1;
      ganttSegments.push({
        globalStepIndex: os.globalStepIndex,
        phase: "tool_exec",
        label: "推理 + 工具步骤",
        durationMs: os.durationMs,
        color: CATEGORY_COLORS.toolExec,
      });
    } else {
      inferenceMs += os.durationMs;
      inferenceSteps += 1;
      ganttSegments.push({
        globalStepIndex: os.globalStepIndex,
        phase: "model_wait",
        label: "模型回复步骤",
        durationMs: os.durationMs,
        color: CATEGORY_COLORS.modelWait,
      });
    }
  }

  const totalWallMs = inferenceMs + toolStepMs;
  const timingDenom = totalWallMs || 1;
  const outputTokensPerSec =
    outputTokens > 0 && totalWallMs > 200 ? Math.round(outputTokens / (totalWallMs / 1_000)) : null;

  const timing: TimingAnalytics = {
    activeDurationMs: totalWallMs,
    totalWallMs,
    outputTokensPerSec,
    slices: [
      {
        key: "model_wait",
        label: "纯推理步骤",
        value: inferenceMs,
        share: inferenceMs / timingDenom,
        color: CATEGORY_COLORS.modelWait,
        sublabel: `${formatDurationMs(inferenceMs)} · ${inferenceSteps}步`,
      },
      {
        key: "tool_exec",
        label: "工具调用步骤",
        value: toolStepMs,
        share: toolStepMs / timingDenom,
        color: CATEGORY_COLORS.toolExec,
        sublabel: `${formatDurationMs(toolStepMs)} · ${toolSteps}步`,
      },
    ],
    ganttSegments,
  };

  return {
    orderedRuns,
    orderedSteps,
    overview,
    tokens,
    timing,
    modelName: ctx?.modelId ?? session.model.id,
    modelProvider: session.model.provider ?? modelInfo?.provider ?? null,
    modelApi: modelInfo?.api ?? null,
    contextWindow: ctx?.budget.contextWindow ?? modelInfo?.contextWindow ?? null,
    budget: ctx?.budget ?? null,
    currentSnapshot,
    stepSnapshots,
    stepTrend,
    runTrend,
    lastActivityTime: orderedSteps[orderedSteps.length - 1]?.step.completedAt ?? session.updatedAt,
  };
}

export function lookupNodeTokens(
  ctx: SessionContextView | null,
  itemId: string
): ContextNodeView | null {
  if (!ctx) return null;
  return ctx.nodes.find((n) => n.itemId === itemId) ?? null;
}
