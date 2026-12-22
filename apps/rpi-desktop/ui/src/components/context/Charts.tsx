import { useMemo, useState } from "react";
import {
  BLOCK_COLORS,
  formatCompactTokens,
  formatDurationMs,
  formatPct,
  type FourBlockKey,
  type FourBlockSummary,
  type OrderedStep,
  type RunTelemetryPoint,
} from "../../analytics/contextMetrics";
import type { ContextBudgetView } from "../../protocol/types";

// =============================================================================
// 1. Responsive SVG Donut Chart
// =============================================================================

export interface DonutSlice {
  key: string;
  label: string;
  value: number;
  share: number;
  color: string;
  sublabel?: string;
}

interface DonutChartProps {
  slices: DonutSlice[];
  centerValue: string;
  centerLabel: string;
  size?: number;
  thickness?: number;
  hoveredKey?: string | null;
  onHover?: (key: string | null) => void;
}

export function DonutChart({
  slices,
  centerValue,
  centerLabel,
  size = 116,
  thickness = 15,
  hoveredKey,
  onHover,
}: DonutChartProps) {
  const radius = (size - thickness) / 2;
  const circumference = 2 * Math.PI * radius;
  const cx = size / 2;
  const cy = size / 2;

  const nonZero = slices.filter((s) => s.value > 0);
  const total = nonZero.reduce((sum, s) => sum + s.value, 0);

  let cumulative = 0;
  const arcs = nonZero.map((slice) => {
    const ratio = total > 0 ? slice.value / total : 0;
    const rawLen = ratio * circumference;
    const gap = nonZero.length > 1 ? Math.min(2, rawLen * 0.2) : 0;
    const dashLen = Math.max(1.5, rawLen - gap);
    const offset = -cumulative * circumference;
    cumulative += ratio;
    return { slice, dashLen, offset };
  });

  const activeSlice = hoveredKey ? nonZero.find((s) => s.key === hoveredKey) : null;

  return (
    <div className="relative shrink-0" style={{ width: size, height: size }}>
      <svg width={size} height={size} viewBox={`0 0 ${size} ${size}`} className="-rotate-90">
        <circle
          cx={cx}
          cy={cy}
          r={radius}
          fill="none"
          stroke="var(--bg-surface-hover)"
          strokeWidth={thickness}
        />
        {arcs.map(({ slice, dashLen, offset }) => {
          const isHovered = hoveredKey === slice.key;
          const isDimmed = hoveredKey !== null && hoveredKey !== undefined && !isHovered;
          return (
            <circle
              key={slice.key}
              cx={cx}
              cy={cy}
              r={radius}
              fill="none"
              stroke={slice.color}
              strokeWidth={isHovered ? thickness + 2.5 : thickness}
              strokeDasharray={`${dashLen} ${circumference}`}
              strokeDashoffset={offset}
              strokeLinecap="butt"
              opacity={isDimmed ? 0.35 : 1}
              className="cursor-pointer transition-all duration-150"
              onMouseEnter={() => onHover?.(slice.key)}
              onMouseLeave={() => onHover?.(null)}
            />
          );
        })}
      </svg>
      <div className="pointer-events-none absolute inset-0 flex flex-col items-center justify-center px-2 text-center">
        <span className="truncate font-mono text-[15px] font-bold tracking-tight text-[var(--text-primary)] tabular-nums">
          {activeSlice ? formatPct(activeSlice.share) : centerValue}
        </span>
        <span className="mt-0.5 truncate text-[10px] text-[var(--text-muted)]">
          {activeSlice ? activeSlice.label : centerLabel}
        </span>
      </div>
    </div>
  );
}

// =============================================================================
// 2. rpi Budget Watermark Bar (4-Block + Safety Reserve + Max Output + Prune/Compact Ticks)
// =============================================================================

