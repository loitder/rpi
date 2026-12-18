import { Brain, ChevronDown, ChevronRight } from "lucide-react";
import { useState } from "react";
import type { Item } from "../../protocol/types";

type ReasoningItem = Extract<Item, { type: "reasoning" }>;

export function ReasoningCard({
  item,
  defaultExpanded = false,
}: {
  item: ReasoningItem;
  defaultExpanded?: boolean;
}) {
  const isStreaming = item.status === "in_progress";
  const [expanded, setExpanded] = useState(defaultExpanded);

  const label = item.redacted
    ? "Reasoning (redacted)"
    : item.summary
    ? item.summary
    : isStreaming
    ? "Thinking..."
    : "Thought process";

  const hasBody = Boolean(item.text && item.text.trim().length > 0);

  return (
    <div className="my-1.5 rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)]/75">
      <button
        type="button"
        onClick={() => hasBody && setExpanded((prev) => !prev)}
        className="flex w-full items-center gap-2 px-3 py-1.5 text-left text-xs text-[var(--text-secondary)] transition hover:text-[var(--text-primary)]"
      >
        {hasBody ? (
          expanded ? (
            <ChevronDown className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
          ) : (
            <ChevronRight className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
          )
        ) : (
          <span className="h-3.5 w-3.5 shrink-0" />
        )}
        <Brain
          className={`h-3.5 w-3.5 shrink-0 ${
            isStreaming ? "animate-pulse text-[var(--accent)]" : "text-[var(--text-muted)]"
          }`}
        />
        <span className="truncate font-medium">{label}</span>
        {item.stepIndex ? (
          <span className="ml-auto font-mono text-[10px] text-[var(--text-muted)]">
            step {item.stepIndex}
          </span>
        ) : null}
      </button>
      {expanded && hasBody ? (
        <div className="border-t border-[var(--border-subtle)] px-3.5 py-2.5 font-mono text-[11.5px] leading-relaxed whitespace-pre-wrap text-[var(--text-secondary)]">
          {item.text}
        </div>
      ) : null}
    </div>
  );
}
