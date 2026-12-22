import {
  AlertTriangle,
  BarChart3,
  Clock,
  Cpu,
  Gauge,
  Layers,
  RefreshCw,
  Scissors,
  Shield,
  ShieldAlert,
  ShieldCheck,
} from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import {
  computeInspectorAnalytics,
  formatCompactTokens,
  formatDurationMs,
  formatPct,
  type FourBlockKey,
} from "../../analytics/contextMetrics";
import type { Session } from "../../protocol/types";
import { useDesktopStore, type SessionViewState } from "../../store";
import { BudgetWatermarkBar } from "./Charts";
import { ContextAnatomyTab } from "./ContextAnatomyTab";
import { RuntimePolicyTab } from "./RuntimePolicyTab";
import { TelemetryTrendsTab } from "./TelemetryTrendsTab";

type InspectorSubTab = "anatomy" | "telemetry" | "policy";

interface InspectorWorkbenchProps {
  session: Session;
  view: SessionViewState;
}

export function InspectorWorkbench({ session, view }: InspectorWorkbenchProps) {
  const models = useDesktopStore((s) => s.models);
  const focusedInspectorStep = useDesktopStore((s) => s.focusedInspectorStep);
  const clearFocusedInspectorStep = useDesktopStore((s) => s.clearFocusedInspectorStep);
  const refreshInspectorData = useDesktopStore((s) => s.refreshInspectorData);
  const restartLocalDaemon = useDesktopStore((s) => s.restartLocalDaemon);
  const pruneSession = useDesktopStore((s) => s.pruneSession);
  const compactSession = useDesktopStore((s) => s.compactSession);

  const [subTab, setSubTab] = useState<InspectorSubTab>("anatomy");
  const [hoveredBlock, setHoveredBlock] = useState<FourBlockKey | null>(null);
  const [expandedBlocks, setExpandedBlocks] = useState<Record<FourBlockKey, boolean>>({
    system: false,
    tools: false,
    runtime: false,
    messages: true,
  });
  const [selectedStepIndex, setSelectedStepIndex] = useState<number | null>(null);

  const [pruning, setPruning] = useState(false);
  const [compactOpen, setCompactOpen] = useState(false);
  const [compactInstructions, setCompactInstructions] = useState("");
  const [compacting, setCompacting] = useState(false);

  // Sync cross-view jump from Tree -> Inspector step telemetry
  useEffect(() => {
    if (focusedInspectorStep !== null) {
      setSubTab("telemetry");
      setSelectedStepIndex(focusedInspectorStep);
      clearFocusedInspectorStep();
    }
  }, [focusedInspectorStep, clearFocusedInspectorStep]);

  const analytics = useMemo(
    () => computeInspectorAnalytics(session, view, models),
    [session, view, models]
  );

  const isIdle = session.status === "idle";
  const permissions = view.permissions;
  const hasPolicyAlert =
    permissions !== null &&
    (permissions.mode === "full_access" ||
      !permissions.sandboxActive ||
      (permissions.shadowedWarnings?.length ?? 0) > 0);

  const budget = analytics.budget;
  const currentInput =
    budget?.currentInputTokens ?? analytics.fourBlocks.reduce((s, b) => s + b.tokens, 0);
  const usableCapacity = budget?.usableInputTokens ?? budget?.contextWindow ?? null;
  const utilization =
    budget?.utilization !== null && budget?.utilization !== undefined
      ? budget.utilization
      : usableCapacity && usableCapacity > 0
      ? currentInput / usableCapacity
      : null;

  const utilizationColor =
    utilization !== null && utilization >= 0.85
      ? "var(--danger-text)"
      : utilization !== null && utilization >= 0.65
      ? "var(--warning-text)"
      : "var(--text-primary)";

  const handleSelectBlockFromBar = (key: FourBlockKey) => {
    setSubTab("anatomy");
    setExpandedBlocks((prev) => ({ ...prev, [key]: true }));
  };

  const handleToggleBlock = (key: FourBlockKey) => {
    setExpandedBlocks((prev) => ({ ...prev, [key]: !prev[key] }));
  };

  const handlePrune = async () => {
    setPruning(true);
    try {
      await pruneSession(session.id);
    } finally {
      setPruning(false);
    }
  };

  const handleCompact = async () => {
    setCompacting(true);
    try {
      await compactSession(
        session.id,
        undefined,
        undefined,
        compactInstructions.trim() || undefined
      );
      setCompactInstructions("");
      setCompactOpen(false);
    } finally {
      setCompacting(false);
    }
  };

  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-hidden bg-[var(--bg-canvas)]">
      {/* =================================================================
          STICKY CONTEXT HEALTH STRIP (Always-visible KPI + Watermark Bar)
         ================================================================= */}
      <div className="shrink-0 border-b border-[var(--border-subtle)] bg-[var(--bg-surface)] px-4 py-3 sm:px-6">
        <div className="mx-auto flex max-w-[1440px] flex-col gap-3">
          {/* Top line: Model, Budget Ratio, Source Badge, Prune/Compact/Refresh */}
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex flex-wrap items-baseline gap-2">
              <span className="font-mono text-lg font-bold tracking-tight tabular-nums" style={{ color: utilizationColor }}>
                {formatCompactTokens(currentInput)}
              </span>
              <span className="font-mono text-xs text-[var(--text-muted)] tabular-nums">
                / {usableCapacity ? `${formatCompactTokens(usableCapacity)} usable` : "tokens"}
                {budget?.contextWindow && usableCapacity !== budget.contextWindow
                  ? ` (${formatCompactTokens(budget.contextWindow)} win)`
                  : ""}
              </span>
              {utilization !== null ? (
                <span
                  className="rounded-md bg-[var(--bg-surface-subtle)] px-1.5 py-0.5 font-mono text-xs font-semibold tabular-nums"
                  style={{ color: utilizationColor }}
                >
                  {(utilization * 100).toFixed(1)}%
                </span>
              ) : null}
              {budget ? (
                <span
                  title={
                    budget.source === "provider_anchored"
                      ? "基于上一步 Provider 真实 input_tokens 锚定 + 增量修正"
                      : "基于字节与结构启发式估算"
                  }
                  className="inline-flex items-center gap-1 rounded-full border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)] px-2 py-0.5 font-mono text-[10px] text-[var(--text-secondary)]"
                >
                  <span
                    className="h-1.5 w-1.5 rounded-full"
                    style={{
                      backgroundColor:
                        budget.source === "provider_anchored"
                          ? "var(--success-solid)"
                          : "var(--text-muted)",
                    }}
                  />
                  {budget.source}
                </span>
              ) : null}
              <span className="hidden font-mono text-[11px] text-[var(--text-muted)] md:inline">
                · {analytics.modelId}
              </span>
            </div>

            {/* Governance Actions */}
            <div className="flex items-center gap-1.5">
              <button
                type="button"
                onClick={() => void handlePrune()}
                disabled={!session.loaded || !isIdle || pruning}
                title={
                  !session.loaded
                    ? "请先加载会话"
                    : !isIdle
                    ? "运行结束后可清理历史工具输出"
                    : "缓存感知批量清理旧工具输出 (Layer 2 Prune)"
                }
                className="inline-flex items-center gap-1 rounded-lg border border-[var(--border-default)] bg-[var(--bg-surface-subtle)] px-2.5 py-1 text-[11px] font-medium text-[var(--text-primary)] transition hover:bg-[var(--bg-surface-hover)] disabled:opacity-40"
              >
                <Scissors className="h-3 w-3 text-[var(--accent)]" />
                {pruning ? "清理中..." : "Prune"}
              </button>
              <button
                type="button"
                onClick={() => setCompactOpen((v) => !v)}
                disabled={!session.loaded || !isIdle}
                title={
                  !session.loaded
                    ? "请先加载会话"
                    : !isIdle
                    ? "运行结束后可压缩上下文"
                    : "锚定式增量压缩 (Layer 3 Compact)"
                }
                className="inline-flex items-center gap-1 rounded-lg border border-[var(--border-default)] bg-[var(--bg-surface-subtle)] px-2.5 py-1 text-[11px] font-medium text-[var(--text-primary)] transition hover:bg-[var(--bg-surface-hover)] disabled:opacity-40"
              >
                <Layers className="h-3 w-3 text-[var(--accent)]" />
                Compact
              </button>
              <button
                type="button"
                onClick={() => void refreshInspectorData(session.id)}
                title="刷新 Inspector 数据"
                className="rounded-lg border border-[var(--border-subtle)] p-1.5 text-[var(--text-muted)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
              >
                <RefreshCw className="h-3.5 w-3.5" />
              </button>
            </div>
          </div>

          {/* Signature rpi Watermark Bar */}
          <BudgetWatermarkBar
            fourBlocks={analytics.fourBlocks}
            budget={budget}
            hoveredBlock={hoveredBlock}
            onHoverBlock={setHoveredBlock}
            onSelectBlock={handleSelectBlockFromBar}
          />

          {/* Collapsible Compact Form */}
          {compactOpen ? (
            <div className="flex flex-wrap items-center gap-2 rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)] p-2.5">
              <input
                type="text"
                value={compactInstructions}
                disabled={compacting}
                onChange={(e) => setCompactInstructions(e.target.value)}
                placeholder="可选压缩偏好指令（留空则生成 5 节锚定增量摘要 + WorkingSet）"
                className="min-w-[240px] flex-1 rounded-lg border border-[var(--border-default)] bg-[var(--bg-input)] px-2.5 py-1.5 text-xs text-[var(--text-primary)] placeholder-[var(--text-muted)] focus:border-[var(--accent)] focus:outline-none"
              />
              <button
                type="button"
                onClick={() => setCompactOpen(false)}
                className="rounded-lg px-2.5 py-1 text-xs text-[var(--text-secondary)] hover:bg-[var(--bg-surface-hover)]"
              >
                取消
              </button>
              <button
                type="button"
                disabled={compacting || !isIdle}
                onClick={() => void handleCompact()}
                className="inline-flex items-center gap-1.5 rounded-lg bg-[var(--btn-primary-bg)] px-3 py-1 text-xs font-medium text-[var(--btn-primary-text)] transition hover:bg-[var(--btn-primary-hover)] disabled:opacity-45"
              >
                <ShieldCheck className="h-3.5 w-3.5" />
                {compacting ? "压缩中..." : "确认压缩"}
              </button>
            </div>
          ) : null}

          {/* Bottom Strip: 3 Sub-Tabs (Left) + 4 Real KPI Capsules (Right) */}
          <div className="flex flex-wrap items-center justify-between gap-2 pt-0.5">
            <div className="flex items-center gap-1 rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)] p-0.5 text-xs">
              {(
                [
                  { id: "anatomy", label: "上下文解剖", icon: Gauge },
                  { id: "telemetry", label: "Token 与耗时", icon: BarChart3 },
                  { id: "policy", label: "权限与资源", icon: hasPolicyAlert ? ShieldAlert : Shield },
                ] as Array<{ id: InspectorSubTab; label: string; icon: typeof Gauge }>
              ).map((t) => {
                const Icon = t.icon;
                const active = subTab === t.id;
                return (
                  <button
                    key={t.id}
                    type="button"
                    onClick={() => setSubTab(t.id)}
                    className={`inline-flex items-center gap-1.5 rounded-lg px-2.5 py-1 font-medium transition ${
                      active
                        ? "bg-[var(--bg-surface)] text-[var(--text-primary)] shadow-xs"
                        : "text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
                    }`}
                  >
                    <Icon
                      className="h-3.5 w-3.5"
                      style={
                        t.id === "policy" && hasPolicyAlert
                          ? { color: "var(--warning-text)" }
                          : undefined
                      }
                    />
                    <span>{t.label}</span>
                  </button>
                );
              })}
            </div>

            {/* 4 Compact Real KPI Pills */}
            <div className="flex flex-wrap items-center gap-2 font-mono text-[11px] tabular-nums">
              <span className="rounded-lg bg-[var(--bg-surface-subtle)] px-2 py-1 text-[var(--text-secondary)]">
                <strong className="text-[var(--text-primary)]">{analytics.activity.runCount}</strong>R ·{" "}
                <strong className="text-[var(--text-primary)]">{analytics.activity.stepCount}</strong>S
              </span>
              <span className="inline-flex items-center gap-1 rounded-lg bg-[var(--bg-surface-subtle)] px-2 py-1 text-[var(--text-secondary)]">
                <Cpu className="h-3 w-3 text-[var(--text-muted)]" />
                <strong className="text-[var(--text-primary)]">
                  {formatCompactTokens(analytics.cumulativeUsage.totalTokens)}
                </strong>
                {analytics.cumulativeUsage.lastStepCacheHitRate !== null ? (
                  <span style={{ color: "var(--success-text)" }}>
                    · {formatPct(analytics.cumulativeUsage.lastStepCacheHitRate)} cache
                  </span>
                ) : null}
              </span>
              <span className="inline-flex items-center gap-1 rounded-lg bg-[var(--bg-surface-subtle)] px-2 py-1 text-[var(--text-secondary)]">
                <Clock className="h-3 w-3 text-[var(--text-muted)]" />
                <strong className="text-[var(--text-primary)]">
                  {formatDurationMs(analytics.timing.activeDurationMs)}
                </strong>
                {analytics.timing.outputTokensPerSec !== null ? (
                  <span>· {analytics.timing.outputTokensPerSec} tok/s</span>
                ) : null}
              </span>
              <button
                type="button"
                onClick={() => setSubTab("policy")}
                className="inline-flex items-center gap-1 rounded-lg px-2 py-1 transition hover:brightness-95"
                style={
                  hasPolicyAlert
                    ? { backgroundColor: "var(--warning-bg)", color: "var(--warning-text)" }
                    : { backgroundColor: "var(--bg-surface-subtle)", color: "var(--text-secondary)" }
                }
              >
                {hasPolicyAlert ? <ShieldAlert className="h-3 w-3" /> : <Shield className="h-3 w-3" />}
                <span>
                  {!session.loaded
                    ? "disk · read-only"
                    : permissions
                    ? `${permissions.mode} · sandbox ${permissions.sandboxActive ? "on" : "off"}`
                    : "policy"}
                </span>
              </button>
            </div>
          </div>
        </div>
      </div>

      {/* =================================================================
          SCROLLABLE SUB-TAB CONTENT
         ================================================================= */}
      <div className="min-h-0 flex-1 overflow-y-auto px-4 py-4 sm:px-6">
        <div className="mx-auto max-w-[1440px] pb-8">
          {view.contextError && !view.context ? (
            <div
              className="mb-4 flex flex-wrap items-center justify-between gap-3 rounded-xl border px-4 py-3 text-xs"
              style={{
                borderColor: "var(--warning-border)",
                backgroundColor: "var(--warning-bg)",
                color: "var(--warning-text)",
              }}
            >
              <div className="flex items-start gap-2">
                <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0" />
                <div>
                  <div className="font-semibold">
                    无法从控制面获取上下文视图（<code>GET /context</code>）
                  </div>
                  <div className="mt-0.5 font-mono text-[11px] opacity-90">
                    {view.contextError}
                    {view.contextError.includes("unknown endpoint")
                      ? " — 当前后台运行的 rpi daemon 可能是旧版本，请重启本地 Daemon。"
                      : ""}
                  </div>
                </div>
              </div>
              <div className="flex items-center gap-2">
                <button
                  type="button"
                  onClick={() => void restartLocalDaemon(false)}
                  className="inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1 font-medium transition hover:brightness-95"
                  style={{
                    borderColor: "var(--warning-border)",
                    backgroundColor: "var(--bg-surface)",
                    color: "var(--warning-text)",
                  }}
                >
                  <RefreshCw className="h-3.5 w-3.5" />
                  重启本地 Daemon
                </button>
                <button
                  type="button"
                  onClick={() => void refreshInspectorData(session.id)}
                  className="rounded-lg border border-[var(--border-default)] bg-[var(--bg-surface)] px-2.5 py-1 font-medium text-[var(--text-primary)] hover:bg-[var(--bg-surface-hover)]"
                >
                  重试
                </button>
              </div>
            </div>
          ) : null}

          {subTab === "anatomy" ? (
            <ContextAnatomyTab
              session={session}
              analytics={analytics}
              hoveredBlock={hoveredBlock}
              onHoverBlock={setHoveredBlock}
              expandedBlocks={expandedBlocks}
              onToggleBlock={handleToggleBlock}
            />
          ) : subTab === "telemetry" ? (
            <TelemetryTrendsTab
              analytics={analytics}
              selectedStepIndex={selectedStepIndex}
              onSelectStep={setSelectedStepIndex}
            />
          ) : (
            <RuntimePolicyTab session={session} view={view} analytics={analytics} />
          )}
        </div>
      </div>
    </div>
  );
}
