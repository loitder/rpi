import {
  ChevronDown,
  ChevronRight,
  FileCode2,
  GitBranch,
  Layers,
  RefreshCw,
  Search,
  Wrench,
} from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import {
  BLOCK_COLORS,
  CHIP_PALETTE,
  formatClockTime,
  formatCompactTokens,
  formatDurationMs,
  formatPct,
  lookupNodeContext,
} from "../../analytics/contextMetrics";
import type {
  Session,
  SessionTreeNode,
  StepSummary,
  TreeNodeKind,
} from "../../protocol/types";
import { useDesktopStore, type SessionViewState } from "../../store";
import { TreeNodeInspector, type ContextScopeState } from "./TreeNodeInspector";

interface TreeWorkbenchProps {
  session: Session;
  view: SessionViewState;
}

type TreeGranularity = "grouped" | "items";
type NodeFilter =
  | "all"
  | "in_context"
  | "user"
  | "assistant"
  | "tool"
  | "compaction"
  | "branch"
  | "governed";

interface DisplayRow {
  rowKey: string;
  /** Checkout / Fork / selection anchor (last node of a grouped step so tool boundary is complete). */
  primaryNode: SessionTreeNode;
  /** Summary display node (first Assistant node of a grouped step, never the last bash stdout). */
  displayNode: SessionTreeNode;
  nodes: SessionTreeNode[];
  lane: number;
  parentRowIndex: number | null;
  parentLane: number | null;
  onActivePath: boolean;
  scope: ContextScopeState;
  isHead: boolean;
  isBranchPoint: boolean;
  isGroupHeader: boolean;
  isGroupChild: boolean;
  groupKey?: string;
  stepSummary?: StepSummary | null;
  runLabel?: string;
}

const LANE_WIDTH = 18;
const ROW_HEIGHT = 50;

function laneColor(lane: number, scope: ContextScopeState): string {
  if (lane === 0 && scope === "in_context") return "var(--accent)";
  if (lane === 0 && scope === "compacted") return "var(--text-muted)";
  return CHIP_PALETTE[lane % CHIP_PALETTE.length];
}

function nodeKindMeta(kind: TreeNodeKind): { label: string; color: string } {
  switch (kind) {
    case "user":
      return { label: "user", color: BLOCK_COLORS.userMessages };
    case "assistant":
      return { label: "assistant", color: BLOCK_COLORS.assistantText };
    case "tool_result":
      return { label: "tool", color: BLOCK_COLORS.toolResults };
    case "compaction":
      return { label: "compact", color: BLOCK_COLORS.compactionSummary };
    default:
      return { label: kind, color: BLOCK_COLORS.runtime };
  }
}

function previewText(node: SessionTreeNode): string {
  if (node.preview && node.preview.trim().length > 0) {
    return node.preview.trim();
  }
  return `${node.kind} (${node.id})`;
}

