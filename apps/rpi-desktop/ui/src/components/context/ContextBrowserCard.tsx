import {
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  ExternalLink,
  Layers,
  Maximize2,
  Minimize2,
} from "lucide-react";
import { useMemo, useState } from "react";
import {
  applySnapshotDiff,
  formatCompactTokens,
  formatDurationMs,
  formatShortPct,
  type ContextBrowserItem,
  type ContextCategoryKey,
  type SessionAnalytics,
} from "../../analytics/contextMetrics";
import { useDesktopStore } from "../../store";
import { SegmentedBar } from "./Charts";

type CompareMode = "prev_step" | "prev_run";

interface ContextBrowserCardProps {
  analytics: SessionAnalytics;
  selectedStep: number | "current";
  onSelectStep: (step: number | "current") => void;
}

export function ContextBrowserCard({
  analytics,
  selectedStep,
  onSelectStep,
}: ContextBrowserCardProps) {
  const jumpToChatItem = useDesktopStore((s) => s.jumpToChatItem);

  const [compareMode, setCompareMode] = useState<CompareMode>("prev_step");
  const [dnaBarMode, setDnaBarMode] = useState(false);
  const [expandedCats, setExpandedCats] = useState<Record<string, boolean>>({});
  const [expandedItems, setExpandedItems] = useState<Record<string, boolean>>({});
  const [copiedId, setCopiedId] = useState<string | null>(null);

  // Resolve target snapshot and baseline snapshot for diffing
  const snapshotWithDiff = useMemo(() => {
    const steps = analytics.orderedSteps;
    const target =
      selectedStep === "current"
        ? analytics.currentSnapshot
        : analytics.stepSnapshots[selectedStep] ?? analytics.currentSnapshot;

    let baseline = null;
    if (steps.length > 0) {
      if (selectedStep === "current") {
        if (compareMode === "prev_step") {
          const lastStep = steps[steps.length - 1];
          baseline = analytics.stepSnapshots[lastStep.globalStepIndex] ?? null;
        } else {
          // Previous run's final step
          const lastRunIdx = steps[steps.length - 1].runIndex;
          const prevRunStep = [...steps].reverse().find((s) => s.runIndex < lastRunIdx);
          baseline = prevRunStep ? analytics.stepSnapshots[prevRunStep.globalStepIndex] ?? null : null;
        }
      } else {
        const curStep = steps.find((s) => s.globalStepIndex === selectedStep);
        if (curStep) {
          if (compareMode === "prev_step") {
            baseline = analytics.stepSnapshots[curStep.globalStepIndex - 1] ?? null;
          } else {
            const prevRunStep = [...steps].reverse().find((s) => s.runIndex < curStep.runIndex);
            baseline = prevRunStep
              ? analytics.stepSnapshots[prevRunStep.globalStepIndex] ?? null
              : null;
          }
        }
      }
    }

    return applySnapshotDiff(target, baseline);
  }, [analytics, selectedStep, compareMode]);

  const allExpanded = snapshotWithDiff.categories.every((c) => expandedCats[c.key]);

  const toggleAllCategories = () => {
    const nextState = !allExpanded;
    const map: Record<string, boolean> = {};
    for (const c of snapshotWithDiff.categories) {
      map[c.key] = nextState;
    }
    setExpandedCats(map);
  };

  const toggleCategory = (key: ContextCategoryKey) => {
    setExpandedCats((prev) => ({ ...prev, [key]: !prev[key] }));
  };

  const toggleItem = (id: string) => {
    setExpandedItems((prev) => ({ ...prev, [id]: !prev[id] }));
  };

  const handleCopy = async (item: ContextBrowserItem) => {
    try {
      await navigator.clipboard.writeText(item.content);
      setCopiedId(item.id);
      window.setTimeout(() => setCopiedId(null), 1500);
    } catch {
      // Ignore clipboard failures
    }
  };

  const barSegments = snapshotWithDiff.categories.map((c) => ({
    key: c.key,
    label: c.label,
    value: c.tokens,
    color: c.color,
  }));

  return (
    <section
      className="flex h-full flex-col rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4"
      style={{ boxShadow: "var(--shadow-xs)" }}
    >
      {/* Header */}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-2">
          <Layers className="h-4 w-4 text-[var(--text-secondary)]" />
          <h3 className="text-[13px] font-semibold text-[var(--text-primary)]">上下文浏览器</h3>
          <button
            type="button"
            onClick={() => setDnaBarMode((v) => !v)}
            className={`rounded-md border px-2 py-0.5 text-[11px] font-medium transition ${
              dnaBarMode
                ? "border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--accent-text)]"
                : "border-[var(--border-default)] bg-[var(--bg-surface-subtle)] text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
            }`}
          >
            DNA 模式
          </button>
        </div>

        {/* Compare Mode Toggle */}
        <div className="flex items-center rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)] p-0.5 text-[11px]">
          <button
            type="button"
            onClick={() => setCompareMode("prev_step")}
            className={`rounded-md px-2 py-0.5 font-medium transition ${
              compareMode === "prev_step"
                ? "bg-[var(--accent)] text-[var(--accent-fg)]"
                : "text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
            }`}
          >
            比前步
          </button>
          <button
            type="button"
            onClick={() => setCompareMode("prev_run")}
            className={`rounded-md px-2 py-0.5 font-medium transition ${
              compareMode === "prev_run"
                ? "bg-[var(--accent)] text-[var(--accent-fg)]"
                : "text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
            }`}
          >
            比前轮
          </button>
        </div>
      </div>

      {/* Step Selector */}
      <div className="mt-3 flex items-center gap-2">
        <select
          value={selectedStep === "current" ? "current" : String(selectedStep)}
          onChange={(e) => {
            const v = e.target.value;
            onSelectStep(v === "current" ? "current" : Number(v));
          }}
          className="min-w-0 flex-1 rounded-lg border border-[var(--border-default)] bg-[var(--bg-input)] px-2.5 py-1.5 text-xs text-[var(--text-primary)] focus:border-[var(--accent)] focus:outline-none"
        >
          <option value="current">当前（下一次请求）</option>
          {[...analytics.orderedSteps].reverse().map((os) => (
            <option key={os.globalStepIndex} value={String(os.globalStepIndex)}>
              第 {os.runIndex} 轮 · 第 {os.step.stepIndex} 步 (Step #{os.globalStepIndex} ·{" "}
              {formatCompactTokens(os.step.usage.inputTokens ?? null)} in)
            </option>
          ))}
        </select>
        <button
          type="button"
          onClick={toggleAllCategories}
          title={allExpanded ? "收起全部" : "展开全部"}
          className="inline-flex h-8 w-8 shrink-0 items-center justify-center rounded-lg border border-[var(--border-default)] bg-[var(--bg-surface-subtle)] text-[var(--text-secondary)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
        >
          {allExpanded ? <Minimize2 className="h-3.5 w-3.5" /> : <Maximize2 className="h-3.5 w-3.5" />}
        </button>
      </div>

      {/* Summary Row + Segmented Bar */}
      <div className="mt-3">
        <div className="mb-1.5 flex flex-wrap items-baseline justify-between gap-2 text-xs">
          <span className="font-semibold text-[var(--text-primary)]">{snapshotWithDiff.label}</span>
          <div className="flex items-center gap-2.5 font-mono text-[11px] tabular-nums">
            <span className="text-[var(--text-secondary)]">
              估算合计 ≈{" "}
              <strong className="text-[var(--text-primary)]">
                {formatCompactTokens(snapshotWithDiff.estimatedTotalTokens)}
              </strong>
            </span>
            {snapshotWithDiff.actualTotalTokens !== null ? (
              <span className="text-[var(--text-secondary)]">
                实际{" "}
                <strong className="text-[var(--text-primary)]">
                  {formatCompactTokens(snapshotWithDiff.actualTotalTokens)}
                </strong>
              </span>
            ) : null}
          </div>
        </div>
        <SegmentedBar
          segments={barSegments}
          height={dnaBarMode ? 14 : 8}
          onSelectKey={(k) => toggleCategory(k as ContextCategoryKey)}
        />
      </div>

      {/* Expandable Category Accordion List */}
      <div className="mt-3 flex-1 space-y-2 overflow-y-auto pr-0.5">
        {snapshotWithDiff.categories.map((cat) => {
          const isOpen = Boolean(expandedCats[cat.key]);
          const hasDeltaCount = cat.deltaCount !== undefined && cat.deltaCount !== 0;
          const hasDeltaTokens = cat.deltaTokens !== undefined && cat.deltaTokens !== 0;

          return (
            <div
              key={cat.key}
              className="overflow-hidden rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)]/50 transition hover:border-[var(--border-default)]"
            >
              <button
                type="button"
                onClick={() => toggleCategory(cat.key)}
                className="flex w-full items-center gap-2 px-3 py-2.5 text-left transition hover:bg-[var(--bg-surface-hover)]/60"
              >
                {isOpen ? (
                  <ChevronDown className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
                ) : (
                  <ChevronRight className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
                )}
                <span
                  className="h-2.5 w-2.5 shrink-0 rounded-xs"
                  style={{ backgroundColor: cat.color }}
                />
                <span className="text-xs font-medium text-[var(--text-primary)]">{cat.label}</span>
                <span className="text-[11px] text-[var(--text-muted)]">{cat.count} 项</span>

                {hasDeltaCount ? (
                  <span
                    className="rounded px-1.5 py-0.5 font-mono text-[10px] font-semibold"
                    style={{
                      backgroundColor:
                        (cat.deltaCount ?? 0) > 0 ? "var(--success-bg)" : "var(--warning-bg)",
                      color:
                        (cat.deltaCount ?? 0) > 0 ? "var(--success-text)" : "var(--warning-text)",
                    }}
                  >
                    {(cat.deltaCount ?? 0) > 0 ? `+${cat.deltaCount}` : cat.deltaCount}
                  </span>
                ) : null}

                <div className="ml-auto flex items-center gap-2 font-mono text-[11px] tabular-nums">
                  {hasDeltaTokens ? (
                    <span
                      className="rounded px-1.5 py-0.5 text-[10px] font-semibold"
                      style={{
                        backgroundColor:
                          (cat.deltaTokens ?? 0) > 0 ? "var(--success-bg)" : "var(--warning-bg)",
                        color:
                          (cat.deltaTokens ?? 0) > 0
                            ? "var(--success-text)"
                            : "var(--warning-text)",
                      }}
                    >
                      {(cat.deltaTokens ?? 0) > 0 ? "+" : ""}
                      {formatCompactTokens(cat.deltaTokens)}
                    </span>
                  ) : null}
                  <span className="text-[var(--text-primary)]">
                    ≈{formatCompactTokens(cat.tokens)}
                  </span>
                  <span className="w-8 text-right text-[var(--text-muted)]">
                    {formatShortPct(cat.share)}
                  </span>
                </div>
              </button>

              {/* Optional inline DNA share bar */}
              {dnaBarMode && cat.share > 0 ? (
                <div className="px-3 pb-2">
                  <div className="h-1.5 w-full overflow-hidden rounded-full bg-[var(--bg-surface-hover)]">
                    <div
                      className="h-full rounded-full"
                      style={{
                        width: `${Math.max(1, cat.share * 100)}%`,
                        backgroundColor: cat.color,
                      }}
                    />
                  </div>
                </div>
              ) : null}

              {/* Expanded Items */}
              {isOpen ? (
                <div className="space-y-1 border-t border-[var(--border-subtle)] bg-[var(--bg-surface)] px-2.5 py-2">
                  {cat.items.length === 0 ? (
                    <div className="px-2 py-1.5 text-[11px] text-[var(--text-muted)]">
                      该类别暂无条目
                    </div>
                  ) : (
                    cat.items.map((entry) => {
                      const itemOpen = Boolean(expandedItems[entry.id]);
                      return (
                        <div
                          key={entry.id}
                          className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)]/70"
                        >
                          <button
                            type="button"
                            onClick={() => toggleItem(entry.id)}
                            className="flex w-full items-center gap-2 px-2.5 py-1.5 text-left text-[11px] transition hover:bg-[var(--bg-surface-hover)]/70"
                          >
                            {itemOpen ? (
                              <ChevronDown className="h-3 w-3 shrink-0 text-[var(--text-muted)]" />
                            ) : (
                              <ChevronRight className="h-3 w-3 shrink-0 text-[var(--text-muted)]" />
                            )}
                            <div className="min-w-0 flex-1">
                              <div className="flex items-center gap-1.5">
                                <span className="truncate font-mono font-medium text-[var(--text-primary)]">
                                  {entry.title}
                                </span>
                                {entry.badge ? (
                                  <span
                                    className="shrink-0 rounded px-1 py-0.5 font-mono text-[9.5px]"
                                    style={
                                      entry.isError
                                        ? {
                                            backgroundColor: "var(--danger-bg)",
                                            color: "var(--danger-text)",
                                          }
                                        : {
                                            backgroundColor: "var(--bg-surface-hover)",
                                            color: "var(--text-secondary)",
                                          }
                                    }
                                  >
                                    {entry.badge}
                                  </span>
                                ) : null}
                              </div>
                              {entry.subtitle ? (
                                <div className="truncate text-[10px] text-[var(--text-muted)]">
                                  {entry.subtitle}
                                </div>
                              ) : null}
                            </div>
                            <span className="shrink-0 font-mono text-[10.5px] text-[var(--text-secondary)] tabular-nums">
                              ≈{formatCompactTokens(entry.tokens)}
                            </span>
                          </button>

                          {itemOpen ? (
                            <div className="border-t border-[var(--border-subtle)] bg-[var(--bg-code)] p-2.5">
                              <div className="mb-1.5 flex items-center justify-between gap-2 text-[10px] text-[var(--text-muted)]">
                                <div className="flex items-center gap-2 font-mono">
                                  <span>{entry.content.length.toLocaleString()} chars</span>
                                  {entry.durationMs !== null && entry.durationMs !== undefined ? (
                                    <span>· {formatDurationMs(entry.durationMs)}</span>
                                  ) : null}
                                </div>
                                <div className="flex items-center gap-1.5">
                                  {entry.itemId ? (
                                    <button
                                      type="button"
                                      onClick={() => jumpToChatItem(entry.itemId!)}
                                      className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[10px] text-[var(--accent-text)] transition hover:bg-[var(--accent-soft)]"
                                    >
                                      <ExternalLink className="h-3 w-3" />
                                      定位对话
                                    </button>
                                  ) : null}
                                  <button
                                    type="button"
                                    onClick={() => void handleCopy(entry)}
                                    className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[10px] text-[var(--text-secondary)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
                                  >
                                    {copiedId === entry.id ? (
                                      <>
                                        <Check className="h-3 w-3 text-[var(--success-text)]" />
                                        已复制
                                      </>
                                    ) : (
                                      <>
                                        <Copy className="h-3 w-3" />
                                        复制
                                      </>
                                    )}
                                  </button>
                                </div>
                              </div>
                              <pre className="max-h-60 overflow-auto whitespace-pre-wrap break-words font-mono text-[11px] leading-relaxed text-[var(--text-secondary)]">
                                {entry.content}
                              </pre>
                            </div>
                          ) : null}
                        </div>
                      );
                    })
                  )}
                </div>
              ) : null}
            </div>
          );
        })}
      </div>
    </section>
  );
}