interface BudgetWatermarkBarProps {
  fourBlocks: FourBlockSummary[];
  budget: ContextBudgetView | null;
  hoveredBlock?: FourBlockKey | null;
  onHoverBlock?: (key: FourBlockKey | null) => void;
  onSelectBlock?: (key: FourBlockKey) => void;
}

export function BudgetWatermarkBar({
  fourBlocks,
  budget,
  hoveredBlock,
  onHoverBlock,
  onSelectBlock,
}: BudgetWatermarkBarProps) {
  const contextWindow = budget?.contextWindow ?? null;
  const maxOutput = budget?.maxOutputTokens ?? 0;
  const safetyReserve = budget?.safetyReserveTokens ?? 0;
  const pruneAt = budget?.pruneAtTokens ?? null;
  const compactAt = budget?.compactAtTokens ?? null;

  const inputTotal = fourBlocks.reduce((s, b) => s + b.tokens, 0);
  const denom = contextWindow && contextWindow > 0 ? contextWindow : Math.max(1, inputTotal);

  const reservePct = contextWindow && contextWindow > 0 ? ((safetyReserve + maxOutput) / denom) * 100 : 0;
  const prunePct = contextWindow && pruneAt ? Math.min(99, (pruneAt / denom) * 100) : null;
  const compactPct = contextWindow && compactAt ? Math.min(99, (compactAt / denom) * 100) : null;

  return (
    <div className="w-full">
      {/* Main Watermark Track */}
      <div className="relative h-3.5 w-full overflow-hidden rounded-full bg-[var(--bg-surface-hover)]">
        {/* 4-Block Input Segments */}
        <div className="flex h-full w-full">
          {fourBlocks.map((blk) => {
            if (blk.tokens <= 0) return null;
            const widthPct = Math.min(100, (blk.tokens / denom) * 100);
            const isDimmed = hoveredBlock !== null && hoveredBlock !== undefined && hoveredBlock !== blk.key;
            return (
              <button
                key={blk.key}
                type="button"
                onClick={() => onSelectBlock?.(blk.key)}
                onMouseEnter={() => onHoverBlock?.(blk.key)}
                onMouseLeave={() => onHoverBlock?.(null)}
                title={`${blk.label}: ${formatCompactTokens(blk.tokens)} tok (${formatPct(blk.share)})${blk.cacheBreakpoint ? " · Cache Breakpoint" : ""}`}
                className="h-full transition-opacity duration-150 focus:outline-none"
                style={{
                  width: `${Math.max(widthPct, 0.5)}%`,
                  backgroundColor: blk.color,
                  opacity: isDimmed ? 0.35 : 1,
                }}
              />
            );
          })}
        </div>

        {/* Right-End Reserved Zone (Safety Reserve + Max Output) */}
        {reservePct > 0 ? (
          <div
            title={`硬预留区：Safety Reserve ${formatCompactTokens(safetyReserve)} + Max Output ${formatCompactTokens(maxOutput)}`}
            className="pointer-events-none absolute top-0 right-0 h-full border-l border-[var(--border-default)]"
            style={{
              width: `${Math.min(50, reservePct)}%`,
              backgroundImage:
                "repeating-linear-gradient(-45deg, transparent, transparent 3px, rgba(148,163,184,0.22) 3px, rgba(148,163,184,0.22) 6px)",
            }}
          />
        ) : null}

        {/* Prune Watermark Tick */}
        {prunePct !== null ? (
          <div
            title={`自动 Prune 水位：${formatCompactTokens(pruneAt)} tok`}
            className="pointer-events-none absolute top-0 bottom-0 w-[2px]"
            style={{
              left: `${prunePct}%`,
              backgroundColor: "#f59e0b",
            }}
          />
        ) : null}

        {/* Compact Watermark Tick */}
        {compactPct !== null ? (
          <div
            title={`自动 Compact 水位：${formatCompactTokens(compactAt)} tok`}
            className="pointer-events-none absolute top-0 bottom-0 w-[2px]"
            style={{
              left: `${compactPct}%`,
              backgroundColor: "#ef4444",
            }}
          />
        ) : null}
      </div>

      {/* Subtle Scale Legend under the bar */}
      <div className="mt-1.5 flex flex-wrap items-center justify-between gap-2 text-[10.5px] text-[var(--text-muted)]">
        <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
          {fourBlocks.map((blk) => (
            <button
              key={blk.key}
              type="button"
              onClick={() => onSelectBlock?.(blk.key)}
              onMouseEnter={() => onHoverBlock?.(blk.key)}
              onMouseLeave={() => onHoverBlock?.(null)}
              className="inline-flex items-center gap-1 transition hover:text-[var(--text-primary)]"
            >
              <span className="h-2 w-2 rounded-xs" style={{ backgroundColor: blk.color }} />
              <span>{blk.label.replace(/^\d+\.\s*/, "")}</span>
              <span className="font-mono tabular-nums text-[var(--text-secondary)]">
                {formatCompactTokens(blk.tokens)}
              </span>
            </button>
          ))}
        </div>

        {contextWindow ? (
          <div className="flex flex-wrap items-center gap-x-3 gap-y-0.5 font-mono tabular-nums">
            {pruneAt ? (
              <span className="inline-flex items-center gap-1">
                <span className="h-2 w-0.5 bg-[#f59e0b]" />
                Prune {formatCompactTokens(pruneAt)}
              </span>
            ) : null}
            {compactAt ? (
              <span className="inline-flex items-center gap-1">
                <span className="h-2 w-0.5 bg-[#ef4444]" />
                Compact {formatCompactTokens(compactAt)}
              </span>
            ) : null}
            {safetyReserve > 0 || maxOutput > 0 ? (
              <span>
                预留 {formatCompactTokens(safetyReserve + maxOutput)}
              </span>
            ) : null}
          </div>
        ) : (
          <span className="font-mono">未声明模型窗口上限（仅展示输入构成）</span>
        )}
      </div>
    </div>
  );
}

