import {
  Activity,
  AlertTriangle,
  BarChart3,
  Clock,
  Cpu,
  Database,
  Gauge,
  Layers,
  RefreshCw,
  Scissors,
  Shield,
  ShieldCheck,
  Trash2,
} from "lucide-react";
import { useMemo, useState } from "react";
import {
  CATEGORY_COLORS,
  computeSessionAnalytics,
  formatClockTime,
  formatCompactTokens,
  formatDurationMs,
  formatPct,
  formatShortPct,
} from "../../analytics/contextMetrics";
import type { Session } from "../../protocol/types";
import { useDesktopStore, type SessionViewState } from "../../store";
import {
  ContextTrendChart,
  DonutChart,
  SegmentedBar,
  TimelineGanttStrip,
  type TrendGranularity,
  type TrendScaleMode,
  type TrendValueMode,
} from "./Charts";
import { ContextBrowserCard } from "./ContextBrowserCard";

interface ContextDashboardProps {
  session: Session;
  view: SessionViewState;
}

export function ContextDashboard({ session, view }: ContextDashboardProps) {
  const models = useDesktopStore((s) => s.models);
  const ensureSessionOpen = useDesktopStore((s) => s.ensureSessionOpen);
  const refreshInspectorData = useDesktopStore((s) => s.refreshInspectorData);
  const revokeSessionGrant = useDesktopStore((s) => s.revokeSessionGrant);
  const clearSessionGrants = useDesktopStore((s) => s.clearSessionGrants);
  const pruneSession = useDesktopStore((s) => s.pruneSession);
  const compactSession = useDesktopStore((s) => s.compactSession);

  const [hoveredTokenSlice, setHoveredTokenSlice] = useState<string | null>(null);
  const [hoveredTimingSlice, setHoveredTimingSlice] = useState<string | null>(null);
  const [selectedBrowserStep, setSelectedBrowserStep] = useState<number | "current">("current");

  // Trend chart interactive toggles (matching dsh-context controls)
  const [trendDna, setTrendDna] = useState(false);
  const [trendScale, setTrendScale] = useState<TrendScaleMode>("auto");
  const [trendShowLatency, setTrendShowLatency] = useState(true);
  const [trendGranularity, setTrendGranularity] = useState<TrendGranularity>("step");
  const [trendValueMode, setTrendValueMode] = useState<TrendValueMode>("cumulative");

  // Prune & Compact Context controls
  const [pruning, setPruning] = useState(false);
  const [compactOpen, setCompactOpen] = useState(false);
  const [compactInstructions, setCompactInstructions] = useState("");
  const [compacting, setCompacting] = useState(false);

  const analytics = useMemo(
    () => computeSessionAnalytics(session, view, models),
    [session, view, models]
  );

  const permissions = view.permissions;
  const isIdle = session.status === "idle";
  const shadowedWarnings = permissions?.shadowedWarnings ?? [];
  const sessionGrants = permissions?.sessionGrants ?? [];
  const effectiveRules = permissions?.effectiveRules ?? [];

  const trendPoints = trendGranularity === "step" ? analytics.stepTrend : analytics.runTrend;

  const currentActualOrEst =
    analytics.budget?.currentInputTokens ??
    analytics.currentSnapshot.actualTotalTokens ??
    analytics.currentSnapshot.estimatedTotalTokens;
  const effectiveCapacity =
    analytics.budget?.usableInputTokens ?? analytics.contextWindow ?? null;
  const utilizationPct =
    analytics.budget?.utilization !== null && analytics.budget?.utilization !== undefined
      ? Math.min(100, analytics.budget.utilization * 100)
      : effectiveCapacity && effectiveCapacity > 0
      ? Math.min(100, (currentActualOrEst / effectiveCapacity) * 100)
      : null;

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

  const handleSelectStepFromChart = (globalStepIndex: number) => {
    setSelectedBrowserStep(globalStepIndex);
  };

  const latestStep = analytics.orderedSteps[analytics.orderedSteps.length - 1] ?? null;

  return (
    <div className="flex-1 overflow-y-auto bg-[var(--bg-canvas)] px-4 py-4 sm:px-6">
      <div className="mx-auto flex max-w-[1440px] flex-col gap-3.5 pb-8">
        {/* =================================================================
            ROW 1: Overview Stats (Left 8 cols) + Permissions & Sandbox (Right 4 cols)
           ================================================================= */}
        <div className="grid grid-cols-1 gap-3.5 xl:grid-cols-12">
          {/* Card 1: 上下文统计 */}
          <section
            className="rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4 xl:col-span-8"
            style={{ boxShadow: "var(--shadow-xs)" }}
          >
            <div className="flex items-center justify-between">
              <div className="flex items-center gap-2">
                <Database className="h-4 w-4 text-[var(--text-secondary)]" />
                <h3 className="text-[13px] font-semibold text-[var(--text-primary)]">上下文统计</h3>
                <span className="rounded-md bg-[var(--bg-surface-subtle)] px-1.5 py-0.5 font-mono text-[10px] text-[var(--text-muted)]">
                  {session.id}
                </span>
              </div>
              <button
                type="button"
                onClick={() => void refreshInspectorData(session.id)}
                className="inline-flex items-center gap-1 rounded-lg px-2 py-1 text-[11px] text-[var(--text-secondary)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
              >
                <RefreshCw className="h-3 w-3" />
                刷新
              </button>
            </div>

            {/* Top 5 KPIs Strip */}
            <div className="mt-3.5 grid grid-cols-2 gap-3 sm:grid-cols-5">
              <div>
                <div
                  className="font-mono text-2xl font-bold tracking-tight tabular-nums"
                  style={{ color: "var(--success-text)" }}
                >
                  {analytics.overview.runCount}
                </div>
                <div className="mt-0.5 text-[11px] text-[var(--text-muted)]">轮次 (Runs)</div>
              </div>
              <div>
                <div
                  className="font-mono text-2xl font-bold tracking-tight tabular-nums"
                  style={{ color: "var(--accent-text)" }}
                >
                  {analytics.overview.stepCount}
                </div>
                <div className="mt-0.5 text-[11px] text-[var(--text-muted)]">步数 (Steps)</div>
              </div>
              <div>
                <div
                  className="font-mono text-2xl font-bold tracking-tight tabular-nums"
                  style={{ color: CATEGORY_COLORS.reasoning }}
                >
                  {analytics.overview.skillsLoadedCount}
                </div>
                <div className="mt-0.5 text-[11px] text-[var(--text-muted)]">技能加载</div>
              </div>
              <div>
                <div className="font-mono text-2xl font-bold tracking-tight text-[var(--text-primary)] tabular-nums">
                  {analytics.overview.assistantRepliesCount}
                </div>
                <div className="mt-0.5 text-[11px] text-[var(--text-muted)]">模型回复</div>
              </div>
              <div className="col-span-2 sm:col-span-1">
                <div className="text-[11px] font-medium text-[var(--text-secondary)]">
                  上下文事件
                </div>
                <div className="mt-1 flex flex-wrap items-center gap-x-1.5 gap-y-0.5 font-mono text-xs tabular-nums">
                  <span style={{ color: CATEGORY_COLORS.injected }}>
                    注入 {analytics.overview.injectionsCount}
                  </span>
                  <span className="text-[var(--text-muted)]">/</span>
                  <span style={{ color: CATEGORY_COLORS.toolDefs }}>
                    压缩 {analytics.overview.compactionsCount}
                  </span>
                  <span className="text-[var(--text-muted)]">/</span>
                  <span style={{ color: CATEGORY_COLORS.toolResults }}>
                    清理 {analytics.overview.prunedCount}
                  </span>
                  <span className="text-[var(--text-muted)]">/</span>
                  <span style={{ color: CATEGORY_COLORS.assistantMessages }}>
                    分支 {analytics.overview.branchesCount}
                  </span>
                </div>
              </div>
            </div>

            {/* Bottom 2x2 Activity Breakdown */}
            <div className="mt-4 grid grid-cols-1 gap-x-6 gap-y-3 border-t border-[var(--border-subtle)] pt-3.5 sm:grid-cols-2">
              {/* 输入输出 */}
              <div>
                <div className="flex items-center justify-between border-b border-[var(--border-subtle)] pb-1.5 text-xs">
                  <span className="font-medium text-[var(--text-secondary)]">输入输出</span>
                  <span className="font-mono font-semibold text-[var(--text-primary)] tabular-nums">
                    {analytics.overview.ioTotal}
                  </span>
                </div>
                <div className="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1 text-[11.5px]">
                  <span className="inline-flex items-center gap-1.5 text-[var(--text-primary)]">
                    <span
                      className="h-2 w-2 rounded-xs"
                      style={{ backgroundColor: CATEGORY_COLORS.userMessages }}
                    />
                    用户{" "}
                    <strong className="font-mono tabular-nums">
                      {analytics.overview.userMessagesCount}
                    </strong>
                  </span>
                  <span className="inline-flex items-center gap-1.5 text-[var(--text-primary)]">
                    <span
                      className="h-2 w-2 rounded-xs"
                      style={{ backgroundColor: CATEGORY_COLORS.systemPrompt }}
                    />
                    读取{" "}
                    <strong className="font-mono tabular-nums">
                      {analytics.overview.fileReadsCount}
                    </strong>
                  </span>
                  <span className="inline-flex items-center gap-1.5 text-[var(--text-primary)]">
                    <span
                      className="h-2 w-2 rounded-xs"
                      style={{ backgroundColor: CATEGORY_COLORS.toolResults }}
                    />
                    写入{" "}
                    <strong className="font-mono tabular-nums">
                      {analytics.overview.fileWritesCount}
                    </strong>
                  </span>
                  <span className="inline-flex items-center gap-1.5 text-[var(--text-primary)]">
                    <span
                      className="h-2 w-2 rounded-xs"
                      style={{ backgroundColor: CATEGORY_COLORS.assistantReply }}
                    />
                    图片{" "}
                    <strong className="font-mono tabular-nums">
                      {analytics.overview.imagesCount}
                    </strong>
                  </span>
                </div>
              </div>

              {/* 工具调用 */}
              <div>
                <div className="flex items-center justify-between border-b border-[var(--border-subtle)] pb-1.5 text-xs">
                  <span className="font-medium text-[var(--text-secondary)]">工具调用</span>
                  <span className="font-mono font-semibold text-[var(--text-primary)] tabular-nums">
                    {analytics.overview.toolCallsTotal}
                  </span>
                </div>
                <div className="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1 text-[11.5px]">
                  {analytics.overview.toolBreakdown.length === 0 ? (
                    <span className="text-[var(--text-muted)]">暂无工具调用</span>
                  ) : (
                    <>
                      {analytics.overview.toolBreakdown.slice(0, 4).map((t) => (
                        <span
                          key={t.name}
                          className="inline-flex items-center gap-1.5 text-[var(--text-primary)]"
                        >
                          <span
                            className="h-2 w-2 rounded-xs"
                            style={{ backgroundColor: t.color }}
                          />
                          <span className="font-mono">{t.name}</span>
                          <strong className="font-mono tabular-nums">{t.count}</strong>
                        </span>
                      ))}
                      {analytics.overview.toolBreakdown.length > 4 ? (
                        <span className="text-[11px] text-[var(--text-muted)]">
                          其他 +{analytics.overview.toolBreakdown.length - 4}
                        </span>
                      ) : null}
                    </>
                  )}
                </div>
              </div>

              {/* 命令执行 */}
              <div>
                <div className="flex items-center justify-between border-b border-[var(--border-subtle)] pb-1.5 text-xs">
                  <span className="font-medium text-[var(--text-secondary)]">命令执行</span>
                  <span className="font-mono font-semibold text-[var(--text-primary)] tabular-nums">
                    {analytics.overview.shellExecTotal}
                  </span>
                </div>
                <div className="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1 text-[11.5px]">
                  {analytics.overview.shellCommands.length === 0 ? (
                    <span className="text-[var(--text-muted)]">暂无 Shell 命令</span>
                  ) : (
                    <>
                      {analytics.overview.shellCommands.slice(0, 4).map((cmd) => (
                        <span
                          key={cmd.name}
                          className="inline-flex items-center gap-1.5 text-[var(--text-primary)]"
                        >
                          <span
                            className="h-2 w-2 rounded-xs"
                            style={{ backgroundColor: cmd.color }}
                          />
                          <span className="font-mono">{cmd.name}</span>
                          <strong className="font-mono tabular-nums">{cmd.count}</strong>
                        </span>
                      ))}
                      {analytics.overview.shellCommands.length > 4 ? (
                        <span className="text-[11px] text-[var(--text-muted)]">
                          其他 +{analytics.overview.shellCommands.length - 4}
                        </span>
                      ) : null}
                    </>
                  )}
                </div>
              </div>

              {/* 会话用量汇总 */}
              <div>
                <div className="flex items-center justify-between border-b border-[var(--border-subtle)] pb-1.5 text-xs">
                  <span className="font-medium text-[var(--text-secondary)]">会话用量</span>
                  <span className="font-mono font-semibold text-[var(--text-primary)] tabular-nums">
                    {formatCompactTokens(analytics.tokens.totalTokens)}
                  </span>
                </div>
                <div className="mt-2 space-y-1 text-[11.5px]">
                  <div className="flex items-center justify-between">
                    <span className="text-[var(--text-secondary)]">输入 / 缓存读取</span>
                    <span className="font-mono text-[var(--text-primary)] tabular-nums">
                      {formatCompactTokens(analytics.tokens.inputTokens)} /{" "}
                      {analytics.tokens.cacheReadTokens > 0
                        ? formatCompactTokens(analytics.tokens.cacheReadTokens)
                        : "—"}
                    </span>
                  </div>
                  <div className="flex items-center justify-between">
                    <span className="text-[var(--text-secondary)]">输出 / 思考 Token</span>
                    <span className="font-mono text-[var(--text-primary)] tabular-nums">
                      {formatCompactTokens(analytics.tokens.outputTokens)} /{" "}
                      {analytics.tokens.reasoningTokens > 0
                        ? formatCompactTokens(analytics.tokens.reasoningTokens)
                        : "—"}
                    </span>
                  </div>
                </div>
              </div>
            </div>
          </section>

          {/* Card 1B: 权限与 OS 沙箱实态 (rpi Control Plane) */}
          <section
            className="flex flex-col rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4 xl:col-span-4"
            style={{ boxShadow: "var(--shadow-xs)" }}
          >
            <div className="flex items-center justify-between">
              <div className="flex items-center gap-2">
                <Shield className="h-4 w-4 text-[var(--text-secondary)]" />
                <h3 className="text-[13px] font-semibold text-[var(--text-primary)]">
                  权限与 OS 沙箱
                </h3>
              </div>
              <span
                className="rounded-full px-2 py-0.5 font-mono text-[10px] font-medium"
                style={{
                  backgroundColor: session.loaded
                    ? "var(--success-bg)"
                    : "var(--bg-surface-subtle)",
                  color: session.loaded ? "var(--success-text)" : "var(--text-muted)",
                }}
              >
                {session.loaded ? "live · loaded" : "disk · lock-free"}
              </span>
            </div>

            {!session.loaded ? (
              <div className="mt-3 flex flex-1 flex-col justify-between gap-3">
                <p className="text-xs leading-relaxed text-[var(--text-secondary)]">
                  历史上下文统计、耗时与对话树均已无锁读取。加载会话到 Daemon
                  内存后可实时查看沙箱诊断、管理临时授权与执行压缩。
                </p>
                <button
                  type="button"
                  onClick={() => void ensureSessionOpen(session.id)}
                  className="inline-flex items-center justify-center gap-1.5 rounded-xl bg-[var(--btn-primary-bg)] px-3 py-2 text-xs font-semibold text-[var(--btn-primary-text)] transition hover:bg-[var(--btn-primary-hover)]"
                >
                  <Activity className="h-3.5 w-3.5" />
                  加载会话到内存
                </button>
              </div>
            ) : permissions ? (
              <div className="mt-3 flex flex-1 flex-col gap-2.5 text-xs">
                <div className="grid grid-cols-2 gap-2">
                  <div className="rounded-xl bg-[var(--bg-surface-subtle)] px-3 py-2">
                    <div className="text-[10px] text-[var(--text-muted)]">权限档位</div>
                    <div
                      className="mt-0.5 font-mono font-semibold"
                      style={{
                        color:
                          permissions.mode === "full_access"
                            ? "var(--danger-text)"
                            : permissions.mode === "read_only"
                            ? "var(--accent-text)"
                            : "var(--text-primary)",
                      }}
                    >
                      {permissions.mode}
                    </div>
                  </div>
                  <div className="rounded-xl bg-[var(--bg-surface-subtle)] px-3 py-2">
                    <div className="text-[10px] text-[var(--text-muted)]">OS 沙箱</div>
                    <div
                      className="mt-0.5 truncate font-mono font-semibold"
                      style={{
                        color: permissions.sandboxActive
                          ? "var(--success-text)"
                          : "var(--warning-text)",
                      }}
                    >
                      {permissions.sandboxMode} ({permissions.sandboxActive ? "on" : "off"})
                    </div>
                  </div>
                </div>

                <div className="flex items-center justify-between text-[11.5px] text-[var(--text-secondary)]">
                  <span>工作区信任</span>
                  <span className="font-mono text-[var(--text-primary)]">
                    {permissions.workspaceTrust}
                  </span>
                </div>

                {permissions.sandboxUnavailableReason ? (
                  <div
                    className="flex items-start gap-1.5 rounded-xl border p-2 text-[11px]"
                    style={{
                      borderColor: "var(--warning-border)",
                      backgroundColor: "var(--warning-bg)",
                      color: "var(--warning-text)",
                    }}
                  >
                    <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0" />
                    <span>{permissions.sandboxUnavailableReason}</span>
                  </div>
                ) : null}

                {shadowedWarnings.length > 0 ? (
                  <div
                    className="rounded-xl border p-2 text-[11px]"
                    style={{
                      borderColor: "var(--warning-border)",
                      backgroundColor: "var(--warning-bg)",
                      color: "var(--warning-text)",
                    }}
                  >
                    {shadowedWarnings.length} 条规则被高优先级规则遮蔽
                  </div>
                ) : null}

                {/* Session Grants */}
                <div className="border-t border-[var(--border-subtle)] pt-2">
                  <div className="flex items-center justify-between text-[11px]">
                    <span className="font-medium text-[var(--text-secondary)]">
                      临时授权 ({sessionGrants.length})
                    </span>
                    {sessionGrants.length > 0 ? (
                      <button
                        type="button"
                        onClick={() => void clearSessionGrants(session.id)}
                        className="hover:underline"
                        style={{ color: "var(--danger-text)" }}
                      >
                        全部撤销
                      </button>
                    ) : null}
                  </div>
                  {sessionGrants.length === 0 ? (
                    <div className="mt-1 text-[11px] text-[var(--text-muted)]">无活跃会话授权</div>
                  ) : (
                    <div className="mt-1.5 max-h-24 space-y-1 overflow-y-auto">
                      {sessionGrants.map((grant) => (
                        <div
                          key={grant.id}
                          className="flex items-center justify-between gap-2 rounded-lg bg-[var(--bg-surface-subtle)] px-2 py-1"
                        >
                          <span className="truncate font-mono text-[10.5px] text-[var(--text-primary)]">
                            {grant.summary}
                          </span>
                          <button
                            type="button"
                            onClick={() => void revokeSessionGrant(session.id, grant.id)}
                            title="撤销授权"
                            className="rounded p-0.5 text-[var(--text-muted)] hover:text-[var(--danger-text)]"
                          >
                            <Trash2 className="h-3 w-3" />
                          </button>
                        </div>
                      ))}
                    </div>
                  )}
                </div>

                {effectiveRules.length > 0 ? (
                  <details className="mt-auto pt-1">
                    <summary className="cursor-pointer text-[11px] text-[var(--text-secondary)] hover:text-[var(--text-primary)]">
                      生效策略规则 ({effectiveRules.length})
                    </summary>
                    <div className="mt-1.5 max-h-28 space-y-1 overflow-y-auto">
                      {effectiveRules.map((rule) => (
                        <div
                          key={`${rule.tier}-${rule.id}`}
                          className="flex items-center justify-between gap-2 rounded-lg bg-[var(--bg-surface-subtle)] px-2 py-1 text-[10.5px]"
                        >
                          <span className="truncate font-mono text-[var(--text-primary)]">
                            {rule.id}
                          </span>
                          <span
                            className="shrink-0 font-mono font-semibold uppercase"
                            style={{
                              color:
                                rule.effect === "deny"
                                  ? "var(--danger-text)"
                                  : rule.effect === "allow"
                                  ? "var(--success-text)"
                                  : "var(--warning-text)",
                            }}
                          >
                            {rule.effect}
                          </span>
                        </div>
                      ))}
                    </div>
                  </details>
                ) : null}
              </div>
            ) : (
              <div className="mt-3 text-xs text-[var(--text-muted)]">正在加载权限诊断...</div>
            )}
          </section>
        </div>

        {/* =================================================================
            ROW 2: Token 统计 (Left 50%) + 耗时统计 (Right 50%)
           ================================================================= */}
        <div className="grid grid-cols-1 gap-3.5 lg:grid-cols-2">
          {/* Card 2: Token 统计 */}
          <section
            className="rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4"
            style={{ boxShadow: "var(--shadow-xs)" }}
          >
            <div className="flex items-center justify-between gap-2">
              <div className="flex items-center gap-2">
                <Cpu className="h-4 w-4 text-[var(--text-secondary)]" />
                <h3 className="text-[13px] font-semibold text-[var(--text-primary)]">Token 统计</h3>
              </div>
              <span className="font-mono text-xs text-[var(--text-secondary)] tabular-nums">
                {analytics.tokens.cacheHitRate !== null
                  ? `缓存命中 ${(analytics.tokens.cacheHitRate * 100).toFixed(2)}%`
                  : "缓存命中 —"}
              </span>
            </div>

            <div className="mt-4 flex flex-col items-center gap-5 sm:flex-row">
              <DonutChart
                slices={analytics.tokens.slices}
                centerValue={formatCompactTokens(analytics.tokens.totalTokens)}
                centerLabel="总用量"
                hoveredKey={hoveredTokenSlice}
                onHover={setHoveredTokenSlice}
              />

              <div className="grid w-full flex-1 grid-cols-2 gap-x-5 gap-y-2.5">
                {analytics.tokens.slices.map((slice) => {
                  const isHovered = hoveredTokenSlice === slice.key;
                  return (
                    <div
                      key={slice.key}
                      onMouseEnter={() => setHoveredTokenSlice(slice.key)}
                      onMouseLeave={() => setHoveredTokenSlice(null)}
                      className={`cursor-default rounded-lg px-1.5 py-0.5 transition ${
                        isHovered ? "bg-[var(--bg-surface-hover)]" : ""
                      }`}
                    >
                      <div className="flex items-center justify-between gap-2 text-xs">
                        <span className="inline-flex min-w-0 items-center gap-1.5 text-[var(--text-primary)]">
                          <span
                            className="h-2.5 w-2.5 shrink-0 rounded-xs"
                            style={{ backgroundColor: slice.color }}
                          />
                          <span className="truncate font-medium">{slice.label}</span>
                        </span>
                        <span className="shrink-0 font-mono font-semibold text-[var(--text-primary)] tabular-nums">
                          {formatPct(slice.share)}
                        </span>
                      </div>
                      <div className="pl-4 font-mono text-[10.5px] text-[var(--text-muted)] tabular-nums">
                        ≈{formatCompactTokens(slice.value)}
                      </div>
                    </div>
                  );
                })}
              </div>
            </div>
          </section>

          {/* Card 3: 耗时统计 */}
          <section
            className="rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4"
            style={{ boxShadow: "var(--shadow-xs)" }}
          >
            <div className="flex items-center justify-between gap-2">
              <div className="flex items-center gap-2">
                <Clock className="h-4 w-4 text-[var(--text-secondary)]" />
                <h3 className="text-[13px] font-semibold text-[var(--text-primary)]">耗时统计</h3>
              </div>
              <span className="font-mono text-xs text-[var(--text-secondary)] tabular-nums">
                {analytics.timing.outputTokensPerSec !== null
                  ? `输出速度 ${analytics.timing.outputTokensPerSec} tok/s`
                  : "输出速度 —"}
              </span>
            </div>

            <div className="mt-4 flex flex-col items-center gap-5 sm:flex-row">
              <DonutChart
                slices={analytics.timing.slices}
                centerValue={formatDurationMs(analytics.timing.activeDurationMs)}
                centerLabel="活跃时长"
                hoveredKey={hoveredTimingSlice}
                onHover={setHoveredTimingSlice}
              />

              <div className="grid w-full flex-1 grid-cols-2 gap-x-5 gap-y-2.5">
                {analytics.timing.slices.map((slice) => {
                  const isHovered = hoveredTimingSlice === slice.key;
                  return (
                    <div
                      key={slice.key}
                      onMouseEnter={() => setHoveredTimingSlice(slice.key)}
                      onMouseLeave={() => setHoveredTimingSlice(null)}
                      className={`cursor-default rounded-lg px-1.5 py-0.5 transition ${
                        isHovered ? "bg-[var(--bg-surface-hover)]" : ""
                      }`}
                    >
                      <div className="flex items-center justify-between gap-2 text-xs">
                        <span className="inline-flex min-w-0 items-center gap-1.5 text-[var(--text-primary)]">
                          <span
                            className="h-2.5 w-2.5 shrink-0 rounded-xs"
                            style={{ backgroundColor: slice.color }}
                          />
                          <span className="truncate font-medium">{slice.label}</span>
                        </span>
                        <span className="shrink-0 font-mono font-semibold text-[var(--text-primary)] tabular-nums">
                          {formatPct(slice.share)}
                        </span>
                      </div>
                      <div className="pl-4 font-mono text-[10.5px] text-[var(--text-muted)] tabular-nums">
                        {slice.sublabel}
                      </div>
                    </div>
                  );
                })}
              </div>
            </div>

            <TimelineGanttStrip
              segments={analytics.timing.ganttSegments}
              totalMs={analytics.timing.totalWallMs}
              onSelectStep={handleSelectStepFromChart}
            />
          </section>
        </div>

        {/* =================================================================
            ROW 3: Left Stack (当前上下文 + 上下文趋势) | Right Full Card (上下文浏览器)
           ================================================================= */}
        <div className="grid grid-cols-1 gap-3.5 lg:grid-cols-2">
          {/* Left Column */}
          <div className="flex flex-col gap-3.5">
            {/* Card 4: 当前上下文 */}
            <section
              className="rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4"
              style={{ boxShadow: "var(--shadow-xs)" }}
            >
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-2">
                  <Gauge className="h-4 w-4 text-[var(--text-secondary)]" />
                  <h3 className="text-[13px] font-semibold text-[var(--text-primary)]">
                    当前上下文
                  </h3>
                  {analytics.budget ? (
                    <span
                      className="rounded bg-[var(--bg-surface-subtle)] px-1.5 py-0.5 font-mono text-[10px] text-[var(--text-muted)]"
                      title={
                        analytics.budget.source === "provider_anchored"
                          ? "基于上一步 Provider 真实 input_tokens 锚定 + 增量修正"
                          : "基于字节与结构启发式估算"
                      }
                    >
                      {analytics.budget.source}
                    </span>
                  ) : null}
                </div>
                <span className="truncate font-mono text-[11px] text-[var(--text-muted)]">
                  {[analytics.modelApi, analytics.modelProvider, analytics.modelName]
                    .filter(Boolean)
                    .join(" · ")}
                </span>
              </div>

              <div className="mt-3 flex flex-wrap items-baseline justify-between gap-2">
                <div className="flex items-baseline gap-1.5 font-mono tabular-nums">
                  <span className="text-xl font-bold tracking-tight text-[var(--text-primary)]">
                    {formatCompactTokens(currentActualOrEst)}
                  </span>
                  <span className="text-xs text-[var(--text-muted)]">
                    /{" "}
                    {effectiveCapacity
                      ? `${formatCompactTokens(effectiveCapacity)} usable`
                      : "tokens"}
                    {analytics.contextWindow && effectiveCapacity !== analytics.contextWindow
                      ? ` (${formatCompactTokens(analytics.contextWindow)} win)`
                      : ""}
                  </span>
                </div>

                <div className="flex items-center gap-1.5">
                  {utilizationPct !== null ? (
                    <span className="mr-1 font-mono text-sm font-bold text-[var(--text-primary)] tabular-nums">
                      {utilizationPct.toFixed(1)}%{" "}
                      <span className="font-sans text-[11px] font-normal text-[var(--text-muted)]">
                        已用
                      </span>
                    </span>
                  ) : null}
                  <button
                    type="button"
                    onClick={() => void handlePrune()}
                    disabled={!session.loaded || !isIdle || pruning}
                    title={
                      !session.loaded
                        ? "请先加载会话"
                        : !isIdle
                        ? "运行结束后可清理历史工具输出"
                        : "缓存感知清理旧工具输出 (Prune)"
                    }
                    className="inline-flex items-center gap-1 rounded-lg border border-[var(--border-default)] bg-[var(--bg-surface-subtle)] px-2 py-1 text-[11px] font-medium text-[var(--text-primary)] transition hover:bg-[var(--bg-surface-hover)] disabled:opacity-40"
                  >
                    <Scissors className="h-3 w-3 text-[var(--accent)]" />
                    {pruning ? "清理中..." : "清理"}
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
                        : "锚定式压缩上下文历史 (Compact)"
                    }
                    className="inline-flex items-center gap-1 rounded-lg border border-[var(--border-default)] bg-[var(--bg-surface-subtle)] px-2 py-1 text-[11px] font-medium text-[var(--text-primary)] transition hover:bg-[var(--bg-surface-hover)] disabled:opacity-40"
                  >
                    <Layers className="h-3 w-3 text-[var(--accent)]" />
                    压缩
                  </button>
                </div>
              </div>

              <div className="mt-2.5">
                <SegmentedBar
                  segments={analytics.currentSnapshot.categories.map((c) => ({
                    key: c.key,
                    label: c.label,
                    value: c.tokens,
                    color: c.color,
                  }))}
                  capacity={effectiveCapacity}
                  height={11}
                />
              </div>

              {/* 7-Category 2-column compact legend */}
              <div className="mt-3.5 grid grid-cols-2 gap-x-6 gap-y-2 text-xs">
                {analytics.currentSnapshot.categories.map((cat) => (
                  <div key={cat.key} className="flex items-center justify-between gap-2">
                    <span className="inline-flex min-w-0 items-center gap-1.5 text-[var(--text-primary)]">
                      <span
                        className="h-2 w-2 shrink-0 rounded-xs"
                        style={{ backgroundColor: cat.color }}
                      />
                      <span className="truncate">{cat.label}</span>
                    </span>
                    <span className="shrink-0 font-mono text-[11px] text-[var(--text-secondary)] tabular-nums">
                      ≈{formatCompactTokens(cat.tokens)}{" "}
                      <span className="text-[var(--text-muted)]">{formatShortPct(cat.share)}</span>
                    </span>
                  </div>
                ))}
              </div>

              {/* Collapsible One-Click Compact Form */}
              {compactOpen ? (
                <div className="mt-3.5 flex flex-col gap-2 rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)] p-3">
                  <input
                    type="text"
                    value={compactInstructions}
                    disabled={compacting}
                    onChange={(e) => setCompactInstructions(e.target.value)}
                    placeholder="可选压缩偏好指令（留空则由模型自动生成结构化检查点摘要）"
                    className="w-full rounded-lg border border-[var(--border-default)] bg-[var(--bg-input)] px-2.5 py-1.5 text-xs text-[var(--text-primary)] placeholder-[var(--text-muted)] focus:border-[var(--accent)] focus:outline-none"
                  />
                  <div className="flex items-center justify-end gap-2">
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
                      {compacting ? "正在压缩..." : "确认压缩"}
                    </button>
                  </div>
                </div>
              ) : null}
            </section>

            {/* Card 5: 上下文趋势 */}
            <section
              className="flex flex-1 flex-col rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4"
              style={{ boxShadow: "var(--shadow-xs)" }}
            >
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-2">
                  <BarChart3 className="h-4 w-4 text-[var(--text-secondary)]" />
                  <h3 className="text-[13px] font-semibold text-[var(--text-primary)]">
                    上下文趋势
                  </h3>
                </div>

                {/* Controls matching dsh-context */}
                <div className="flex flex-wrap items-center gap-1.5 text-[11px]">
                  <button
                    type="button"
                    onClick={() => setTrendDna((v) => !v)}
                    className={`rounded-md border px-2 py-0.5 font-medium transition ${
                      trendDna
                        ? "border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--accent-text)]"
                        : "border-[var(--border-default)] bg-[var(--bg-surface-subtle)] text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
                    }`}
                  >
                    DNA 模式
                  </button>

                  <button
                    type="button"
                    onClick={() => setTrendShowLatency((v) => !v)}
                    className={`rounded-md border px-2 py-0.5 font-medium transition ${
                      trendShowLatency
                        ? "border-[var(--accent-border)] bg-[var(--accent)] text-[var(--accent-fg)]"
                        : "border-[var(--border-default)] bg-[var(--bg-surface-subtle)] text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
                    }`}
                  >
                    耗时
                  </button>

                  <div className="flex items-center rounded-md border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)] p-0.5">
                    <button
                      type="button"
                      onClick={() => setTrendScale("auto")}
                      className={`rounded px-1.5 py-0.5 transition ${
                        trendScale === "auto"
                          ? "bg-[var(--bg-surface)] font-medium text-[var(--text-primary)]"
                          : "text-[var(--text-muted)] hover:text-[var(--text-primary)]"
                      }`}
                    >
                      自适应
                    </button>
                    <button
                      type="button"
                      onClick={() => setTrendScale("overview")}
                      className={`rounded px-1.5 py-0.5 transition ${
                        trendScale === "overview"
                          ? "bg-[var(--bg-surface)] font-medium text-[var(--text-primary)]"
                          : "text-[var(--text-muted)] hover:text-[var(--text-primary)]"
                      }`}
                    >
                      总览
                    </button>
                  </div>

                  <div className="flex items-center rounded-md border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)] p-0.5">
                    <button
                      type="button"
                      onClick={() => setTrendGranularity("step")}
                      className={`rounded px-1.5 py-0.5 transition ${
                        trendGranularity === "step"
                          ? "bg-[var(--accent)] font-medium text-[var(--accent-fg)]"
                          : "text-[var(--text-muted)] hover:text-[var(--text-primary)]"
                      }`}
                    >
                      步骤
                    </button>
                    <button
                      type="button"
                      onClick={() => setTrendGranularity("run")}
                      className={`rounded px-1.5 py-0.5 transition ${
                        trendGranularity === "run"
                          ? "bg-[var(--accent)] font-medium text-[var(--accent-fg)]"
                          : "text-[var(--text-muted)] hover:text-[var(--text-primary)]"
                      }`}
                    >
                      轮次
                    </button>
                  </div>

                  <div className="flex items-center rounded-md border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)] p-0.5">
                    <button
                      type="button"
                      onClick={() => setTrendValueMode("cumulative")}
                      className={`rounded px-1.5 py-0.5 transition ${
                        trendValueMode === "cumulative"
                          ? "bg-[var(--accent)] font-medium text-[var(--accent-fg)]"
                          : "text-[var(--text-muted)] hover:text-[var(--text-primary)]"
                      }`}
                    >
                      全量
                    </button>
                    <button
                      type="button"
                      onClick={() => setTrendValueMode("delta")}
                      className={`rounded px-1.5 py-0.5 transition ${
                        trendValueMode === "delta"
                          ? "bg-[var(--accent)] font-medium text-[var(--accent-fg)]"
                          : "text-[var(--text-muted)] hover:text-[var(--text-primary)]"
                      }`}
                    >
                      增量
                    </button>
                  </div>
                </div>
              </div>

              <div className="mt-3">
                <ContextTrendChart
                  points={trendPoints}
                  contextWindow={analytics.contextWindow}
                  scaleMode={trendScale}
                  valueMode={trendValueMode}
                  showLatency={trendShowLatency}
                  dnaMode={trendDna}
                  selectedStepIndex={
                    selectedBrowserStep === "current" ? null : selectedBrowserStep
                  }
                  onSelectStep={handleSelectStepFromChart}
                />
              </div>

              <div className="mt-auto flex items-center justify-between border-t border-[var(--border-subtle)] pt-2.5 text-xs text-[var(--text-secondary)]">
                <span>
                  {latestStep
                    ? `第 ${latestStep.runIndex} 轮 · 第 ${latestStep.step.stepIndex} 步（共 ${analytics.orderedSteps.length} 步）`
                    : "尚无已完成步骤"}
                </span>
                <span className="font-mono text-[11px] text-[var(--text-muted)] tabular-nums">
                  {formatClockTime(analytics.lastActivityTime)}
                </span>
              </div>
            </section>
          </div>

          {/* Right Column: Card 6 上下文浏览器 */}
          <div className="min-h-[520px]">
            <ContextBrowserCard
              analytics={analytics}
              selectedStep={selectedBrowserStep}
              onSelectStep={setSelectedBrowserStep}
            />
          </div>
        </div>
      </div>
    </div>
  );
}
