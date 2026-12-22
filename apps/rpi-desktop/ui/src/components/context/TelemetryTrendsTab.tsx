import {
  Activity,
  BarChart3,
  Clock,
  Cpu,
  ExternalLink,
  GitBranch,
  Terminal,
  Wrench,
} from "lucide-react";
import { useState } from "react";
import {
  BLOCK_COLORS,
  formatClockTime,
  formatCompactTokens,
  formatDurationMs,
  formatPct,
  type InspectorAnalytics,
} from "../../analytics/contextMetrics";
import { useDesktopStore } from "../../store";
import {
  DonutChart,
  StepDurationStrip,
  StepTelemetryChart,
  type DonutSlice,
  type TelemetryGranularity,
  type TelemetryScaleMode,
  type TelemetryValueMode,
} from "./Charts";

interface TelemetryTrendsTabProps {
  analytics: InspectorAnalytics;
  selectedStepIndex: number | null;
  onSelectStep: (globalStepIndex: number) => void;
}

export function TelemetryTrendsTab({
  analytics,
  selectedStepIndex,
  onSelectStep,
}: TelemetryTrendsTabProps) {
  const jumpToTreeNode = useDesktopStore((s) => s.jumpToTreeNode);
  const jumpToChatItem = useDesktopStore((s) => s.jumpToChatItem);

  const [hoveredUsageSlice, setHoveredUsageSlice] = useState<string | null>(null);
  const [granularity, setGranularity] = useState<TelemetryGranularity>("step");
  const [valueMode, setValueMode] = useState<TelemetryValueMode>("total");
  const [scaleMode, setScaleMode] = useState<TelemetryScaleMode>("auto");
  const [showLatency, setShowLatency] = useState(true);

  const u = analytics.cumulativeUsage;
  const usageDenom = Math.max(
    1,
    u.cacheReadTokens + u.cacheWriteTokens + u.uncachedInputTokens + u.visibleOutputTokens + u.reasoningTokens
  );

  const usageSlices: DonutSlice[] = [
    {
      key: "cache_read",
      label: "缓存读取 (Cache Read)",
      value: u.cacheReadTokens,
      share: u.cacheReadTokens / usageDenom,
      color: BLOCK_COLORS.cacheRead,
    },
    {
      key: "cache_write",
      label: "缓存写入 (Cache Write)",
      value: u.cacheWriteTokens,
      share: u.cacheWriteTokens / usageDenom,
      color: BLOCK_COLORS.cacheWrite,
    },
    {
      key: "uncached_input",
      label: "未命中输入 (Uncached)",
      value: u.uncachedInputTokens,
      share: u.uncachedInputTokens / usageDenom,
      color: BLOCK_COLORS.uncachedInput,
    },
    {
      key: "output_text",
      label: "可见输出 (Output)",
      value: u.visibleOutputTokens,
      share: u.visibleOutputTokens / usageDenom,
      color: BLOCK_COLORS.outputText,
    },
    {
      key: "reasoning_out",
      label: "思考输出 (Reasoning)",
      value: u.reasoningTokens,
      share: u.reasoningTokens / usageDenom,
      color: BLOCK_COLORS.reasoningOutput,
    },
  ];

  const activeStep =
    selectedStepIndex !== null
      ? analytics.orderedSteps.find((s) => s.globalStepIndex === selectedStepIndex) ?? null
      : analytics.orderedSteps[analytics.orderedSteps.length - 1] ?? null;

  return (
    <div className="flex flex-col gap-3.5">
      {/* Row 1: Cumulative Billable Usage (Left) + Timing & Waterfall (Right) */}
      <div className="grid grid-cols-1 gap-3.5 lg:grid-cols-2">
        {/* Cumulative Token & Cache Efficiency */}
        <section
          className="rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4"
          style={{ boxShadow: "var(--shadow-xs)" }}
        >
          <div className="flex items-center justify-between gap-2">
            <div className="flex items-center gap-2">
              <Cpu className="h-4 w-4 text-[var(--text-secondary)]" />
              <h3 className="text-[13px] font-semibold text-[var(--text-primary)]">
                会话累计用量与缓存效率
              </h3>
            </div>
            <span className="font-mono text-xs text-[var(--text-secondary)] tabular-nums">
              {u.cumulativeCacheHitRate !== null
                ? `累计缓存命中 ${(u.cumulativeCacheHitRate * 100).toFixed(1)}%`
                : "缓存命中 —"}
            </span>
          </div>

          <div className="mt-4 flex flex-col items-center gap-5 sm:flex-row">
            <DonutChart
              slices={usageSlices}
              centerValue={formatCompactTokens(u.totalTokens)}
              centerLabel="累计总计"
              hoveredKey={hoveredUsageSlice}
              onHover={setHoveredUsageSlice}
            />

            <div className="w-full flex-1 space-y-1.5">
              {usageSlices.map((slice) => (
                <div
                  key={slice.key}
                  onMouseEnter={() => setHoveredUsageSlice(slice.key)}
                  onMouseLeave={() => setHoveredUsageSlice(null)}
                  className={`flex items-center justify-between gap-2 rounded-md px-1.5 py-0.5 text-xs transition ${
                    hoveredUsageSlice === slice.key ? "bg-[var(--bg-surface-hover)]" : ""
                  }`}
                >
                  <span className="inline-flex min-w-0 items-center gap-1.5 text-[var(--text-primary)]">
                    <span className="h-2.5 w-2.5 shrink-0 rounded-xs" style={{ backgroundColor: slice.color }} />
                    <span className="truncate">{slice.label}</span>
                  </span>
                  <span className="shrink-0 font-mono text-[11px] tabular-nums">
                    <span className="font-semibold text-[var(--text-primary)]">
                      {formatCompactTokens(slice.value)}
                    </span>
                    <span className="ml-1.5 text-[var(--text-muted)]">{formatPct(slice.share)}</span>
                  </span>
                </div>
              ))}
              <div className="mt-2 flex flex-wrap items-center gap-x-4 border-t border-[var(--border-subtle)] pt-2 font-mono text-[10.5px] text-[var(--text-muted)] tabular-nums">
                <span>步均输入 {formatCompactTokens(u.avgInputPerStep)}</span>
                <span>步均输出 {formatCompactTokens(u.avgOutputPerStep)}</span>
              </div>
            </div>
          </div>
        </section>

        {/* Honest Step Timing & Throughput */}
        <section
          className="rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4"
          style={{ boxShadow: "var(--shadow-xs)" }}
        >
          <div className="flex items-center justify-between gap-2">
            <div className="flex items-center gap-2">
              <Clock className="h-4 w-4 text-[var(--text-secondary)]" />
              <h3 className="text-[13px] font-semibold text-[var(--text-primary)]">
                步骤耗时与吞吐
              </h3>
            </div>
            <span className="font-mono text-xs text-[var(--text-secondary)] tabular-nums">
              {analytics.timing.outputTokensPerSec !== null
                ? `${analytics.timing.outputTokensPerSec} tok/s`
                : "— tok/s"}
            </span>
          </div>

          <div className="mt-3.5 grid grid-cols-2 gap-2.5 sm:grid-cols-4">
            <div className="rounded-xl bg-[var(--bg-surface-subtle)] px-3 py-2">
              <div className="text-[10px] text-[var(--text-muted)]">总活跃时长</div>
              <div className="mt-0.5 font-mono text-sm font-bold text-[var(--text-primary)] tabular-nums">
                {formatDurationMs(analytics.timing.activeDurationMs)}
              </div>
            </div>
            <div className="rounded-xl bg-[var(--bg-surface-subtle)] px-3 py-2">
              <div className="text-[10px] text-[var(--text-muted)]">单步平均</div>
              <div className="mt-0.5 font-mono text-sm font-bold text-[var(--text-primary)] tabular-nums">
                {formatDurationMs(analytics.timing.avgStepMs)}
              </div>
            </div>
            <div className="rounded-xl bg-[var(--bg-surface-subtle)] px-3 py-2">
              <div className="text-[10px] text-[var(--text-muted)]">最慢单步</div>
              <div className="mt-0.5 font-mono text-sm font-bold text-[var(--text-primary)] tabular-nums">
                {formatDurationMs(analytics.timing.maxStepMs)}
              </div>
            </div>
            <div className="rounded-xl bg-[var(--bg-surface-subtle)] px-3 py-2">
              <div className="text-[10px] text-[var(--text-muted)]">瞬态重试</div>
              <div
                className="mt-0.5 font-mono text-sm font-bold tabular-nums"
                style={{
                  color:
                    analytics.timing.totalRetries > 0
                      ? "var(--warning-text)"
                      : "var(--text-primary)",
                }}
              >
                {analytics.timing.totalRetries}
              </div>
            </div>
          </div>

          <StepDurationStrip
            steps={analytics.orderedSteps}
            totalMs={analytics.timing.activeDurationMs}
            selectedStepIndex={activeStep?.globalStepIndex ?? null}
            onSelectStep={onSelectStep}
          />
        </section>
      </div>

      {/* Row 2: Dual-Axis Step/Run Trend Chart + Interactive Step Detail Strip */}
      <section
        className="rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4"
        style={{ boxShadow: "var(--shadow-xs)" }}
      >
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-2">
            <BarChart3 className="h-4 w-4 text-[var(--text-secondary)]" />
            <h3 className="text-[13px] font-semibold text-[var(--text-primary)]">
              上下文演进与缓存命中趋势
            </h3>
          </div>

          <div className="flex flex-wrap items-center gap-1.5 text-[11px]">
            <button
              type="button"
              onClick={() => setShowLatency((v) => !v)}
              className={`rounded-md border px-2 py-0.5 font-medium transition ${
                showLatency
                  ? "border-[var(--accent-border)] bg-[var(--accent)] text-[var(--accent-fg)]"
                  : "border-[var(--border-default)] bg-[var(--bg-surface-subtle)] text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
              }`}
            >
              耗时折线
            </button>

            <div className="flex items-center rounded-md border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)] p-0.5">
              <button
                type="button"
                onClick={() => setScaleMode("auto")}
                className={`rounded px-1.5 py-0.5 transition ${
                  scaleMode === "auto"
                    ? "bg-[var(--bg-surface)] font-medium text-[var(--text-primary)]"
                    : "text-[var(--text-muted)] hover:text-[var(--text-primary)]"
                }`}
              >
                自适应
              </button>
              <button
                type="button"
                onClick={() => setScaleMode("window")}
                disabled={!analytics.budget?.contextWindow}
                className={`rounded px-1.5 py-0.5 transition disabled:opacity-40 ${
                  scaleMode === "window"
                    ? "bg-[var(--bg-surface)] font-medium text-[var(--text-primary)]"
                    : "text-[var(--text-muted)] hover:text-[var(--text-primary)]"
                }`}
              >
                对齐窗口
              </button>
            </div>

            <div className="flex items-center rounded-md border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)] p-0.5">
              <button
                type="button"
                onClick={() => setGranularity("step")}
                className={`rounded px-1.5 py-0.5 transition ${
                  granularity === "step"
                    ? "bg-[var(--accent)] font-medium text-[var(--accent-fg)]"
                    : "text-[var(--text-muted)] hover:text-[var(--text-primary)]"
                }`}
              >
                按步 (Step)
              </button>
              <button
                type="button"
                onClick={() => setGranularity("run")}
                className={`rounded px-1.5 py-0.5 transition ${
                  granularity === "run"
                    ? "bg-[var(--accent)] font-medium text-[var(--accent-fg)]"
                    : "text-[var(--text-muted)] hover:text-[var(--text-primary)]"
                }`}
              >
                按轮 (Run)
              </button>
            </div>

            <div className="flex items-center rounded-md border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)] p-0.5">
              <button
                type="button"
                onClick={() => setValueMode("total")}
                className={`rounded px-1.5 py-0.5 transition ${
                  valueMode === "total"
                    ? "bg-[var(--accent)] font-medium text-[var(--accent-fg)]"
                    : "text-[var(--text-muted)] hover:text-[var(--text-primary)]"
                }`}
              >
                全量
              </button>
              <button
                type="button"
                onClick={() => setValueMode("delta")}
                className={`rounded px-1.5 py-0.5 transition ${
                  valueMode === "delta"
                    ? "bg-[var(--accent)] font-medium text-[var(--accent-fg)]"
                    : "text-[var(--text-muted)] hover:text-[var(--text-primary)]"
                }`}
              >
                单步增量
              </button>
            </div>
          </div>
        </div>

        <div className="mt-3">
          <StepTelemetryChart
            steps={analytics.orderedSteps}
            runs={analytics.runPoints}
            granularity={granularity}
            valueMode={valueMode}
            scaleMode={scaleMode}
            showLatency={showLatency}
            contextWindow={analytics.budget?.contextWindow ?? null}
            selectedStepIndex={activeStep?.globalStepIndex ?? null}
            onSelectStep={onSelectStep}
          />
        </div>

        {/* Selected Step Detail Strip */}
        {activeStep ? (
          <div className="mt-3 rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)]/70 p-3 text-xs">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex flex-wrap items-center gap-2 font-mono">
                <span className="rounded bg-[var(--accent-soft)] px-1.5 py-0.5 text-[11px] font-semibold text-[var(--accent-text)]">
                  R{activeStep.runIndex} · S{activeStep.step.stepIndex}
                </span>
                <span className="text-[11px] text-[var(--text-primary)]">{activeStep.step.modelId}</span>
                <span className="rounded bg-[var(--bg-surface)] px-1.5 py-0.5 text-[10px] text-[var(--text-secondary)]">
                  {activeStep.step.finishReason ?? activeStep.step.status}
                </span>
                {activeStep.step.retryCount > 0 ? (
                  <span className="rounded bg-[var(--warning-bg)] px-1.5 py-0.5 text-[10px] text-[var(--warning-text)]">
                    retries: {activeStep.step.retryCount}
                  </span>
                ) : null}
              </div>

              <div className="flex items-center gap-2 font-mono text-[11px] text-[var(--text-muted)] tabular-nums">
                <span>{formatClockTime(activeStep.step.completedAt ?? activeStep.step.startedAt)}</span>
                <span>·</span>
                <span className="font-semibold text-[var(--text-primary)]">
                  {formatDurationMs(activeStep.durationMs)}
                </span>
                {activeStep.step.modelDurationMs !== null &&
                activeStep.step.modelDurationMs !== undefined ? (
                  <span className="text-[10px]">
                    (模型 {formatDurationMs(activeStep.step.modelDurationMs)}
                    {activeStep.step.toolDurationMs !== null &&
                    activeStep.step.toolDurationMs !== undefined
                      ? ` / 工具 ${formatDurationMs(activeStep.step.toolDurationMs)}`
                      : ""}
                    )
                  </span>
                ) : null}
              </div>
            </div>

            <div className="mt-2 flex flex-wrap items-center gap-x-4 gap-y-1 font-mono text-[11px] text-[var(--text-secondary)] tabular-nums">
              <span>input {formatCompactTokens(activeStep.inputTokens)}</span>
              <span style={{ color: BLOCK_COLORS.cacheRead }}>
                cacheRead {formatCompactTokens(activeStep.cacheReadTokens)}
                {activeStep.cacheHitRate !== null ? ` (${formatPct(activeStep.cacheHitRate)})` : ""}
              </span>
              {activeStep.cacheWriteTokens > 0 ? (
                <span style={{ color: BLOCK_COLORS.cacheWrite }}>
                  cacheWrite {formatCompactTokens(activeStep.cacheWriteTokens)}
                </span>
              ) : null}
              <span>output {formatCompactTokens(activeStep.outputTokens)}</span>
              {activeStep.reasoningTokens > 0 ? (
                <span>reasoning {formatCompactTokens(activeStep.reasoningTokens)}</span>
              ) : null}
            </div>

            {activeStep.step.context ? (
              <div className="mt-1.5 flex flex-wrap items-center gap-x-3 gap-y-1 font-mono text-[10.5px] text-[var(--text-muted)] tabular-nums">
                <span>
                  prefix{" "}
                  <strong className="text-[var(--text-secondary)]">
                    {activeStep.step.context.prefixHash.slice(0, 15)}
                  </strong>
                </span>
                <span>sys {formatCompactTokens(activeStep.step.context.breakdown.system)}</span>
                <span>tools {formatCompactTokens(activeStep.step.context.breakdown.tools)}</span>
                <span>history {formatCompactTokens(activeStep.step.context.breakdown.history)}</span>
                <span>({activeStep.step.context.budgetSource})</span>
              </div>
            ) : null}

            {activeStep.items.length > 0 ? (
              <div className="mt-2 flex flex-wrap items-center gap-1.5 border-t border-[var(--border-subtle)] pt-2">
                <span className="text-[10.5px] text-[var(--text-muted)]">步内产物:</span>
                {activeStep.items.slice(0, 8).map((it) => (
                  <span
                    key={it.id}
                    className="inline-flex items-center gap-1 rounded-md border border-[var(--border-subtle)] bg-[var(--bg-surface)] px-2 py-0.5 font-mono text-[10px] text-[var(--text-primary)]"
                  >
                    <span>{it.type === "tool_call" ? it.toolName : it.type}</span>
                    <button
                      type="button"
                      onClick={() => jumpToTreeNode(it.id)}
                      title="在 Tree 中定位"
                      className="text-[var(--text-muted)] hover:text-[var(--accent-text)]"
                    >
                      <GitBranch className="h-2.5 w-2.5" />
                    </button>
                    <button
                      type="button"
                      onClick={() => jumpToChatItem(it.id)}
                      title="跳回对话"
                      className="text-[var(--text-muted)] hover:text-[var(--accent-text)]"
                    >
                      <ExternalLink className="h-2.5 w-2.5" />
                    </button>
                  </span>
                ))}
                {activeStep.items.length > 8 ? (
                  <span className="text-[10.5px] text-[var(--text-muted)]">
                    +{activeStep.items.length - 8}
                  </span>
                ) : null}
              </div>
            ) : null}
          </div>
        ) : null}
      </section>

      {/* Row 3: Tool & Shell Activity Breakdown */}
      <div className="grid grid-cols-1 gap-3.5 md:grid-cols-3">
        <section className="rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4">
          <div className="flex items-center justify-between text-xs">
            <span className="inline-flex items-center gap-1.5 font-semibold text-[var(--text-primary)]">
              <Activity className="h-3.5 w-3.5 text-[var(--text-secondary)]" />
              会话活动
            </span>
            <span className="font-mono text-[11px] text-[var(--text-muted)] tabular-nums">
              {analytics.activity.runCount}R · {analytics.activity.stepCount}S
            </span>
          </div>
          <div className="mt-3 grid grid-cols-2 gap-2 text-xs">
            <div className="rounded-lg bg-[var(--bg-surface-subtle)] px-2.5 py-1.5">
              <div className="text-[10px] text-[var(--text-muted)]">用户消息</div>
              <div className="font-mono font-semibold text-[var(--text-primary)] tabular-nums">
                {analytics.activity.userMessagesCount}
              </div>
            </div>
            <div className="rounded-lg bg-[var(--bg-surface-subtle)] px-2.5 py-1.5">
              <div className="text-[10px] text-[var(--text-muted)]">最终回复</div>
              <div className="font-mono font-semibold text-[var(--text-primary)] tabular-nums">
                {analytics.activity.assistantRepliesCount}
              </div>
            </div>
            <div className="rounded-lg bg-[var(--bg-surface-subtle)] px-2.5 py-1.5">
              <div className="text-[10px] text-[var(--text-muted)]">文件读 / 写</div>
              <div className="font-mono font-semibold text-[var(--text-primary)] tabular-nums">
                {analytics.activity.fileReadsCount} / {analytics.activity.fileWritesCount}
              </div>
            </div>
            <div className="rounded-lg bg-[var(--bg-surface-subtle)] px-2.5 py-1.5">
              <div className="text-[10px] text-[var(--text-muted)]">分叉 / 图片</div>
              <div className="font-mono font-semibold text-[var(--text-primary)] tabular-nums">
                {analytics.activity.branchesCount} / {analytics.activity.imagesCount}
              </div>
            </div>
          </div>
        </section>

        <section className="rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4">
          <div className="flex items-center justify-between text-xs">
            <span className="inline-flex items-center gap-1.5 font-semibold text-[var(--text-primary)]">
              <Wrench className="h-3.5 w-3.5 text-[var(--text-secondary)]" />
              工具调用分布
            </span>
            <span className="font-mono text-[11px] font-semibold text-[var(--text-primary)] tabular-nums">
              {analytics.activity.toolCallsTotal}
            </span>
          </div>
          <div className="mt-3 flex flex-wrap gap-1.5">
            {analytics.activity.toolBreakdown.length === 0 ? (
              <span className="text-xs text-[var(--text-muted)]">暂无工具调用</span>
            ) : (
              analytics.activity.toolBreakdown.slice(0, 10).map((t) => (
                <span
                  key={t.name}
                  className="inline-flex items-center gap-1.5 rounded-lg bg-[var(--bg-surface-subtle)] px-2 py-1 font-mono text-[11px] text-[var(--text-primary)]"
                >
                  <span className="h-2 w-2 rounded-xs" style={{ backgroundColor: t.color }} />
                  <span>{t.name}</span>
                  <strong className="tabular-nums">{t.count}</strong>
                </span>
              ))
            )}
          </div>
        </section>

        <section className="rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4">
          <div className="flex items-center justify-between text-xs">
            <span className="inline-flex items-center gap-1.5 font-semibold text-[var(--text-primary)]">
              <Terminal className="h-3.5 w-3.5 text-[var(--text-secondary)]" />
              Shell 命令频次
            </span>
            <span className="font-mono text-[11px] font-semibold text-[var(--text-primary)] tabular-nums">
              {analytics.activity.shellExecTotal}
            </span>
          </div>
          <div className="mt-3 flex flex-wrap gap-1.5">
            {analytics.activity.shellCommands.length === 0 ? (
              <span className="text-xs text-[var(--text-muted)]">暂无 Shell 命令</span>
            ) : (
              analytics.activity.shellCommands.slice(0, 10).map((cmd) => (
                <span
                  key={cmd.name}
                  className="inline-flex items-center gap-1.5 rounded-lg bg-[var(--bg-surface-subtle)] px-2 py-1 font-mono text-[11px] text-[var(--text-primary)]"
                >
                  <span className="h-2 w-2 rounded-xs" style={{ backgroundColor: cmd.color }} />
                  <span>{cmd.name}</span>
                  <strong className="tabular-nums">{cmd.count}</strong>
                </span>
              ))
            )}
          </div>
        </section>
      </div>
    </div>
  );
}
