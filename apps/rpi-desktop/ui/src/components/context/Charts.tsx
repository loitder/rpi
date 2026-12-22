import { useMemo, useState } from "react";
import {
  CATEGORY_COLORS,
  formatCompactTokens,
  formatDurationMs,
  formatPct,
  type DonutSlice,
  type TimelineGanttSegment,
  type TrendPoint,
} from "../../analytics/contextMetrics";

// =============================================================================
// 1. Responsive SVG Donut Chart
// =============================================================================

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
  size = 112,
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
        {/* Background Track */}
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
// 2. Segmented Horizontal Proportion Bar
// =============================================================================

export interface BarSegment {
  key: string;
  label: string;
  value: number;
  color: string;
}

interface SegmentedBarProps {
  segments: BarSegment[];
  capacity?: number | null;
  height?: number;
  onSelectKey?: (key: string) => void;
}

export function SegmentedBar({
  segments,
  capacity,
  height = 10,
  onSelectKey,
}: SegmentedBarProps) {
  const [hovered, setHovered] = useState<BarSegment | null>(null);
  const sum = segments.reduce((a, b) => a + Math.max(0, b.value), 0);
  const denom = capacity && capacity > sum ? capacity : sum || 1;

  return (
    <div className="relative">
      <div
        className="flex w-full overflow-hidden rounded-full bg-[var(--bg-surface-hover)]"
        style={{ height }}
      >
        {segments
          .filter((s) => s.value > 0)
          .map((seg) => {
            const widthPct = Math.max(0.4, (seg.value / denom) * 100);
            return (
              <div
                key={seg.key}
                onMouseEnter={() => setHovered(seg)}
                onMouseLeave={() => setHovered(null)}
                onClick={() => onSelectKey?.(seg.key)}
                style={{
                  width: `${widthPct}%`,
                  backgroundColor: seg.color,
                }}
                className={`h-full transition-opacity duration-150 ${
                  onSelectKey ? "cursor-pointer" : ""
                } ${hovered && hovered.key !== seg.key ? "opacity-45" : "opacity-100"}`}
                title={`${seg.label}: ≈${formatCompactTokens(seg.value)}`}
              />
            );
          })}
      </div>
      {hovered ? (
        <div
          className="pointer-events-none absolute -top-7 left-1/2 z-20 -translate-x-1/2 whitespace-nowrap rounded-md border border-[var(--border-default)] bg-[var(--bg-surface)] px-2 py-0.5 font-mono text-[10px] text-[var(--text-primary)]"
          style={{ boxShadow: "var(--shadow-card)" }}
        >
          <span
            className="mr-1.5 inline-block h-2 w-2 rounded-xs align-middle"
            style={{ backgroundColor: hovered.color }}
          />
          {hovered.label}: ≈{formatCompactTokens(hovered.value)} (
          {formatPct(sum > 0 ? hovered.value / sum : 0)})
        </div>
      ) : null}
    </div>
  );
}

// =============================================================================
// 3. Horizontal Gantt Timeline Strip (Chronological Phase Sequence)
// =============================================================================

interface TimelineGanttStripProps {
  segments: TimelineGanttSegment[];
  totalMs: number;
  onSelectStep?: (globalStepIndex: number) => void;
}