export function TreeWorkbench({ session, view }: TreeWorkbenchProps) {
  const loadSessionTree = useDesktopStore((s) => s.loadSessionTree);
  const fetchSessionNode = useDesktopStore((s) => s.fetchSessionNode);
  const refreshSessionContext = useDesktopStore((s) => s.refreshSessionContext);
  const checkoutBranch = useDesktopStore((s) => s.checkoutBranch);
  const focusedTreeItemId = useDesktopStore((s) => s.focusedTreeItemId);

  const [granularity, setGranularity] = useState<TreeGranularity>("grouped");
  const [filter, setFilter] = useState<NodeFilter>("all");
  const [search, setSearch] = useState("");
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [loadingNodeId, setLoadingNodeId] = useState<string | null>(null);
  const [expandedGroups, setExpandedGroups] = useState<Record<string, boolean>>({});

  useEffect(() => {
    void loadSessionTree(session.id);
    void refreshSessionContext(session.id);
  }, [session.id, loadSessionTree, refreshSessionContext]);

  // Honor cross-view jump from Inspector -> Tree
  useEffect(() => {
    if (focusedTreeItemId) {
      setSelectedId(focusedTreeItemId);
    }
  }, [focusedTreeItemId]);

  const tree = view.tree;
  const isIdle = session.status === "idle" || !session.loaded;

  // Map runId -> 1-based run number and (runId, stepIndex) -> { StepSummary, globalStepIndex }
  const { runIndexById, stepByKey, globalStepByKey } = useMemo(() => {
    const orderedRuns = [...(view.runs ?? [])].sort((a, b) =>
      a.createdAt.localeCompare(b.createdAt)
    );
    const rMap = new Map<string, number>();
    const sMap = new Map<string, StepSummary>();
    const gMap = new Map<string, number>();
    let gIdx = 0;

    orderedRuns.forEach((r, idx) => {
      rMap.set(r.id, idx + 1);
      const rSteps = [...(view.stepsByRun?.[r.id] ?? [])].sort((a, b) => a.stepIndex - b.stepIndex);
      for (const s of rSteps) {
        gIdx += 1;
        const k = `${r.id}:${s.stepIndex}`;
        sMap.set(k, s);
        gMap.set(k, gIdx);
      }
    });

    return { runIndexById: rMap, stepByKey: sMap, globalStepByKey: gMap };
  }, [view.runs, view.stepsByRun]);

  // Determine Context Scope for every tree node using authoritative SessionContextView
  const scopeByNodeId = useMemo(() => {
    const map = new Map<string, ContextScopeState>();
    if (!tree) return map;

    const ctxStatus = new Map<string, string>();
    for (const cn of view.context?.nodes ?? []) {
      ctxStatus.set(cn.itemId, cn.status);
    }

    for (const n of tree.nodes) {
      if (!n.onActivePath) {
        map.set(n.id, "inactive");
      } else if (ctxStatus.get(n.id) === "compacted") {
        map.set(n.id, "compacted");
      } else {
        map.set(n.id, "in_context");
      }
    }
    return map;
  }, [tree, view.context]);

  // Summary counters
  const summaryCounts = useMemo(() => {
    let inContext = 0;
    let compacted = 0;
    for (const s of scopeByNodeId.values()) {
      if (s === "in_context") inContext += 1;
      else if (s === "compacted") compacted += 1;
    }
    return { inContext, compacted };
  }, [scopeByNodeId]);

  // Assign deterministic DAG lanes: active path on Lane 0, forks shift to 1..N
  const { rows, maxLane, branchCount } = useMemo(() => {
    if (!tree || tree.nodes.length === 0) {
      return { rows: [] as DisplayRow[], maxLane: 0, branchCount: 0 };
    }

    const childrenByParent = new Map<string, SessionTreeNode[]>();
    for (const n of tree.nodes) {
      const pk = n.parentId ?? "__root__";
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
        laneByNodeId.set(n.id, 0);
      } else {
        const parentLane = n.parentId ? laneByNodeId.get(n.parentId) : undefined;
        const siblings = childrenByParent.get(n.parentId ?? "__root__") ?? [];
        const isFirstOffSibling =
          parentLane !== undefined &&
          parentLane > 0 &&
          siblings.filter((s) => !s.onActivePath)[0]?.id === n.id;
        if (isFirstOffSibling) {
          laneByNodeId.set(n.id, parentLane);
        } else {
          const assigned = Math.min(5, nextOffLane);
          nextOffLane += 1;
          laneByNodeId.set(n.id, assigned);
        }
      }
    }

    const rawRows: Array<{
      rowKey: string;
      primaryNode: SessionTreeNode;
      displayNode: SessionTreeNode;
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
          rowKey: n.id,
          primaryNode: n,
          displayNode: n,
          nodes: [n],
          lane: laneByNodeId.get(n.id) ?? 0,
          parentNodeId: n.parentId ?? null,
          isGroupHeader: false,
          isGroupChild: false,
        });
      }
    } else {
      let i = 0;
      while (i < tree.nodes.length) {
        const start = tree.nodes[i];
        const startLane = laneByNodeId.get(start.id) ?? 0;
        const canGroup =
          Boolean(start.runId && start.stepIndex) &&
          start.kind !== "user" &&
          start.kind !== "compaction";

        if (!canGroup) {
          rawRows.push({
            rowKey: start.id,
            primaryNode: start,
            displayNode: start,
            nodes: [start],
            lane: startLane,
            parentNodeId: start.parentId ?? null,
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
          const prevChildren = childrenByParent.get(prev.id) ?? [];
          const curLane = laneByNodeId.get(cur.id) ?? 0;
          if (
            prevChildren.length === 1 &&
            cur.parentId === prev.id &&
            curLane === startLane &&
            cur.runId === start.runId &&
            cur.stepIndex === start.stepIndex &&
            cur.kind !== "user" &&
            cur.kind !== "compaction"
          ) {
            groupNodes.push(cur);
            j += 1;
          } else {
            break;
          }
        }

        const groupKey = `grp:${start.id}`;
        const lastNode = groupNodes[groupNodes.length - 1];
        const displayNode = groupNodes.find((n) => n.kind === "assistant") ?? start;
        const isMulti = groupNodes.length > 1;
        rawRows.push({
          rowKey: isMulti ? groupKey : start.id,
          primaryNode: lastNode,
          displayNode,
          nodes: groupNodes,
          lane: startLane,
          parentNodeId: start.parentId ?? null,
          isGroupHeader: isMulti,
          isGroupChild: false,
          groupKey: isMulti ? groupKey : undefined,
        });

        if (isMulti && expandedGroups[groupKey]) {
          for (const child of groupNodes) {
            rawRows.push({
              rowKey: `child:${child.id}`,
              primaryNode: child,
              displayNode: child,
              nodes: [child],
              lane: startLane,
              parentNodeId: child.parentId ?? null,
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
        const kinds = r.nodes.map((n) => n.kind);
        if (filter === "in_context" && scopeByNodeId.get(r.primaryNode.id) !== "in_context") {
          return false;
        }
        if (filter === "user" && !kinds.includes("user")) return false;
        if (filter === "assistant" && !kinds.includes("assistant")) return false;
        if (filter === "tool" && !kinds.includes("tool_result")) return false;
        if (filter === "compaction" && !kinds.includes("compaction")) return false;
        if (
          filter === "branch" &&
          !r.nodes.some((n) => (childrenByParent.get(n.id)?.length ?? 0) > 1)
        ) {
          return false;
        }
        if (
          filter === "governed" &&
          !r.nodes.some((n) => {
            const cn = lookupNodeContext(view.context, n.id);
            return cn && (cn.status === "pruned" || cn.status === "truncated");
          })
        ) {
          return false;
        }
      }
      if (query) {
        const match = r.nodes.some(
          (n) =>
            n.id.toLowerCase().includes(query) ||
            n.kind.toLowerCase().includes(query) ||
            previewText(n).toLowerCase().includes(query)
        );
        if (!match) return false;
      }
      return true;
    });

    const rowIndexByNodeId = new Map<string, number>();
    filteredRaw.forEach((r, idx) => {
      if (!r.isGroupChild) {
        for (const n of r.nodes) {
          rowIndexByNodeId.set(n.id, idx);
        }
      } else {
        rowIndexByNodeId.set(r.primaryNode.id, idx);
      }
    });

    let highestLane = 0;
    const displayRows: DisplayRow[] = filteredRaw.map((r, idx) => {
      highestLane = Math.max(highestLane, r.lane);
      const parentIdx = r.parentNodeId ? rowIndexByNodeId.get(r.parentNodeId) ?? null : null;
      const parentLane =
        parentIdx !== null && parentIdx < idx ? filteredRaw[parentIdx].lane : null;
      const hasHead = r.nodes.some((n) => tree.headId === n.id);
      const isBranchPt = r.nodes.some((n) => (childrenByParent.get(n.id)?.length ?? 0) > 1);
      const runIdx = r.primaryNode.runId ? runIndexById.get(r.primaryNode.runId) : undefined;
      const stepSummary =
        r.primaryNode.runId && r.primaryNode.stepIndex
          ? stepByKey.get(`${r.primaryNode.runId}:${r.primaryNode.stepIndex}`) ?? null
          : null;
      const scope =
        scopeByNodeId.get(r.primaryNode.id) ?? (r.primaryNode.onActivePath ? "in_context" : "inactive");

      return {
        rowKey: r.rowKey,
        primaryNode: r.primaryNode,
        displayNode: r.displayNode,
        nodes: r.nodes,
        lane: r.lane,
        parentRowIndex: parentIdx !== null && parentIdx < idx ? parentIdx : null,
        parentLane,
        onActivePath: r.primaryNode.onActivePath,
        scope,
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
  }, [tree, granularity, filter, search, expandedGroups, runIndexById, stepByKey, scopeByNodeId, view.context]);

  const selectedNode = useMemo(() => {
    if (!tree) return null;
    if (selectedId) {
      return tree.nodes.find((n) => n.id === selectedId) ?? null;
    }
    if (tree.headId) {
      return (
        tree.nodes.find((n) => n.id === tree.headId) ??
        tree.nodes[tree.nodes.length - 1] ??
        null
      );
    }
    return tree.nodes[tree.nodes.length - 1] ?? null;
  }, [tree, selectedId]);

  const selectedFullNode = selectedNode ? view.nodeCache[selectedNode.id] ?? null : null;

  useEffect(() => {
    if (!selectedNode || view.nodeCache[selectedNode.id]) return;
    let cancelled = false;
    setLoadingNodeId(selectedNode.id);
    void fetchSessionNode(session.id, selectedNode.id).finally(() => {
      if (!cancelled) {
        setLoadingNodeId((cur) => (cur === selectedNode.id ? null : cur));
      }
    });
    return () => {
      cancelled = true;
    };
  }, [session.id, selectedNode, view.nodeCache, fetchSessionNode]);

  const selectedContextNode = useMemo(
    () => (selectedNode ? lookupNodeContext(view.context, selectedNode.id) : null),
    [view.context, selectedNode]
  );

  const selectedStepInfo = useMemo(() => {
    if (!selectedNode?.runId || !selectedNode.stepIndex) {
      return { stepSummary: null, globalStepIndex: null, runIndex: null };
    }
    const key = `${selectedNode.runId}:${selectedNode.stepIndex}`;
    return {
      stepSummary: stepByKey.get(key) ?? null,
      globalStepIndex: globalStepByKey.get(key) ?? null,
      runIndex: runIndexById.get(selectedNode.runId) ?? null,
    };
  }, [selectedNode, stepByKey, globalStepByKey, runIndexById]);

  const graphWidth = Math.max(30, (maxLane + 1) * LANE_WIDTH + 16);
  const svgTotalHeight = Math.max(ROW_HEIGHT, rows.length * ROW_HEIGHT);

  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-hidden bg-[var(--bg-canvas)]">
      {/* Top Workbench Toolbar */}
      <div className="flex flex-wrap items-center justify-between gap-2.5 border-b border-[var(--border-subtle)] bg-[var(--bg-surface)] px-4 py-2.5 sm:px-6">
        <div className="flex flex-wrap items-center gap-3">
          <div className="flex items-center gap-2 text-xs font-semibold text-[var(--text-primary)]">
            <GitBranch className="h-4 w-4 text-[var(--accent)]" />
            <span>上下文对话树 (DAG)</span>
          </div>
          <div className="flex flex-wrap items-center gap-2 font-mono text-[11px] text-[var(--text-muted)] tabular-nums">
            <span>{tree ? `${tree.nodes.length} 节点` : "加载中..."}</span>
            <span>·</span>
            <span style={{ color: "var(--success-text)" }}>{summaryCounts.inContext} 在上下文中</span>
            {summaryCounts.compacted > 0 ? (
              <>
                <span>·</span>
                <span>{summaryCounts.compacted} 已折叠</span>
              </>
            ) : null}
            <span>·</span>
            <span>{branchCount} 分叉</span>
            {tree?.headId ? (
              <>
                <span>·</span>
                <span className="font-semibold text-[var(--text-primary)]">HEAD {tree.headId}</span>
              </>
            ) : null}
          </div>
        </div>

        <div className="flex flex-wrap items-center gap-2">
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
              按步聚合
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
            onClick={() => {
              void loadSessionTree(session.id);
              void refreshSessionContext(session.id);
            }}
            title="刷新对话树与上下文状态"
            className="rounded-lg border border-[var(--border-subtle)] p-1.5 text-[var(--text-muted)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
          >
            <RefreshCw className="h-3.5 w-3.5" />
          </button>
        </div>
      </div>

      {/* Filter Pills + Scope Legend Bar */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)]/50 px-4 py-1.5 text-[11px] sm:px-6">
        <div className="flex flex-wrap items-center gap-1">
          {(
            [
              ["all", "全部"],
              ["in_context", "上下文内"],
              ["user", "用户"],
              ["assistant", "助手"],
              ["tool", "工具结果"],
              ["compaction", "压缩边界"],
              ["governed", "已清理·截断"],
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

        <div className="hidden items-center gap-3 text-[10.5px] text-[var(--text-muted)] md:flex">
          <span className="inline-flex items-center gap-1">
            <span className="h-2.5 w-1 rounded-full bg-[var(--success-solid)]" />
            当前上下文窗口
          </span>
          <span className="inline-flex items-center gap-1">
            <span className="h-2 w-2 rounded-full border border-[var(--text-muted)]" />
            已压缩折叠
          </span>
          <span className="inline-flex items-center gap-1">
            <span className="h-2 w-2 rounded-full opacity-45" style={{ backgroundColor: CHIP_PALETTE[1] }} />
            侧分支
          </span>
        </div>
      </div>

      {/* Main Split Workbench: Left Context-Aware DAG + Right Specialized Node Inspector */}
      <div className="grid min-h-0 flex-1 grid-cols-1 lg:grid-cols-12">
        <div className="min-h-0 overflow-y-auto border-b border-[var(--border-subtle)] lg:col-span-7 lg:border-r lg:border-b-0">
          {!tree || rows.length === 0 ? (
            <div className="flex h-full min-h-[260px] flex-col items-center justify-center px-6 text-center text-xs text-[var(--text-muted)]">
              <GitBranch className="mb-2 h-6 w-6 opacity-40" />
              <p>{tree ? "没有匹配当前筛选条件的对话树节点" : "正在加载对话树..."}</p>
            </div>
          ) : (
            <div className="relative flex px-3 py-2 sm:px-5">
              {/* SVG Rail Layer */}
              <svg width={graphWidth} height={svgTotalHeight} className="pointer-events-none shrink-0">
                {rows.map((row, idx) => {
                  if (row.parentRowIndex === null || row.parentLane === null) return null;
                  const x1 = 14 + row.parentLane * LANE_WIDTH;
                  const y1 = row.parentRowIndex * ROW_HEIGHT + ROW_HEIGHT / 2;
                  const x2 = 14 + row.lane * LANE_WIDTH;
                  const y2 = idx * ROW_HEIGHT + ROW_HEIGHT / 2;
                  const color = laneColor(row.lane, row.scope);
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
                      strokeWidth={row.scope === "in_context" ? 2.2 : 1.5}
                      strokeDasharray={row.scope === "compacted" ? "3 3" : undefined}
                      strokeOpacity={row.scope === "in_context" ? 0.9 : 0.45}
                    />
                  );
                })}

                {rows.map((row, idx) => {
                  const cx = 14 + row.lane * LANE_WIDTH;
                  const cy = idx * ROW_HEIGHT + ROW_HEIGHT / 2;
                  const color = row.isHead
                    ? "var(--success-solid)"
                    : row.primaryNode.kind === "compaction"
                    ? BLOCK_COLORS.compactionSummary
                    : laneColor(row.lane, row.scope);
                  const r = row.isHead ? 5.5 : row.isGroupChild ? 3 : 4.5;
                  const hollow = row.isGroupChild || row.scope === "compacted";
                  return (
                    <g key={`dot-${row.rowKey}`}>
                      {row.isHead ? (
                        <circle cx={cx} cy={cy} r={8.5} fill={color} fillOpacity={0.2} />
                      ) : null}
                      <circle
                        cx={cx}
                        cy={cy}
                        r={r}
                        fill={hollow ? "var(--bg-surface)" : color}
                        stroke={color}
                        strokeWidth={2}
                      />
                    </g>
                  );
                })}
              </svg>

              {/* Row Cards */}
              <div className="min-w-0 flex-1">
                {rows.map((row) => {
                  const isSelected = selectedNode?.id === row.primaryNode.id;
                  const meta = nodeKindMeta(row.displayNode.kind);
                  const toolResultsInGroup = row.nodes.filter((n) => n.kind === "tool_result").length;
                  const isExpanded = row.groupKey ? Boolean(expandedGroups[row.groupKey]) : false;
                  const ctxNode = lookupNodeContext(view.context, row.primaryNode.id);
                  const isCompactionNode = row.primaryNode.kind === "compaction";

                  const groupTokens = row.isGroupHeader
                    ? row.nodes.reduce(
                        (s, n) => s + (lookupNodeContext(view.context, n.id)?.tokens ?? 0),
                        0
                      )
                    : ctxNode?.tokens ?? null;

                  const stepDurMs =
                    row.stepSummary?.startedAt && row.stepSummary?.completedAt
                      ? Math.max(
                          0,
                          Date.parse(row.stepSummary.completedAt) - Date.parse(row.stepSummary.startedAt)
                        )
                      : null;
                  const stepCacheHit =
                    row.stepSummary?.usage.inputTokens &&
                    row.stepSummary.usage.inputTokens > 0 &&
                    row.stepSummary.usage.cacheReadTokens !== null &&
                    row.stepSummary.usage.cacheReadTokens !== undefined
                      ? Math.min(1, row.stepSummary.usage.cacheReadTokens / row.stepSummary.usage.inputTokens)
                      : null;

                  return (
                    <div
                      key={row.rowKey}
                      style={{ height: ROW_HEIGHT }}
                      className="relative flex items-center py-0.5 pl-1.5"
                    >
                      {/* In-Context Window Vertical Bracket */}
                      {row.scope === "in_context" ? (
                        <span
                          title="包含在当前上下文窗口内 (retainedFrom..=HEAD)"
                          className="absolute top-0 bottom-0 left-0 w-[3px] rounded-full"
                          style={{ backgroundColor: "var(--success-solid)", opacity: 0.7 }}
                        />
                      ) : null}

                      <div
                        role="button"
                        tabIndex={0}
                        onClick={() => setSelectedId(row.primaryNode.id)}
                        onKeyDown={(e) => {
                          if (e.key === "Enter" || e.key === " ") {
                            e.preventDefault();
                            setSelectedId(row.primaryNode.id);
                          }
                        }}
                        style={
                          isSelected
                            ? {
                                borderColor: "var(--accent-border)",
                                backgroundColor: "var(--accent-soft)",
                              }
                            : isCompactionNode
                            ? {
                                borderColor: "var(--warning-border)",
                                backgroundColor: "var(--warning-bg)",
                              }
                            : undefined
                        }
                        className={`flex h-full w-full cursor-pointer items-center gap-2 rounded-xl border px-2.5 text-left transition ${
                          row.isGroupChild ? "ml-3 opacity-90" : ""
                        } ${
                          isSelected
                            ? "text-[var(--text-primary)]"
                            : row.scope === "in_context"
                            ? "border-[var(--border-subtle)] bg-[var(--bg-surface)] text-[var(--text-primary)] hover:border-[var(--border-default)]"
                            : row.scope === "compacted"
                            ? "border-dashed border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)]/40 text-[var(--text-muted)] hover:text-[var(--text-secondary)]"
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
                              className="inline-flex shrink-0 items-center gap-0.5 rounded px-1 font-mono text-[9.5px] font-semibold"
                              style={{ backgroundColor: `${meta.color}1f`, color: meta.color }}
                            >
                              {isCompactionNode ? <Layers className="h-2.5 w-2.5" /> : null}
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
                                {ctxNode.status === "pruned"
                                  ? `pruned:${ctxNode.pruneReason ?? "aged"}`
                                  : ctxNode.status}
                              </span>
                            ) : null}
                            {ctxNode?.artifactId ? (
                              <FileCode2 className="h-3 w-3 shrink-0 text-[var(--accent)]" />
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

                            {/* Right-aligned Telemetry Badges */}
                            <div className="ml-auto flex shrink-0 items-center gap-2 font-mono text-[10px] text-[var(--text-muted)] tabular-nums">
                              {row.isGroupHeader && stepDurMs !== null && stepDurMs > 0 ? (
                                <span className="hidden sm:inline">{formatDurationMs(stepDurMs)}</span>
                              ) : null}
                              {row.isGroupHeader && stepCacheHit !== null ? (
                                <span className="hidden sm:inline" style={{ color: "var(--success-text)" }}>
                                  {formatPct(stepCacheHit)}
                                </span>
                              ) : null}
                              <span>
                                {groupTokens !== null && groupTokens > 0
                                  ? `${formatCompactTokens(groupTokens)} tok`
                                  : formatClockTime(row.primaryNode.createdAt)}
                              </span>
                            </div>
                          </div>
                          <div className="mt-0.5 truncate text-[11.5px] opacity-85">
                            {previewText(row.displayNode)}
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

        {/* Right: Specialized Node Inspector */}
        <div className="flex min-h-0 flex-col bg-[var(--bg-surface)] lg:col-span-5">
          <TreeNodeInspector
            session={session}
            node={selectedNode}
            fullNode={selectedFullNode}
            loadingNode={Boolean(selectedNode && loadingNodeId === selectedNode.id)}
            isHead={Boolean(selectedNode && tree?.headId === selectedNode.id)}
            isIdle={isIdle}
            scope={
              selectedNode
                ? scopeByNodeId.get(selectedNode.id) ??
                  (selectedNode.onActivePath ? "in_context" : "inactive")
                : "inactive"
            }
            contextNode={selectedContextNode}
            stepSummary={selectedStepInfo.stepSummary}
            globalStepIndex={selectedStepInfo.globalStepIndex}
            runIndex={selectedStepInfo.runIndex}
            onSelectNodeId={setSelectedId}
          />
        </div>
      </div>
    </div>
  );
}
