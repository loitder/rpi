import { Brain, ChevronDown, ChevronRight } from "lucide-react";
import { useState } from "react";
import type { Item } from "../../protocol/types";

type ReasoningItem = Extract<Item, { type: "reasoning" }>;

export function ReasoningCard({ item }: { item: ReasoningItem }) {
  const isStreaming = item.status === "in_progress";
  const [expanded, setExpanded] = useState(false);

  const label = item.redacted
    ? "Reasoning (redacted)"
    : item.summary
    ? item.summary
    : isStreaming
    ? "Thinking..."
    : "Thought process";

  const hasBody = Boolean(item.text && item.text.trim().length > 0);

  return (
    <div className="my-1.5 rounded-lg border border-zinc-800/70 bg-zinc-900/40">
      <button
        type="button"
        onClick={() => hasBody && setExpanded((prev) => !prev)}
        className="flex w-full items-center gap-2 px-3 py-1.5 text-left text-xs text-zinc-400 transition hover:text-zinc-200"
      >
        {hasBody ? (
          expanded ? (
            <ChevronDown className="h-3.5 w-3.5 shrink-0 text-zinc-500" />
          ) : (
            <ChevronRight className="h-3.5 w-3.5 shrink-0 text-zinc-500" />
          )
        ) : (
          <span className="h-3.5 w-3.5 shrink-0" />
        )}
        <Brain
          className={`h-3.5 w-3.5 shrink-0 ${
            isStreaming ? "animate-pulse text-sky-400" : "text-zinc-500"
          }`}
        />
        <span className="truncate font-medium">{label}</span>
        {item.stepIndex ? (
          <span className="ml-auto font-mono text-[10px] text-zinc-600">step {item.stepIndex}</span>
        ) : null}
      </button>
      {expanded && hasBody ? (
        <div className="border-t border-zinc-800/60 px-3 py-2 font-mono text-[11.5px] leading-relaxed whitespace-pre-wrap text-zinc-400">
          {item.text}
        </div>
      ) : null}
    </div>
  );
}