// =============================================================================
// 3. Honest Step/Run Dual-Axis Telemetry Chart (Cache Breakdown + Latency)
// =============================================================================

export type TelemetryGranularity = "step" | "run";
export type TelemetryValueMode = "total" | "delta";
export type TelemetryScaleMode = "auto" | "window";

interface StepTelemetryChartProps {
  steps: OrderedStep[];
  runs: RunTelemetryPoint[];
  granularity: TelemetryGranularity;
  valueMode: TelemetryValueMode;
  scaleMode: TelemetryScaleMode;
  showLatency: boolean;
  contextWindow: number | null;
  selectedStepIndex: number | null;
  onSelectStep: (globalStepIndex: number) => void;
}

interface ChartDatum {
  key: string;
  shortLabel: string;
  fullLabel: string;
  targetStepIndex: number;
  cacheRead: number;
  cacheWrite: number;
  uncachedInput: number;
  totalInput: number;
  outputTokens: number;
  deltaInput: number;
  durationMs: number;
  retryCount: number;
  hasCompaction: boolean;
}

export function StepTelemetryChart({
  steps,
  runs,
  granularity,
  valueMode,
  scaleMode,
  showLatency,
  contextWindow,
  selectedStepIndex,
  onSelectStep,
}: StepTelemetryChartProps) {
  const [hoveredIdx, setHoveredIdx] = useState<number | null>(null);

  const data: ChartDatum[] = useMemo(() => {
    if (granularity === "step") {
      return steps.map((s) => ({
        key: `step:${s.globalStepIndex}`,
        shortLabel: `S${s.globalStepIndex}`,
        fullLabel: `R${s.runIndex} · S${s.step.stepIndex} (Step #${s.globalStepIndex})`,
        targetStepIndex: s.globalStepIndex,
        cacheRead: s.cacheReadTokens,
        cacheWrite: s.cacheWriteTokens,
        uncachedInput: s.uncachedInputTokens,
        totalInput: s.inputTokens,
        outputTokens: s.outputTokens,
        deltaInput: s.deltaInputTokens,
        durationMs: s.durationMs,
        retryCount: s.step.retryCount,
        hasCompaction: s.hasCompaction,
      }));
    }
    return runs.map((r) => ({
      key: `run:${r.runIndex}`,
      shortLabel: `R${r.runIndex}`,
      fullLabel: `Run #${r.runIndex} (${r.stepCount} steps)`,
      targetStepIndex: r.lastGlobalStepIndex,
      cacheRead: r.cacheReadTokens,
      cacheWrite: r.cacheWriteTokens,
      uncachedInput: r.uncachedInputTokens,
      totalInput: r.cacheReadTokens + r.cacheWriteTokens + r.uncachedInputTokens,
      outputTokens: r.outputTokens,
      deltaInput: r.deltaInputTokens,
      durationMs: r.durationMs,
      retryCount: r.retryCount,
      hasCompaction: r.hasCompaction,
    }));
  }, [steps, runs, granularity]);

  if (data.length === 0) {
    return (
      <div className="flex h-48 items-center justify-center rounded-xl border border-dashed border-[var(--border-subtle)] text-xs text-[var(--text-muted)]">
        尚无已完成步骤的遥测数据
      </div>
    );
  }

  const W = 680;
  const H = 215;
  const padL = 46;
  const padR = showLatency ? 42 : 16;
  const padT = 16;
  const padB = 28;
  const plotW = W - padL - padR;
  const plotH = H - padT - padB;

  const maxTokenVal = useMemo(() => {
    if (valueMode === "delta") {
      return Math.max(1000, ...data.map((d) => Math.abs(d.deltaInput))) * 1.15;
    }
    const maxData = Math.max(1000, ...data.map((d) => d.totalInput));
    if (scaleMode === "window" && granularity === "step" && contextWindow && contextWindow > maxData) {
      return contextWindow;
    }
    return maxData * 1.15;
  }, [data, valueMode, scaleMode, granularity, contextWindow]);

  const maxLatencyMs = useMemo(
    () => Math.max(1000, ...data.map((d) => d.durationMs)) * 1.15,
    [data]
  );

  const slotW = plotW / data.length;
  const barW = Math.max(6, Math.min(34, slotW * 0.62));
  const zeroY = valueMode === "delta" ? padT + plotH * 0.55 : padT + plotH;

  const yForToken = (val: number) => {
    if (valueMode === "delta") {
      return zeroY - (val / maxTokenVal) * (plotH * 0.45);
    }
    return padT + plotH - (Math.max(0, val) / maxTokenVal) * plotH;
  };

  const yForLatency = (ms: number) => padT + plotH - (Math.max(0, ms) / maxLatencyMs) * plotH;

  const latencyPath = showLatency
    ? data
        .map((d, i) => {
          const x = padL + i * slotW + slotW / 2;
          const y = yForLatency(d.durationMs);
          return `${i === 0 ? "M" : "L"} ${x.toFixed(1)} ${y.toFixed(1)}`;
        })
        .join(" ")
    : "";

  const hovered = hoveredIdx !== null ? data[hoveredIdx] : null;
  const gridTicks = valueMode === "delta" ? [maxTokenVal, 0, -maxTokenVal] : [maxTokenVal, maxTokenVal * 0.5, 0];

  return (
    <div className="w-full">
      <div className="relative">
        <svg viewBox={`0 0 ${W} ${H}`} className="h-[215px] w-full select-none">
          {/* Horizontal Grid Lines */}
          {gridTicks.map((tick, idx) => {
            const y = yForToken(tick);
            return (
              <g key={idx}>
                <line
                  x1={padL}
                  x2={W - padR}
                  y1={y}
                  y2={y}
                  stroke="var(--border-subtle)"
                  strokeDasharray={tick === 0 ? undefined : "3 3"}
                  strokeWidth={1}
                />
                <text
                  x={padL - 6}
                  y={y + 3}
                  textAnchor="end"
                  fill="var(--text-muted)"
                  fontSize={9.5}
                  fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
                >
                  {tick === 0 ? "0" : formatCompactTokens(tick)}
                </text>
              </g>
            );
          })}

          {/* Right Y Axis (Latency) */}
          {showLatency ? (
            <>
              <text
                x={W - padR + 6}
                y={padT + 4}
                textAnchor="start"
                fill="var(--text-muted)"
                fontSize={9}
                fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
              >
                {formatDurationMs(maxLatencyMs)}
              </text>
              <text
                x={W - padR + 6}
                y={padT + plotH + 3}
                textAnchor="start"
                fill="var(--text-muted)"
                fontSize={9}
                fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
              >
                0s
              </text>
            </>
          ) : null}

          {/* Bars */}
          {data.map((d, i) => {
            const cx = padL + i * slotW + slotW / 2;
            const x = cx - barW / 2;
            const isSelected = selectedStepIndex === d.targetStepIndex;
            const isHovered = hoveredIdx === i;

            if (valueMode === "delta") {
              const yVal = yForToken(d.deltaInput);
              const top = Math.min(zeroY, yVal);
              const h = Math.max(2, Math.abs(yVal - zeroY));
              const fill = d.deltaInput < 0 ? BLOCK_COLORS.cacheRead : BLOCK_COLORS.cacheWrite;
              return (
                <g
                  key={d.key}
                  className="cursor-pointer"
                  onMouseEnter={() => setHoveredIdx(i)}
                  onMouseLeave={() => setHoveredIdx(null)}
                  onClick={() => onSelectStep(d.targetStepIndex)}
                >
                  <rect
                    x={padL + i * slotW}
                    y={padT}
                    width={slotW}
                    height={plotH}
                    fill={isSelected ? "var(--accent-soft)" : isHovered ? "var(--bg-surface-hover)" : "transparent"}
                    opacity={isSelected ? 0.5 : 0.4}
                  />
                  <rect x={x} y={top} width={barW} height={h} rx={2.5} fill={fill} opacity={0.9} />
                </g>
              );
            }

            // Stacked Real Input Breakdown: Cache Read (bottom) + Cache Write (mid) + Uncached (top)
            const hRead = (d.cacheRead / maxTokenVal) * plotH;
            const hWrite = (d.cacheWrite / maxTokenVal) * plotH;
            const hUncached = (d.uncachedInput / maxTokenVal) * plotH;
            const yRead = padT + plotH - hRead;
            const yWrite = yRead - hWrite;
            const yUncached = yWrite - hUncached;

            return (
              <g
                key={d.key}
                className="cursor-pointer"
                onMouseEnter={() => setHoveredIdx(i)}
                onMouseLeave={() => setHoveredIdx(null)}
                onClick={() => onSelectStep(d.targetStepIndex)}
              >
                <rect
                  x={padL + i * slotW}
                  y={padT}
                  width={slotW}
                  height={plotH}
                  fill={isSelected ? "var(--accent-soft)" : isHovered ? "var(--bg-surface-hover)" : "transparent"}
                  opacity={isSelected ? 0.55 : 0.45}
                />
                {d.hasCompaction ? (
                  <line
                    x1={cx}
                    x2={cx}
                    y1={padT}
                    y2={padT + plotH}
                    stroke={BLOCK_COLORS.compactionSummary}
                    strokeWidth={1.5}
                    strokeDasharray="3 2"
                  />
                ) : null}
                {hRead > 0.5 ? (
                  <rect x={x} y={yRead} width={barW} height={hRead} fill={BLOCK_COLORS.cacheRead} />
                ) : null}
                {hWrite > 0.5 ? (
                  <rect x={x} y={yWrite} width={barW} height={hWrite} fill={BLOCK_COLORS.cacheWrite} />
                ) : null}
                {hUncached > 0.5 ? (
                  <rect x={x} y={yUncached} width={barW} height={hUncached} rx={1.5} fill={BLOCK_COLORS.uncachedInput} />
                ) : null}
                {d.retryCount > 0 ? (
                  <circle cx={cx} cy={padT + 5} r={3.2} fill="#ef4444" />
                ) : null}
              </g>
            );
          })}

          {/* Latency Overlay Line */}
          {showLatency && data.length > 1 ? (
            <path
              d={latencyPath}
              fill="none"
              stroke="var(--text-primary)"
              strokeOpacity={0.55}
              strokeWidth={1.6}
              strokeLinecap="round"
              strokeLinejoin="round"
              className="pointer-events-none"
            />
          ) : null}
          {showLatency
            ? data.map((d, i) => {
                const cx = padL + i * slotW + slotW / 2;
                const cy = yForLatency(d.durationMs);
                return (
                  <circle
                    key={`lat-${d.key}`}
                    cx={cx}
                    cy={cy}
                    r={hoveredIdx === i ? 3.5 : 2.2}
                    fill="var(--bg-surface)"
                    stroke="var(--text-primary)"
                    strokeOpacity={0.75}
                    strokeWidth={1.4}
                    className="pointer-events-none"
                  />
                );
              })
            : null}

          {/* X Axis Labels (Thinned when dense) */}
          {data.map((d, i) => {
            const stride = data.length > 18 ? Math.ceil(data.length / 12) : 1;
            if (i % stride !== 0 && i !== data.length - 1) return null;
            const cx = padL + i * slotW + slotW / 2;
            return (
              <text
                key={`x-${d.key}`}
                x={cx}
                y={H - 8}
                textAnchor="middle"
                fill={selectedStepIndex === d.targetStepIndex ? "var(--accent-text)" : "var(--text-muted)"}
                fontSize={9.5}
                fontWeight={selectedStepIndex === d.targetStepIndex ? 700 : 400}
                fontFamily="ui-monospace, SFMono-Regular, Menlo, monospace"
              >
                {d.shortLabel}
              </text>
            );
          })}
        </svg>

        {/* Floating Hover Readout */}
        {hovered ? (
          <div className="mt-1 flex flex-wrap items-center justify-between gap-2 rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)] px-3 py-1.5 font-mono text-[11px] tabular-nums">
            <span className="font-semibold text-[var(--text-primary)]">{hovered.fullLabel}</span>
            <div className="flex flex-wrap items-center gap-x-3 gap-y-0.5 text-[var(--text-secondary)]">
              <span>in {formatCompactTokens(hovered.totalInput)}</span>
              <span style={{ color: BLOCK_COLORS.cacheRead }}>
                cache {formatCompactTokens(hovered.cacheRead)}
              </span>
              {hovered.cacheWrite > 0 ? (
                <span style={{ color: BLOCK_COLORS.cacheWrite }}>
                  write {formatCompactTokens(hovered.cacheWrite)}
                </span>
              ) : null}
              <span>out {formatCompactTokens(hovered.outputTokens)}</span>
              <span>{formatDurationMs(hovered.durationMs)}</span>
              {hovered.retryCount > 0 ? (
                <span className="text-[var(--danger-text)]">{hovered.retryCount} retries</span>
              ) : null}
            </div>
          </div>
        ) : (
          <div className="mt-1 flex flex-wrap items-center justify-between gap-2 px-1 text-[10.5px] text-[var(--text-muted)]">
            <div className="flex flex-wrap items-center gap-3">
              <span className="inline-flex items-center gap-1">
                <span className="h-2 w-2 rounded-xs" style={{ backgroundColor: BLOCK_COLORS.cacheRead }} />
                Cache Read
              </span>
              <span className="inline-flex items-center gap-1">
                <span className="h-2 w-2 rounded-xs" style={{ backgroundColor: BLOCK_COLORS.cacheWrite }} />
                Cache Write
              </span>
              <span className="inline-flex items-center gap-1">
                <span className="h-2 w-2 rounded-xs" style={{ backgroundColor: BLOCK_COLORS.uncachedInput }} />
                Uncached Input
              </span>
              {showLatency ? (
                <span className="inline-flex items-center gap-1">
                  <span className="h-0.5 w-3 bg-[var(--text-primary)] opacity-60" />
                  单步耗时
                </span>
              ) : null}
            </div>
            <span>点击柱体查看该步明细</span>
          </div>
        )}
      </div>
    </div>
  );
}