export function TimelineGanttStrip({
  segments,
  totalMs,
  onSelectStep,
}: TimelineGanttStripProps) {
  const [hovered, setHovered] = useState<TimelineGanttSegment | null>(null);

  if (segments.length === 0 || totalMs <= 0) {
    return (
      <div className="mt-3">
        <div className="h-3 w-full rounded-md bg-[var(--bg-surface-hover)]" />
        <div className="mt-1 flex justify-between font-mono text-[10px] text-[var(--text-muted)]">
          <span>0</span>
          <span>—</span>
        </div>
      </div>
    );
  }

  // Merge tiny consecutive segments if there are hundreds to keep DOM super fast
  const visibleSegments = useMemo(() => {
    if (segments.length <= 240) return segments;
    const minMs = totalMs / 240;
    const merged: TimelineGanttSegment[] = [];
    for (const seg of segments) {
      const prev = merged[merged.length - 1];
      if (prev && prev.phase === seg.phase && prev.durationMs < minMs) {
        prev.durationMs += seg.durationMs;
      } else {
        merged.push({ ...seg });
      }
    }
    return merged;
  }, [segments, totalMs]);

  const ticks = [0, 0.25, 0.5, 0.75, 1];

  return (
    <div className="relative mt-3.5">
      {hovered ? (
        <div
          className="pointer-events-none absolute -top-7 left-1/2 z-20 -translate-x-1/2 whitespace-nowrap rounded-md border border-[var(--border-default)] bg-[var(--bg-surface)] px-2 py-0.5 font-mono text-[10px] text-[var(--text-primary)]"
          style={{ boxShadow: "var(--shadow-card)" }}
        >
          <span
            className="mr-1.5 inline-block h-2 w-2 rounded-xs align-middle"
            style={{ backgroundColor: hovered.color }}
          />
          Step #{hovered.globalStepIndex} · {hovered.label} · {formatDurationMs(hovered.durationMs)}
        </div>
      ) : null}
      <div className="flex h-3 w-full overflow-hidden rounded-md bg-[var(--bg-surface-hover)]">
        {visibleSegments.map((seg, idx) => {
          const pct = Math.max(0.25, (seg.durationMs / totalMs) * 100);
          return (
            <div
              key={`${seg.globalStepIndex}-${seg.phase}-${idx}`}
              style={{
                width: `${pct}%`,
                backgroundColor: seg.color,
              }}
              onMouseEnter={() => setHovered(seg)}
              onMouseLeave={() => setHovered(null)}
              onClick={() => onSelectStep?.(seg.globalStepIndex)}
              className="h-full cursor-pointer transition-opacity hover:brightness-110"
            />
          );
        })}
      </div>
      <div className="mt-1 flex justify-between font-mono text-[10px] text-[var(--text-muted)] tabular-nums">
        {ticks.map((t, i) => (
          <span key={i}>{t === 0 ? "0" : formatDurationMs(totalMs * t)}</span>
        ))}
      </div>
    </div>
  );
}

// =============================================================================
// 4. Interactive Context Growth + Latency Trend Chart (Stacked Area / Delta / DNA)
// =============================================================================

export type TrendScaleMode = "auto" | "overview";
export type TrendGranularity = "step" | "run";
export type TrendValueMode = "cumulative" | "delta";

interface ContextTrendChartProps {
  points: TrendPoint[];
  contextWindow: number | null;
  scaleMode: TrendScaleMode;
  valueMode: TrendValueMode;
  showLatency: boolean;
  dnaMode: boolean;
  selectedStepIndex: number | null;
  onSelectStep: (globalStepIndex: number) => void;
}

const STACK_LAYERS: Array<{
  key: keyof Pick<
    TrendPoint,
    | "systemPrompt"
    | "toolDefs"
    | "userMessages"
    | "injected"
    | "skills"
    | "assistantMessages"
    | "toolResults"
  >;
  label: string;
  color: string;
}> = [
  { key: "systemPrompt", label: "系统提示词", color: CATEGORY_COLORS.systemPrompt },
  { key: "toolDefs", label: "工具定义", color: CATEGORY_COLORS.toolDefs },
  { key: "userMessages", label: "用户消息", color: CATEGORY_COLORS.userMessages },
  { key: "injected", label: "注入内容", color: CATEGORY_COLORS.injected },
  { key: "skills", label: "技能注入", color: CATEGORY_COLORS.skills },
  { key: "assistantMessages", label: "助手消息", color: CATEGORY_COLORS.assistantMessages },
  { key: "toolResults", label: "工具结果", color: CATEGORY_COLORS.toolResults },
];

