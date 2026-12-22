import {
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  ExternalLink,
  GitBranch,
  GitFork,
  Layers,
  RefreshCw,
  Search,
  Wrench,
} from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import {
  CATEGORY_COLORS,
  CHIP_PALETTE,
  extractContentText,
  formatClockTime,
  formatCompactTokens,
  lookupNodeTokens,
} from "../../analytics/contextMetrics";
import type {
  Item,
  Session,
  SessionTreeNode,
  StepSummary,
  TreeNodeKind,
} from "../../protocol/types";
import { useDesktopStore, type SessionViewState } from "../../store";

interface TreeWorkbenchProps {
  session: Session;
  view: SessionViewState;
}

type TreeGranularity = "grouped" | "items";
type NodeFilter = "all" | "user" | "assistant" | "tool" | "compaction" | "branch";

interface DisplayRow {
  rowKey: string;
  primaryNode: SessionTreeNode;
  nodes: SessionTreeNode[]; // 1 node in items mode, or grouped step nodes in grouped mode
  lane: number;
  parentRowIndex: number | null;
  parentLane: number | null;
  onActivePath: boolean;
  isHead: boolean;
  isBranchPoint: boolean;
  isGroupHeader: boolean;
  isGroupChild: boolean;
  groupKey?: string;
  stepSummary?: StepSummary | null;
  runLabel?: string;
}

const LANE_WIDTH = 18;
const ROW_HEIGHT = 48;

function laneColor(lane: number, onActivePath: boolean): string {
  if (lane === 0 && onActivePath) return "var(--accent)";
  return CHIP_PALETTE[lane % CHIP_PALETTE.length];
}

function nodeKindMeta(kind: TreeNodeKind): { label: string; color: string } {
  switch (kind) {
    case "user":
      return { label: "user", color: CATEGORY_COLORS.userMessages };
    case "assistant":
      return { label: "assistant", color: CATEGORY_COLORS.assistantMessages };
    case "tool_result":
      return { label: "tool", color: CATEGORY_COLORS.toolCalls };
    case "compaction":
      return { label: "compact", color: CATEGORY_COLORS.toolDefs };
    default:
      return { label: kind, color: CATEGORY_COLORS.injected };
  }
}

function itemSummaryLine(item: Item): string {
  switch (item.type) {
    case "user_message":
    case "assistant_message": {
      const txt = extractContentText(item.content).replace(/\s+/g, " ").trim();
      return txt || `[${item.type}]`;
    }
    case "tool_call": {
      const argsPreview = Object.entries(item.arguments ?? {})
        .slice(0, 2)
        .map(([k, v]) => `${k}=${typeof v === "string" ? v.slice(0, 32) : JSON.stringify(v)}`)
        .join(", ");
      return `${item.toolName}(${argsPreview})`;
    }
    case "reasoning":
      return (item.summary ?? item.text ?? "reasoning").replace(/\s+/g, " ").trim();
    case "compaction":
      return `Compaction: ${item.summary.replace(/\s+/g, " ").trim()}`;
    case "custom":
      return `custom:${item.kind}`;
  }
}

function previewText(node: SessionTreeNode): string {
  if (node.preview && node.preview.trim().length > 0) {
    return node.preview.trim();
  }
  const items = node.items ?? [];
  if (items.length > 0) {
    // Prefer visible message or tool call over reasoning when multiple items exist on one assistant node.
    const primary =
      items.find((it) => it.type === "assistant_message" || it.type === "user_message") ??
      items.find((it) => it.type === "tool_call") ??
      items[0];
    return itemSummaryLine(primary);
  }
  return `${node.nodeKind} (${node.itemId})`;
}