// =============================================================================
// 4. Honest Per-Step Wall-Clock Duration Waterfall Strip
// =============================================================================

interface StepDurationStripProps {
  steps: OrderedStep[];
  totalMs: number;
  selectedStepIndex: number | null;
  onSelectStep: (globalStepIndex: number) => void;
}

export function StepDurationStrip({
  steps,
  totalMs,
  selectedStepIndex,
  onSelectStep,
}: StepDurationStripProps) {
  const activeSteps = steps.filter((s) => s.durationMs > 0);
  if (activeSteps.length === 0 || totalMs <= 0) {
    return (
      <div className="mt-3 rounded-lg bg-[var(--bg-surface-subtle)] px-3 py-2 text-[11px] text-[var(--text-muted)]">
        暂无步骤耗时记录
      </div>
    );
  }

  const colorFor = (kind: OrderedStep["stepKind"]) => {
    switch (kind) {
      case "tool":
        return BLOCK_COLORS.toolStep;
      case "reply":
        return BLOCK_COLORS.replyStep;
      case "retry":
        return BLOCK_COLORS.retryStep;
      case "error":
        return BLOCK_COLORS.errorStep;
    }
  };

  return (
    <div className="mt-3">
      <div className="mb-1 flex items-center justify-between text-[10.5px] text-[var(--text-muted)]">
        <span>按步耗时瀑布（整步端到端耗时）</span>
        <span className="font-mono tabular-nums">{formatDurationMs(totalMs)}</span>
      </div>
      <div className="flex h-3 w-full gap-[2px] overflow-hidden rounded-full bg-[var(--bg-surface-hover)] p-[1px]">
        {activeSteps.map((s) => {
          const pct = Math.max(1.2, (s.durationMs / totalMs) * 100);
          const isSelected = selectedStepIndex === s.globalStepIndex;
          return (
            <button
              key={s.globalStepIndex}
              type="button"
              onClick={() => onSelectStep(s.globalStepIndex)}
              title={`R${s.runIndex}·S${s.step.stepIndex} · ${formatDurationMs(s.durationMs)} · ${s.step.finishReason ?? s.step.status}${s.step.retryCount > 0 ? ` · ${s.step.retryCount} retries` : ""}`}
              className="h-full rounded-xs transition-transform hover:scale-y-125 focus:outline-none"
              style={{
                width: `${pct}%`,
                backgroundColor: colorFor(s.stepKind),
                opacity: selectedStepIndex !== null && !isSelected ? 0.4 : 0.92,
              }}
            />
          );
        })}
      </div>
      <div className="mt-1.5 flex flex-wrap items-center gap-3 text-[10px] text-[var(--text-muted)]">
        <span className="inline-flex items-center gap-1">
          <span className="h-2 w-2 rounded-xs" style={{ backgroundColor: BLOCK_COLORS.toolStep }} />
          工具步 (tool_calls)
        </span>
        <span className="inline-flex items-center gap-1">
          <span className="h-2 w-2 rounded-xs" style={{ backgroundColor: BLOCK_COLORS.replyStep }} />
          回复步 (stop)
        </span>
        <span className="inline-flex items-center gap-1">
          <span className="h-2 w-2 rounded-xs" style={{ backgroundColor: BLOCK_COLORS.retryStep }} />
          含重试步
        </span>
      </div>
    </div>
  );
}