export function ContextTrendChart({
  points,
  contextWindow,
  scaleMode,
  valueMode,
  showLatency,
  dnaMode,
  selectedStepIndex,
  onSelectStep,
}: ContextTrendChartProps) {
  const [hoverIdx, setHoverIdx] = useState<number | null>(null);

  const width = 560;
  const height = 210;
  const padLeft = 48;
  const padRight = showLatency ? 46 : 16;
  const padTop = 24;
  const padBottom = 26;
  const plotW = width - padLeft - padRight;
  const plotH = height - padTop - padBottom;

  const computed = useMemo(() => {
    if (points.length === 0) return null;

    const totals = points.map((p) =>
      STACK_LAYERS.reduce((sum, layer) => sum + p[layer.key], 0)
    );
    const maxStack = Math.max(1, ...totals);
    const maxDeltaAbs = Math.max(1, ...points.map((p) => Math.abs(p.deltaTokens)));
    const maxLatencyMs = Math.max(1000, ...points.map((p) => p.durationMs));

    const yMaxTokens =
      scaleMode === "overview" && contextWindow && contextWindow > maxStack
        ? contextWindow
        : maxStack * 1.1;

    const xOf = (idx: number): number => {
      if (points.length === 1) return padLeft + plotW / 2;
      return padLeft + (idx / (points.length - 1)) * plotW;
    };

    const yOfTokens = (val: number): number => {
      const clamped = Math.max(0, Math.min(yMaxTokens, val));
      return padTop + plotH - (clamped / yMaxTokens) * plotH;
    };

    const yOfLatency = (ms: number): number => {
      const clamped = Math.max(0, Math.min(maxLatencyMs, ms));
      return padTop + plotH - (clamped / maxLatencyMs) * plotH;
    };

    // Build stacked area SVG paths
    const stackedPaths: Array<{ key: string; color: string; d: string }> = [];
    const baseline = new Array<number>(points.length).fill(0);

    for (const layer of STACK_LAYERS) {
      const top = points.map((p, i) => baseline[i] + p[layer.key]);
      if (points.length === 1) {
        const x0 = padLeft + plotW * 0.25;
        const x1 = padLeft + plotW * 0.75;
        const d = `M ${x0} ${yOfTokens(top[0])} L ${x1} ${yOfTokens(top[0])} L ${x1} ${yOfTokens(
          baseline[0]
        )} L ${x0} ${yOfTokens(baseline[0])} Z`;
        stackedPaths.push({ key: layer.key, color: layer.color, d });
      } else {
        const upper = top.map((v, i) => `${i === 0 ? "M" : "L"} ${xOf(i).toFixed(1)} ${yOfTokens(v).toFixed(1)}`).join(" ");
        const lower = [...baseline]
          .reverse()
          .map((v, revIdx) => {
            const i = points.length - 1 - revIdx;
            return `L ${xOf(i).toFixed(1)} ${yOfTokens(v).toFixed(1)}`;
          })
          .join(" ");
        stackedPaths.push({ key: layer.key, color: layer.color, d: `${upper} ${lower} Z` });
      }
      for (let i = 0; i < points.length; i++) baseline[i] = top[i];
    }

    // Build latency overlay line path
    const latencyPath = points
      .map((p, i) => `${i === 0 ? "M" : "L"} ${xOf(i).toFixed(1)} ${yOfLatency(p.durationMs).toFixed(1)}`)
      .join(" ");

    // Choose up to 4 milestone badge indices
    const milestones: number[] = [];
    if (points.length <= 4) {
      for (let i = 0; i < points.length; i++) milestones.push(i);
    } else {
      const fractions = [0.25, 0.5, 0.75, 1];
      for (const f of fractions) {
        const idx = Math.min(points.length - 1, Math.max(0, Math.round(f * (points.length - 1))));
        if (!milestones.includes(idx)) milestones.push(idx);
      }
    }

    return {
      totals,
      maxDeltaAbs,
      maxLatencyMs,
      yMaxTokens,
      xOf,
      yOfTokens,
      yOfLatency,
      stackedPaths,
      latencyPath,
      milestones,
    };
  }, [points, contextWindow, scaleMode, plotW, plotH, padLeft, padTop]);

  if (!computed || points.length === 0) {
    return (
      <div className="flex h-[210px] items-center justify-center rounded-xl bg-[var(--bg-surface-subtle)] text-xs text-[var(--text-muted)]">
        暂无步骤趋势数据，发送消息执行后自动绘制上下文增长曲线
      </div>
    );
  }

  const activeIdx =
    hoverIdx !== null
      ? hoverIdx
      : selectedStepIndex !== null
      ? points.findIndex((p) => p.globalStepIndex === selectedStepIndex)
      : null;
  const activePoint = activeIdx !== null && activeIdx >= 0 ? points[activeIdx] : null;

  const yTicks = [0, 0.25, 0.5, 0.75, 1];
  const barWidth = Math.max(3, Math.min(24, plotW / Math.max(points.length, 1) - 1.5));

  return (
    <div className="relative select-none">
      {/* Hover Floating Tooltip */}
      {activePoint && activeIdx !== null && hoverIdx !== null ? (
        <div
          className="pointer-events-none absolute top-1 left-14 z-20 rounded-xl border border-[var(--border-default)] bg-[var(--bg-surface)]/95 px-2.5 py-1.5 text-[10.5px] backdrop-blur-sm"
          style={{ boxShadow: "var(--shadow-card)" }}
        >
          <div className="flex items-center gap-2 font-semibold text-[var(--text-primary)]">
            <span>{activePoint.label}</span>
            {activePoint.compacted ? (
              <span
                className="rounded px-1 text-[9.5px]"
                style={{ backgroundColor: "var(--accent-soft)", color: "var(--accent-text)" }}
              >
                compacted
              </span>
            ) : null}
          </div>
          <div className="mt-0.5 flex flex-wrap gap-x-3 gap-y-0.5 font-mono text-[10px] text-[var(--text-secondary)]">
            <span>
              上下文:{" "}
              <strong className="text-[var(--text-primary)]">
                {formatCompactTokens(activePoint.actualInputTokens ?? activePoint.estimatedTotal)}
              </strong>
            </span>
            <span>
              增量:{" "}
              <strong
                style={{
                  color:
                    activePoint.deltaTokens >= 0 ? "var(--success-text)" : "var(--warning-text)",
                }}
              >
                {activePoint.deltaTokens >= 0 ? "+" : ""}
                {formatCompactTokens(activePoint.deltaTokens)}
              </strong>
            </span>
            <span>耗时: {formatDurationMs(activePoint.durationMs)}</span>
            {activePoint.toolCallCount > 0 ? (
              <span>工具: {activePoint.toolCallCount}</span>
            ) : null}
          </div>
        </div>
      ) : null}

      <svg
        viewBox={`0 0 ${width} ${height}`}
        className="h-[210px] w-full overflow-visible"
        onMouseLeave={() => setHoverIdx(null)}
      >
        {/* Horizontal Gridlines & Left/Right Y-Axis Labels */}
        {yTicks.map((t, idx) => {
          const y = padTop + plotH - t * plotH;
          let leftLabel = "";
          if (dnaMode) {
            leftLabel = `${Math.round(t * 100)}%`;
          } else if (valueMode === "delta") {
            const v = (t * 2 - 1) * computed.maxDeltaAbs;
            leftLabel = `${v >= 0 ? "+" : ""}${formatCompactTokens(v)}`;
          } else {
            leftLabel = t === 0 ? "0" : formatCompactTokens(computed.yMaxTokens * t);
          }

          return (
            <g key={idx}>
              <line
                x1={padLeft}
                x2={width - padRight}
                y1={y}
                y2={y}
                stroke="var(--border-subtle)"
                strokeDasharray={idx === 0 ? undefined : "3 3"}
              />
              <text
                x={padLeft - 6}
                y={y + 3}
                textAnchor="end"
                className="fill-[var(--text-muted)] font-mono text-[9.5px]"
              >
                {leftLabel}
              </text>
              {showLatency ? (
                <text
                  x={width - padRight + 6}
                  y={y + 3}
                  textAnchor="start"
                  className="fill-[var(--text-muted)] font-mono text-[9.5px]"
                >
                  {t === 0 ? "0" : formatDurationMs(computed.maxLatencyMs * t)}
                </text>
              ) : null}
            </g>
          );
        })}

        {/* Main Series Rendering */}
        {dnaMode ? (
          // DNA Mode: 100% normalized vertical stacked barcode strips per step
          points.map((p, i) => {
            const total = computed.totals[i] || 1;
            const cx = computed.xOf(i);
            const colW = Math.max(3, Math.min(20, (plotW / points.length) * 0.82));
            let acc = 0;
            return (
              <g key={p.key}>
                {STACK_LAYERS.map((layer) => {
                  const val = p[layer.key];
                  if (val <= 0) return null;
                  const h = (val / total) * plotH;
                  const y = padTop + plotH - ((acc + val) / total) * plotH;
                  acc += val;
                  return (
                    <rect
                      key={layer.key}
                      x={cx - colW / 2}
                      y={y}
                      width={colW}
                      height={Math.max(0.8, h)}
                      fill={layer.color}
                      opacity={hoverIdx === null || hoverIdx === i ? 0.92 : 0.45}
                    />
                  );
                })}
              </g>
            );
          })
        ) : valueMode === "delta" ? (
          // Delta Mode: positive/negative bar chart centered at midline
          <>
            <line
              x1={padLeft}
              x2={width - padRight}
              y1={padTop + plotH / 2}
              y2={padTop + plotH / 2}
              stroke="var(--border-default)"
            />
            {points.map((p, i) => {
              const cx = computed.xOf(i);
              const midY = padTop + plotH / 2;
              const h = (Math.abs(p.deltaTokens) / computed.maxDeltaAbs) * (plotH / 2);
              const isPos = p.deltaTokens >= 0;
              return (
                <rect
                  key={p.key}
                  x={cx - barWidth / 2}
                  y={isPos ? midY - h : midY}
                  width={barWidth}
                  height={Math.max(1.5, h)}
                  rx={1.5}
                  fill={isPos ? CATEGORY_COLORS.assistantMessages : CATEGORY_COLORS.toolResults}
                  opacity={hoverIdx === null || hoverIdx === i ? 0.88 : 0.45}
                />
              );
            })}
          </>
        ) : (
          // Cumulative Stacked Area Chart
          computed.stackedPaths.map((layer) => (
            <path
              key={layer.key}
              d={layer.d}
              fill={layer.color}
              fillOpacity={0.86}
              stroke="none"
            />
          ))
        )}

        {/* Latency Overlay Line */}
        {showLatency && points.length > 1 ? (
          <path
            d={computed.latencyPath}
            fill="none"
            stroke="var(--text-primary)"
            strokeOpacity={0.78}
            strokeWidth={1.35}
            strokeLinejoin="round"
          />
        ) : null}

        {/* Top Milestone Badges (like 27 | 52 | 78 | 103 in dsh-context) */}
        {computed.milestones.map((idx) => {
          const p = points[idx];
          const x = computed.xOf(idx);
          return (
            <g key={`ms-${p.key}`}>
              <line
                x1={x}
                x2={x}
                y1={padTop}
                y2={padTop + plotH}
                stroke="var(--border-default)"
                strokeDasharray="2 3"
                opacity={0.7}
              />
              <rect
                x={x - 14}
                y={4}
                width={28}
                height={15}
                rx={4}
                fill="var(--bg-surface)"
                stroke="var(--border-default)"
              />
              <text
                x={x}
                y={14.5}
                textAnchor="middle"
                className="fill-[var(--text-secondary)] font-mono text-[9.5px] font-medium"
              >
                {p.shortLabel}
              </text>
            </g>
          );
        })}

        {/* Selected / Hovered Vertical Crosshair */}
        {activeIdx !== null && activeIdx >= 0 ? (
          <g>
            <line
              x1={computed.xOf(activeIdx)}
              x2={computed.xOf(activeIdx)}
              y1={padTop}
              y2={padTop + plotH}
              stroke="var(--accent)"
              strokeWidth={1.5}
            />
            {showLatency ? (
              <circle
                cx={computed.xOf(activeIdx)}
                cy={computed.yOfLatency(points[activeIdx].durationMs)}
                r={3.5}
                fill="var(--bg-surface)"
                stroke="var(--accent)"
                strokeWidth={2}
              />
            ) : null}
          </g>
        ) : null}

        {/* Invisible Interactive Hit Targets for Hover + Click */}
        {points.map((p, i) => {
          const cx = computed.xOf(i);
          const sliceW = points.length === 1 ? plotW : plotW / points.length;
          return (
            <rect
              key={`hit-${p.key}`}
              x={cx - sliceW / 2}
              y={padTop}
              width={Math.max(6, sliceW)}
              height={plotH}
              fill="transparent"
              className="cursor-pointer"
              onMouseEnter={() => setHoverIdx(i)}
              onClick={() => onSelectStep(p.globalStepIndex)}
            />
          );
        })}

        {/* Bottom Run Span Indicator Bar */}
        <rect
          x={padLeft}
          y={padTop + plotH + 8}
          width={plotW}
          height={12}
          rx={4}
          fill="var(--bg-surface-subtle)"
        />
        <text
          x={padLeft + plotW / 2}
          y={padTop + plotH + 17}
          textAnchor="middle"
          className="fill-[var(--text-muted)] font-mono text-[9.5px]"
        >
          {points.length > 0
            ? `Run 1${points[points.length - 1].runIndex > 1 ? ` – ${points[points.length - 1].runIndex}` : ""} · 点击任意步骤联动右侧上下文浏览器`
            : ""}
        </text>
      </svg>
    </div>
  );
}