export function TreeWorkbench({ session, view }: TreeWorkbenchProps) {
  const loadSessionTree = useDesktopStore((s) => s.loadSessionTree);
  const checkoutBranch = useDesktopStore((s) => s.checkoutBranch);
  const forkSession = useDesktopStore((s) => s.forkSession);
  const compactSession = useDesktopStore((s) => s.compactSession);
  const jumpToChatItem = useDesktopStore((s) => s.jumpToChatItem);

  const [granularity, setGranularity] = useState<TreeGranularity>("grouped");
  const [filter, setFilter] = useState<NodeFilter>("all");
  const [search, setSearch] = useState("");
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [expandedGroups, setExpandedGroups] = useState<Record<string, boolean>>({});
  const [copiedKey, setCopiedKey] = useState<string | null>(null);

  useEffect(() => {
    void loadSessionTree(session.id);
  }, [session.id, loadSessionTree]);

  const tree = view.tree;
  const isIdle = session.status === "idle" || !session.loaded;

  // Map runId -> 1-based run number and (runId, stepIndex) -> StepSummary
  const { runIndexById, stepByKey } = useMemo(() => {
    const orderedRuns = [...(view.runs ?? [])].sort((a, b) =>
      a.createdAt.localeCompare(b.createdAt)
    );
    const rMap = new Map<string, number>();
    orderedRuns.forEach((r, idx) => rMap.set(r.id, idx + 1));

    const sMap = new Map<string, StepSummary>();
    for (const [runId, steps] of Object.entries(view.stepsByRun ?? {})) {
      for (const s of steps) {
        sMap.set(`${runId}:${s.stepIndex}`, s);
      }
    }
    return { runIndexById: rMap, stepByKey: sMap };
  }, [view.runs, view.stepsByRun]);

  // Assign deterministic DAG lanes: active path always on Lane 0, forks shift to 1..N
  const { rows, maxLane, branchCount } = useMemo(() => {
    if (!tree || tree.nodes.length === 0) {
      return { rows: [] as DisplayRow[], maxLane: 0, branchCount: 0 };
    }

    const childrenByParent = new Map<string, SessionTreeNode[]>();
    for (const n of tree.nodes) {
      const pk = n.parentItemId ?? "__root__";
      const list = childrenByParent.get(pk);
      if (list) list.push(n);
      else childrenByParent.set(pk, [n]);
    }

    let branches = 0;
    for (const children of childrenByParent.values()) {
      if (children.length > 1) branches += children.length - 1;
    }

    const laneByNodeId = new Map<string, number>();
    let nextOffLane = 1;
    for (const n of tree.nodes) {
      if (n.onActivePath) {
        laneByNodeId.set(n.itemId, 0);
      } else {
        const parentLane = n.parentItemId ? laneByNodeId.get(n.parentItemId) : undefined;
        const siblings = childrenByParent.get(n.parentItemId ?? "__root__") ?? [];
        const isFirstOffSibling =
          parentLane !== undefined &&
          parentLane > 0 &&
          siblings.filter((s) => !s.onActivePath)[0]?.itemId === n.itemId;
        if (isFirstOffSibling) {
          laneByNodeId.set(n.itemId, parentLane);
        } else {
          const assigned = Math.min(5, nextOffLane);
          nextOffLane += 1;
          laneByNodeId.set(n.itemId, assigned);
        }
      }
    }

    // Build rows according to granularity (grouped by Run+Step vs flat nodes)
    const rawRows: Array<{
      rowKey: string;
      primaryNode: SessionTreeNode;
      nodes: SessionTreeNode[];
      lane: number;
      parentNodeId: string | null;
      isGroupHeader: boolean;
      isGroupChild: boolean;
      groupKey?: string;
    }> = [];

    if (granularity === "items") {
      for (const n of tree.nodes) {
        rawRows.push({
          rowKey: n.itemId,
          primaryNode: n,
          nodes: [n],
          lane: laneByNodeId.get(n.itemId) ?? 0,
          parentNodeId: n.parentItemId ?? null,
          isGroupHeader: false,
          isGroupChild: false,
        });
      }
    } else {
      // Group consecutive nodes on the same lane & same (runId, stepIndex) unless branch point or user/compaction
      let i = 0;
      while (i < tree.nodes.length) {
        const start = tree.nodes[i];
        const startLane = laneByNodeId.get(start.itemId) ?? 0;
        const canGroup =
          Boolean(start.runId && start.stepIndex) &&
          start.nodeKind !== "user" &&
          start.nodeKind !== "compaction";

        if (!canGroup) {
          rawRows.push({
            rowKey: start.itemId,
            primaryNode: start,
            nodes: [start],
            lane: startLane,
            parentNodeId: start.parentItemId ?? null,
            isGroupHeader: false,
            isGroupChild: false,
          });
          i += 1;
          continue;
        }

        const groupNodes: SessionTreeNode[] = [start];
        let j = i + 1;
        while (j < tree.nodes.length) {
          const prev = tree.nodes[j - 1];
          const cur = tree.nodes[j];
          const prevChildren = childrenByParent.get(prev.itemId) ?? [];
          const curLane = laneByNodeId.get(cur.itemId) ?? 0;
          if (
            prevChildren.length === 1 &&
            cur.parentItemId === prev.itemId &&
            curLane === startLane &&
            cur.runId === start.runId &&
            cur.stepIndex === start.stepIndex &&
            cur.nodeKind !== "user" &&
            cur.nodeKind !== "compaction"
          ) {
            groupNodes.push(cur);
            j += 1;
          } else {
            break;
          }
        }

        const groupKey = `grp:${start.itemId}`;
        const lastNode = groupNodes[groupNodes.length - 1];
        const isMulti = groupNodes.length > 1;
        rawRows.push({
          rowKey: isMulti ? groupKey : start.itemId,
          primaryNode: lastNode, // Checkout/Fork targets the complete end boundary of the step!
          nodes: groupNodes,
          lane: startLane,
          parentNodeId: start.parentItemId ?? null,
          isGroupHeader: isMulti,
          isGroupChild: false,
          groupKey: isMulti ? groupKey : undefined,
        });

        if (isMulti && expandedGroups[groupKey]) {
          for (const child of groupNodes) {
            rawRows.push({
              rowKey: `child:${child.itemId}`,
              primaryNode: child,
              nodes: [child],
              lane: startLane,
              parentNodeId: child.parentItemId ?? null,
              isGroupHeader: false,
              isGroupChild: true,
              groupKey,
            });
          }
        }

        i = j;
      }
    }

    // Apply search & type filters
    const query = search.trim().toLowerCase();
    const filteredRaw = rawRows.filter((r) => {
      if (filter !== "all") {
        const kinds = r.nodes.map((n) => n.nodeKind);
        if (filter === "user" && !kinds.includes("user")) return false;
        if (filter === "assistant" && !kinds.includes("assistant")) return false;
        if (filter === "tool" && !kinds.includes("tool_result")) return false;
        if (filter === "compaction" && !kinds.includes("compaction")) return false;
        if (
          filter === "branch" &&
          !r.nodes.some((n) => (childrenByParent.get(n.itemId)?.length ?? 0) > 1)
        ) {
          return false;
        }
      }
      if (query) {
        const match = r.nodes.some(
          (n) =>
            n.itemId.toLowerCase().includes(query) ||
            n.nodeKind.toLowerCase().includes(query) ||
            previewText(n).toLowerCase().includes(query)
        );
        if (!match) return false;
      }
      return true;
    });

    // Build index map for SVG parent-to-child connections
    const rowIndexByNodeId = new Map<string, number>();
    filteredRaw.forEach((r, idx) => {
      if (!r.isGroupChild) {
        for (const n of r.nodes) {
          rowIndexByNodeId.set(n.itemId, idx);
        }
      } else {
        rowIndexByNodeId.set(r.primaryNode.itemId, idx);
      }
    });

    let highestLane = 0;
    const displayRows: DisplayRow[] = filteredRaw.map((r, idx) => {
      highestLane = Math.max(highestLane, r.lane);
      const parentIdx = r.parentNodeId ? rowIndexByNodeId.get(r.parentNodeId) ?? null : null;
      const parentLane =
        parentIdx !== null && parentIdx < idx ? filteredRaw[parentIdx].lane : null;
      const hasHead = r.nodes.some((n) => tree.headItemId === n.itemId);
      const isBranchPt = r.nodes.some((n) => (childrenByParent.get(n.itemId)?.length ?? 0) > 1);
      const runIdx = r.primaryNode.runId ? runIndexById.get(r.primaryNode.runId) : undefined;
      const stepSummary =
        r.primaryNode.runId && r.primaryNode.stepIndex
          ? stepByKey.get(`${r.primaryNode.runId}:${r.primaryNode.stepIndex}`) ?? null
          : null;

      return {
        rowKey: r.rowKey,
        primaryNode: r.primaryNode,
        nodes: r.nodes,
        lane: r.lane,
        parentRowIndex: parentIdx !== null && parentIdx < idx ? parentIdx : null,
        parentLane,
        onActivePath: r.primaryNode.onActivePath,
        isHead: hasHead && !r.isGroupChild,
        isBranchPoint: isBranchPt && !r.isGroupChild,
        isGroupHeader: r.isGroupHeader,
        isGroupChild: r.isGroupChild,
        groupKey: r.groupKey,
        stepSummary,
        runLabel:
          runIdx && r.primaryNode.stepIndex
            ? `R${runIdx}·S${r.primaryNode.stepIndex}`
            : runIdx
            ? `R${runIdx}`
            : undefined,
      };
    });

    return { rows: displayRows, maxLane: highestLane, branchCount: branches };
  }, [tree, granularity, filter, search, expandedGroups, runIndexById, stepByKey]);

  const selectedNode = useMemo(() => {
    if (!tree) return null;
    if (selectedId) {
      return tree.nodes.find((n) => n.itemId === selectedId) ?? null;
    }
    if (tree.headItemId) {
      return (
        tree.nodes.find((n) => n.itemId === tree.headItemId) ??
        tree.nodes[tree.nodes.length - 1] ??
        null
      );
    }
    return tree.nodes[tree.nodes.length - 1] ?? null;
  }, [tree, selectedId]);

  const selectedContextNode = useMemo(
    () => (selectedNode ? lookupNodeTokens(view.context, selectedNode.itemId) : null),
    [view.context, selectedNode]
  );

  const handleCopy = async (key: string, text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      setCopiedKey(key);
      window.setTimeout(() => setCopiedKey(null), 1500);
    } catch {
      // Ignore clipboard failure
    }
  };

  const graphWidth = Math.max(28, (maxLane + 1) * LANE_WIDTH + 14);
  const svgTotalHeight = Math.max(ROW_HEIGHT, rows.length * ROW_HEIGHT);
  const selectedItems = selectedNode?.items ?? [];

  return (
    <div className="flex flex-1 flex-col overflow-hidden bg-[var(--bg-canvas)]">
      {/* Top Workbench Toolbar */}
      <div className="flex flex-wrap items-center justify-between gap-2.5 border-b border-[var(--border-subtle)] bg-[var(--bg-surface)] px-4 py-2.5 sm:px-6">
        <div className="flex flex-wrap items-center gap-3">
          <div className="flex items-center gap-2 text-xs font-semibold text-[var(--text-primary)]">
            <GitBranch className="h-4 w-4 text-[var(--accent)]" />
            <span>对话树 (DAG)</span>
          </div>
          <div className="flex items-center gap-2 font-mono text-[11px] text-[var(--text-muted)] tabular-nums">
            <span>{tree ? `${tree.nodes.length} 节点` : "加载中..."}</span>
            <span>·</span>
            <span>{branchCount} 分叉</span>
            {tree?.headItemId ? (
              <>
                <span>·</span>
                <span className="text-[var(--success-text)]">HEAD {tree.headItemId}</span>
              </>
            ) : null}
          </div>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          {/* Granularity Toggle */}
          <div className="flex items-center rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)] p-0.5 text-[11px]">
            <button
              type="button"
              onClick={() => setGranularity("grouped")}
              className={`rounded-md px-2 py-0.5 font-medium transition ${
                granularity === "grouped"
                  ? "bg-[var(--accent)] text-[var(--accent-fg)]"
                  : "text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
              }`}
            >
              按步折叠
            </button>
            <button
              type="button"
              onClick={() => setGranularity("items")}
              className={`rounded-md px-2 py-0.5 font-medium transition ${
                granularity === "items"
                  ? "bg-[var(--accent)] text-[var(--accent-fg)]"
                  : "text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
              }`}
            >
              全部节点
            </button>
          </div>

          {/* Search */}
          <div className="relative">
            <Search className="pointer-events-none absolute top-1/2 left-2.5 h-3.5 w-3.5 -translate-y-1/2 text-[var(--text-muted)]" />
            <input
              type="text"
              value={search}
              onChange={(e) => setSearch(e.target.value)}
              placeholder="搜索节点 / 工具 / ID..."
              className="w-44 rounded-lg border border-[var(--border-default)] bg-[var(--bg-input)] py-1 pr-2.5 pl-8 text-xs text-[var(--text-primary)] placeholder-[var(--text-muted)] focus:border-[var(--accent)] focus:outline-none sm:w-52"
            />
          </div>

          <button
            type="button"
            disabled={!isIdle}
            onClick={() => void checkoutBranch(session.id, null)}
            title="切换到空根上下文（仅空闲可用）"
            className="rounded-lg border border-[var(--border-default)] bg-[var(--bg-surface-subtle)] px-2.5 py-1 text-xs font-medium text-[var(--text-secondary)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)] disabled:opacity-40"
          >
            Checkout Root
          </button>
          <button
            type="button"
            onClick={() => void loadSessionTree(session.id)}
            title="刷新对话树"
            className="rounded-lg border border-[var(--border-subtle)] p-1.5 text-[var(--text-muted)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
          >
            <RefreshCw className="h-3.5 w-3.5" />
          </button>
        </div>
      </div>

      {/* Filter Pills Bar */}
      <div className="flex flex-wrap items-center gap-1.5 border-b border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)]/50 px-4 py-1.5 text-[11px] sm:px-6">
        {(
          [
            ["all", "全部"],
            ["user", "用户"],
            ["assistant", "助手"],
            ["tool", "工具结果"],
            ["compaction", "压缩"],
            ["branch", "分叉点"],
          ] as const
        ).map(([key, label]) => (
          <button
            key={key}
            type="button"
            onClick={() => setFilter(key)}
            className={`rounded-md px-2 py-0.5 font-medium transition ${
              filter === key
                ? "bg-[var(--bg-surface)] text-[var(--text-primary)] shadow-xs"
                : "text-[var(--text-muted)] hover:text-[var(--text-primary)]"
            }`}
          >
            {label}
          </button>
        ))}
      </div>

      {/* Main Split Workbench: Left SVG DAG + Right Node Detail Inspector */}
      <div className="grid min-h-0 flex-1 grid-cols-1 lg:grid-cols-12">
        {/* Left: SVG Git-Graph DAG List */}
        <div className="min-h-0 overflow-y-auto border-b border-[var(--border-subtle)] lg:col-span-7 lg:border-r lg:border-b-0">
          {!tree || rows.length === 0 ? (
            <div className="flex h-full min-h-[260px] flex-col items-center justify-center px-6 text-center text-xs text-[var(--text-muted)]">
              <GitBranch className="mb-2 h-6 w-6 opacity-40" />
              <p>{tree ? "没有匹配当前筛选条件的对话树节点" : "正在加载对话树..."}</p>
            </div>
          ) : (
            <div className="relative flex px-3 py-2 sm:px-5">
              {/* SVG Rail Layer */}
              <svg
                width={graphWidth}
                height={svgTotalHeight}
                className="pointer-events-none shrink-0"
              >
                {/* Parent-Child Bezier & Straight Connections */}
                {rows.map((row, idx) => {
                  if (row.parentRowIndex === null || row.parentLane === null) return null;
                  const x1 = 12 + row.parentLane * LANE_WIDTH;
                  const y1 = row.parentRowIndex * ROW_HEIGHT + ROW_HEIGHT / 2;
                  const x2 = 12 + row.lane * LANE_WIDTH;
                  const y2 = idx * ROW_HEIGHT + ROW_HEIGHT / 2;
                  const color = laneColor(row.lane, row.onActivePath);
                  const d =
                    x1 === x2
                      ? `M ${x1} ${y1} L ${x2} ${y2}`
                      : `M ${x1} ${y1} C ${x1} ${y1 + ROW_HEIGHT * 0.55}, ${x2} ${
                          y2 - ROW_HEIGHT * 0.55
                        }, ${x2} ${y2}`;
                  return (
                    <path
                      key={`edge-${row.rowKey}`}
                      d={d}
                      fill="none"
                      stroke={color}
                      strokeWidth={row.onActivePath ? 2.2 : 1.5}
                      strokeOpacity={row.onActivePath ? 0.9 : 0.45}
                    />
                  );
                })}

                {/* Node Dots */}
                {rows.map((row, idx) => {
                  const cx = 12 + row.lane * LANE_WIDTH;
                  const cy = idx * ROW_HEIGHT + ROW_HEIGHT / 2;
                  const color = row.isHead
                    ? "var(--success-solid)"
                    : row.primaryNode.nodeKind === "compaction"
                    ? CATEGORY_COLORS.toolDefs
                    : laneColor(row.lane, row.onActivePath);
                  const r = row.isHead ? 5.5 : row.isGroupChild ? 3 : 4.5;
                  return (
                    <g key={`dot-${row.rowKey}`}>
                      {row.isHead ? (
                        <circle cx={cx} cy={cy} r={8.5} fill={color} fillOpacity={0.2} />
                      ) : null}
                      <circle
                        cx={cx}
                        cy={cy}
                        r={r}
                        fill={row.isGroupChild ? "var(--bg-surface)" : color}
                        stroke={color}
                        strokeWidth={2}
                      />
                    </g>
                  );
                })}
              </svg>

              {/* Interactive Row Cards aligned 1:1 with ROW_HEIGHT */}
              <div className="min-w-0 flex-1">
                {rows.map((row) => {
                  const isSelected = selectedNode?.itemId === row.primaryNode.itemId;
                  const meta = nodeKindMeta(row.primaryNode.nodeKind);
                  const toolResultsInGroup = row.nodes.filter(
                    (n) => n.nodeKind === "tool_result"
                  ).length;
                  const isExpanded = row.groupKey ? Boolean(expandedGroups[row.groupKey]) : false;
                  const ctxNode = lookupNodeTokens(view.context, row.primaryNode.itemId);

                  return (
                    <div
                      key={row.rowKey}
                      style={{ height: ROW_HEIGHT }}
                      className="flex items-center py-0.5"
                    >
                      <div
                        role="button"
                        tabIndex={0}
                        onClick={() => setSelectedId(row.primaryNode.itemId)}
                        onKeyDown={(e) => {
                          if (e.key === "Enter" || e.key === " ") {
                            e.preventDefault();
                            setSelectedId(row.primaryNode.itemId);
                          }
                        }}
                        style={
                          isSelected
                            ? {
                                borderColor: "var(--accent-border)",
                                backgroundColor: "var(--accent-soft)",
                              }
                            : undefined
                        }
                        className={`flex h-full w-full cursor-pointer items-center gap-2 rounded-xl border px-2.5 text-left transition ${
                          row.isGroupChild ? "ml-3 opacity-90" : ""
                        } ${
                          isSelected
                            ? "text-[var(--text-primary)]"
                            : row.onActivePath
                            ? "border-[var(--border-subtle)] bg-[var(--bg-surface)] text-[var(--text-primary)] hover:border-[var(--border-default)]"
                            : "border-transparent bg-transparent text-[var(--text-muted)] hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-secondary)]"
                        }`}
                      >
                        {row.isGroupHeader && row.groupKey ? (
                          <button
                            type="button"
                            onClick={(e) => {
                              e.stopPropagation();
                              setExpandedGroups((prev) => ({
                                ...prev,
                                [row.groupKey!]: !prev[row.groupKey!],
                              }));
                            }}
                            className="rounded p-0.5 text-[var(--text-muted)] hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
                            title={isExpanded ? "收起步内节点" : "展开步内节点"}
                          >
                            {isExpanded ? (
                              <ChevronDown className="h-3.5 w-3.5" />
                            ) : (
                              <ChevronRight className="h-3.5 w-3.5" />
                            )}
                          </button>
                        ) : null}

                        <div className="min-w-0 flex-1">
                          <div className="flex items-center gap-1.5">
                            {row.runLabel ? (
                              <span className="shrink-0 rounded bg-[var(--bg-surface-subtle)] px-1 py-0.2 font-mono text-[9.5px] font-semibold text-[var(--text-secondary)]">
                                {row.runLabel}
                              </span>
                            ) : null}
                            <span
                              className="shrink-0 rounded px-1 font-mono text-[9.5px] font-semibold"
                              style={{
                                backgroundColor: `${meta.color}1f`,
                                color: meta.color,
                              }}
                            >
                              {row.isGroupHeader ? `${row.nodes.length} nodes` : meta.label}
                            </span>
                            {toolResultsInGroup > 0 && row.isGroupHeader ? (
                              <span className="inline-flex shrink-0 items-center gap-0.5 rounded bg-[var(--bg-surface-subtle)] px-1 font-mono text-[9.5px] text-[var(--text-secondary)]">
                                <Wrench className="h-2.5 w-2.5" />
                                {toolResultsInGroup}
                              </span>
                            ) : null}
                            {ctxNode && ctxNode.status !== "full" ? (
                              <span className="shrink-0 rounded bg-[var(--bg-surface-subtle)] px-1 font-mono text-[9.5px] text-[var(--text-muted)]">
                                {ctxNode.status}
                              </span>
                            ) : null}
                            {row.isHead ? (
                              <span
                                className="shrink-0 rounded px-1 font-mono text-[9.5px] font-bold"
                                style={{
                                  backgroundColor: "var(--success-bg)",
                                  color: "var(--success-text)",
                                }}
                              >
                                HEAD
                              </span>
                            ) : null}
                            {row.isBranchPoint ? (
                              <span className="shrink-0 rounded bg-[var(--accent-soft)] px-1 font-mono text-[9.5px] font-medium text-[var(--accent-text)]">
                                branch
                              </span>
                            ) : null}
                            <span className="ml-auto shrink-0 font-mono text-[10px] text-[var(--text-muted)] tabular-nums">
                              {ctxNode && !row.isGroupHeader
                                ? `${formatCompactTokens(ctxNode.tokens)} tok`
                                : row.stepSummary?.usage.totalTokens
                                ? formatCompactTokens(row.stepSummary.usage.totalTokens)
                                : formatClockTime(row.primaryNode.createdAt)}
                            </span>
                          </div>
                          <div className="mt-0.5 truncate text-[11.5px] opacity-85">
                            {previewText(row.primaryNode)}
                          </div>
                        </div>
                      </div>
                    </div>
                  );
                })}
              </div>
            </div>
          )}
        </div>

        {/* Right: Selected Node Detail Inspector & Actions */}
        <div className="flex min-h-0 flex-col bg-[var(--bg-surface)] lg:col-span-5">
          {!selectedNode ? (
            <div className="flex flex-1 items-center justify-center p-6 text-xs text-[var(--text-muted)]">
              在左侧选择任意节点查看完整内容并执行分支操作
            </div>
          ) : (
            <>
              {/* Detail Header */}
              <div className="border-b border-[var(--border-subtle)] px-4 py-3">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex items-center gap-2">
                    <span className="font-mono text-xs font-semibold text-[var(--text-primary)]">
                      {selectedNode.itemId}
                    </span>
                    <span
                      className="rounded px-1.5 py-0.5 font-mono text-[10px] font-semibold"
                      style={{
                        backgroundColor: `${nodeKindMeta(selectedNode.nodeKind).color}1f`,
                        color: nodeKindMeta(selectedNode.nodeKind).color,
                      }}
                    >
                      {selectedNode.nodeKind}
                    </span>
                    {tree?.headItemId === selectedNode.itemId ? (
                      <span
                        className="rounded px-1.5 py-0.5 font-mono text-[10px] font-bold"
                        style={{
                          backgroundColor: "var(--success-bg)",
                          color: "var(--success-text)",
                        }}
                      >
                        HEAD
                      </span>
                    ) : null}
                  </div>
                  <span className="font-mono text-[10.5px] text-[var(--text-muted)]">
                    {formatClockTime(selectedNode.createdAt)}
                  </span>
                </div>

                {/* Metadata Chips */}
                <div className="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1 font-mono text-[10.5px] text-[var(--text-secondary)]">
                  <span>
                    路径:{" "}
                    <strong
                      style={{
                        color: selectedNode.onActivePath
                          ? "var(--success-text)"
                          : "var(--text-muted)",
                      }}
                    >
                      {selectedNode.onActivePath ? "active" : "inactive branch"}
                    </strong>
                  </span>
                  {selectedNode.runId ? <span>run: {selectedNode.runId}</span> : null}
                  {selectedNode.stepIndex ? <span>step #{selectedNode.stepIndex}</span> : null}
                  {selectedContextNode ? (
                    <span>
                      {formatCompactTokens(selectedContextNode.tokens)} tok ·{" "}
                      {selectedContextNode.status}
                    </span>
                  ) : null}
                </div>
              </div>

              {/* Detail Content Body (Schema v4 `node.items` array) */}
              <div className="min-h-0 flex-1 space-y-3 overflow-y-auto p-4 text-xs">
                {selectedItems.length > 0 ? (
                  selectedItems.map((item, idx) =>
                    item.type === "tool_call" ? (
                      <div key={`${item.id}-${idx}`} className="space-y-2.5">
                        <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl bg-[var(--bg-surface-subtle)] px-3 py-2">
                          <div className="flex items-center gap-2 font-mono font-semibold text-[var(--text-primary)]">
                            <Wrench className="h-3.5 w-3.5 text-[var(--accent)]" />
                            <span>{item.toolName}</span>
                          </div>
                          <span
                            className="rounded px-1.5 py-0.5 font-mono text-[10px] font-semibold"
                            style={{
                              backgroundColor: item.isError
                                ? "var(--danger-bg)"
                                : "var(--success-bg)",
                              color: item.isError
                                ? "var(--danger-text)"
                                : "var(--success-text)",
                            }}
                          >
                            {item.status}
                          </span>
                        </div>

                        <div>
                          <div className="mb-1 flex items-center justify-between text-[11px] font-medium text-[var(--text-secondary)]">
                            <span>Arguments</span>
                            <button
                              type="button"
                              onClick={() =>
                                void handleCopy(
                                  `args-${idx}`,
                                  JSON.stringify(item.arguments ?? {}, null, 2)
                                )
                              }
                              className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[10px] hover:bg-[var(--bg-surface-hover)]"
                            >
                              {copiedKey === `args-${idx}` ? (
                                <Check className="h-3 w-3 text-[var(--success-text)]" />
                              ) : (
                                <Copy className="h-3 w-3" />
                              )}
                              复制
                            </button>
                          </div>
                          <pre className="max-h-48 overflow-auto rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-code)] p-3 font-mono text-[11px] leading-relaxed text-[var(--text-secondary)]">
                            {JSON.stringify(item.arguments ?? {}, null, 2)}
                          </pre>
                        </div>

                        {item.output && item.output.length > 0 ? (
                          <div>
                            <div className="mb-1 flex items-center justify-between text-[11px] font-medium text-[var(--text-secondary)]">
                              <span>Output</span>
                              <button
                                type="button"
                                onClick={() =>
                                  void handleCopy(`out-${idx}`, extractContentText(item.output))
                                }
                                className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[10px] hover:bg-[var(--bg-surface-hover)]"
                              >
                                {copiedKey === `out-${idx}` ? (
                                  <Check className="h-3 w-3 text-[var(--success-text)]" />
                                ) : (
                                  <Copy className="h-3 w-3" />
                                )}
                                复制
                              </button>
                            </div>
                            <pre className="max-h-72 overflow-auto whitespace-pre-wrap break-words rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-code)] p-3 font-mono text-[11px] leading-relaxed text-[var(--text-secondary)]">
                              {extractContentText(item.output)}
                            </pre>
                          </div>
                        ) : null}
                      </div>
                    ) : (
                      <div key={`${item.id}-${idx}`}>
                        <div className="mb-1 flex items-center justify-between text-[11px] font-medium text-[var(--text-secondary)]">
                          <span>{item.type}</span>
                          <button
                            type="button"
                            onClick={() => {
                              const body =
                                item.type === "user_message" || item.type === "assistant_message"
                                  ? extractContentText(item.content)
                                  : item.type === "reasoning"
                                  ? item.text ?? item.summary ?? ""
                                  : item.type === "compaction"
                                  ? item.summary
                                  : JSON.stringify(item, null, 2);
                              void handleCopy(`body-${idx}`, body);
                            }}
                            className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[10px] hover:bg-[var(--bg-surface-hover)]"
                          >
                            {copiedKey === `body-${idx}` ? (
                              <Check className="h-3 w-3 text-[var(--success-text)]" />
                            ) : (
                              <Copy className="h-3 w-3" />
                            )}
                            复制
                          </button>
                        </div>
                        <pre className="max-h-[420px] overflow-auto whitespace-pre-wrap break-words rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-code)] p-3 font-mono text-[11.5px] leading-relaxed text-[var(--text-primary)]">
                          {item.type === "user_message" || item.type === "assistant_message"
                            ? extractContentText(item.content)
                            : item.type === "reasoning"
                            ? item.text ?? item.summary ?? "[redacted]"
                            : item.type === "compaction"
                            ? `Summary (retained from ${item.retainedFromItemId}):\n\n${item.summary}`
                            : JSON.stringify(item, null, 2)}
                        </pre>
                      </div>
                    )
                  )
                ) : selectedNode.preview ? (
                  <pre className="overflow-auto whitespace-pre-wrap break-words rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-code)] p-3 font-mono text-[11.5px] leading-relaxed text-[var(--text-primary)]">
                    {selectedNode.preview}
                  </pre>
                ) : (
                  <div className="text-[var(--text-muted)]">正在加载节点完整内容...</div>
                )}
              </div>

              {/* Action Footer */}
              <div className="border-t border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)]/50 p-3.5">
                <div className="grid grid-cols-2 gap-2">
                  <button
                    type="button"
                    disabled={!isIdle || tree?.headItemId === selectedNode.itemId}
                    onClick={() => void checkoutBranch(session.id, selectedNode.itemId)}
                    className="inline-flex items-center justify-center gap-1.5 rounded-xl bg-[var(--accent)] px-3 py-2 text-xs font-medium text-[var(--accent-fg)] transition hover:bg-[var(--accent-hover)] disabled:opacity-40"
                  >
                    <Check className="h-3.5 w-3.5" />
                    Checkout 此处
                  </button>
                  <button
                    type="button"
                    onClick={() => void forkSession(session.id, selectedNode.itemId)}
                    className="inline-flex items-center justify-center gap-1.5 rounded-xl border border-[var(--border-default)] bg-[var(--bg-surface)] px-3 py-2 text-xs font-medium text-[var(--text-primary)] transition hover:bg-[var(--bg-surface-hover)]"
                  >
                    <GitFork className="h-3.5 w-3.5" />
                    Fork 新会话
                  </button>
                  <button
                    type="button"
                    disabled={!isIdle || !selectedNode.onActivePath}
                    onClick={() =>
                      void compactSession(session.id, undefined, selectedNode.itemId)
                    }
                    title="压缩此节点之前的历史，从此节点开始完整保留"
                    className="inline-flex items-center justify-center gap-1.5 rounded-xl border border-[var(--border-default)] bg-[var(--bg-surface)] px-3 py-2 text-xs font-medium text-[var(--text-secondary)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)] disabled:opacity-40"
                  >
                    <Layers className="h-3.5 w-3.5 text-[var(--accent)]" />
                    压缩此前历史
                  </button>
                  <button
                    type="button"
                    disabled={!selectedNode.onActivePath}
                    onClick={() => jumpToChatItem(selectedNode.itemId)}
                    className="inline-flex items-center justify-center gap-1.5 rounded-xl border border-[var(--border-default)] bg-[var(--bg-surface)] px-3 py-2 text-xs font-medium text-[var(--text-secondary)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)] disabled:opacity-40"
                  >
                    <ExternalLink className="h-3.5 w-3.5" />
                    定位到对话
                  </button>
                </div>
              </div>
            </>
          )}
        </div>
      </div>
    </div>
  );
}
