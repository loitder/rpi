import { useVirtualizer } from "@tanstack/react-virtual";
import { ArrowDown, Loader2, MessageSquarePlus } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import type { Item } from "../protocol/types";
import { renderTimelineItem } from "./items/registry";

interface TimelineProps {
  sessionId: string;
  items: Item[];
  streamingToolArgs: Record<string, string>;
  streamingToolOutput: Record<string, unknown[]>;
  highlightedItemId?: string | null;
  loading: boolean;
  isBusy: boolean;
  contentWidthClass: string;
  defaultExpandReasoning: boolean;
  defaultExpandTools: boolean;
}

export function Timeline({
  sessionId,
  items,
  streamingToolArgs,
  streamingToolOutput,
  highlightedItemId,
  loading,
  isBusy,
  contentWidthClass,
  defaultExpandReasoning,
  defaultExpandTools,
}: TimelineProps) {
  const parentRef = useRef<HTMLDivElement>(null);
  const [stickToBottom, setStickToBottom] = useState(true);

  const virtualizer = useVirtualizer({
    count: items.length,
    getScrollElement: () => parentRef.current,
    estimateSize: () => 88,
    overscan: 8,
    getItemKey: (idx) => items[idx]?.id ?? idx,
  });

  // Reset stickiness when switching sessions.
  useEffect(() => {
    setStickToBottom(true);
  }, [sessionId]);

  // Scroll to highlighted item when jumping from Context Browser or Conversation Tree.
  useEffect(() => {
    if (!highlightedItemId || items.length === 0) return;
    const idx = items.findIndex((it) => it.id === highlightedItemId);
    if (idx < 0) return;
    setStickToBottom(false);
    virtualizer.scrollToIndex(idx, { align: "center" });
  }, [highlightedItemId, items, virtualizer]);

  // Auto-follow bottom when streaming or new items arrive.
  useEffect(() => {
    if (!stickToBottom || items.length === 0) return;
    const el = parentRef.current;
    if (!el) return;
    window.requestAnimationFrame(() => {
      el.scrollTop = el.scrollHeight;
    });
  }, [items, streamingToolOutput, stickToBottom]);

  const handleScroll = () => {
    const el = parentRef.current;
    if (!el) return;
    const distanceFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
    setStickToBottom(distanceFromBottom < 80);
  };

  if (loading && items.length === 0) {
    return (
      <div className="flex flex-1 items-center justify-center text-sm text-[var(--text-muted)]">
        <Loader2 className="mr-2 h-4 w-4 animate-spin text-[var(--accent)]" />
        Loading session history...
      </div>
    );
  }

  if (items.length === 0) {
    return (
      <div className="flex flex-1 flex-col items-center justify-center px-6 text-center">
        <div
          className="mb-3.5 flex h-11 w-11 items-center justify-center rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)]"
          style={{ boxShadow: "var(--shadow-card)" }}
        >
          <MessageSquarePlus className="h-5 w-5 text-[var(--accent)]" />
        </div>
        <h3 className="text-sm font-semibold text-[var(--text-primary)]">Ready when you are</h3>
        <p className="mt-1.5 max-w-sm text-xs leading-relaxed text-[var(--text-secondary)]">
          Type a prompt below, paste a screenshot, or type{" "}
          <code className="rounded bg-[var(--bg-surface-subtle)] px-1.5 py-0.5 font-mono text-[11px] text-[var(--text-primary)]">
            /
          </code>{" "}
          to invoke a workspace skill.
        </p>
        <div className="mt-4 flex flex-wrap items-center justify-center gap-2 text-[11px] text-[var(--text-muted)]">
          <span className="inline-flex items-center gap-1 rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-surface)] px-2 py-1">
            <kbd className="font-mono text-[10px] text-[var(--text-secondary)]">⌘K</kbd>
            Palette
          </span>
          <span className="inline-flex items-center gap-1 rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-surface)] px-2 py-1">
            <kbd className="font-mono text-[10px] text-[var(--text-secondary)]">⇧Tab</kbd>
            Auto / Read-only
          </span>
          <span className="inline-flex items-center gap-1 rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-surface)] px-2 py-1">
            <kbd className="font-mono text-[10px] text-[var(--text-secondary)]">⌘,</kbd>
            Settings
          </span>
        </div>
      </div>
    );
  }

  return (
    <div className="relative flex-1 overflow-hidden">
      <div ref={parentRef} onScroll={handleScroll} className="h-full overflow-y-auto px-6 py-5">
        <div
          className={`relative mx-auto ${contentWidthClass}`}
          style={{ height: `${virtualizer.getTotalSize()}px` }}
        >
          {virtualizer.getVirtualItems().map((vItem) => {
            const item = items[vItem.index];
            if (!item) return null;
            const isHighlighted = highlightedItemId === item.id;
            return (
              <div
                key={vItem.key}
                data-index={vItem.index}
                ref={virtualizer.measureElement}
                className={
                  isHighlighted
                    ? "rounded-xl ring-2 ring-[var(--accent)] transition-all"
                    : undefined
                }
                style={{
                  position: "absolute",
                  top: 0,
                  left: 0,
                  width: "100%",
                  transform: `translateY(${vItem.start}px)`,
                }}
              >
                {renderTimelineItem(item, {
                  streamingArgs: streamingToolArgs[item.id],
                  streamingOutput: streamingToolOutput[item.id],
                  defaultExpandReasoning,
                  defaultExpandTools,
                })}
              </div>
            );
          })}
        </div>

        {isBusy ? (
          <div
            className={`mx-auto mt-3 flex ${contentWidthClass} items-center gap-2 text-xs text-[var(--text-muted)]`}
          >
            <Loader2 className="h-3.5 w-3.5 animate-spin text-[var(--accent)]" />
            <span>Working...</span>
          </div>
        ) : null}
      </div>

      {!stickToBottom ? (
        <button
          type="button"
          onClick={() => {
            setStickToBottom(true);
            const el = parentRef.current;
            if (el) el.scrollTo({ top: el.scrollHeight, behavior: "smooth" });
          }}
          className="absolute right-6 bottom-4 inline-flex items-center gap-1.5 rounded-full border border-[var(--border-default)] bg-[var(--bg-surface)]/95 px-3 py-1.5 text-xs font-medium text-[var(--text-primary)] backdrop-blur transition hover:bg-[var(--bg-surface-hover)]"
          style={{ boxShadow: "var(--shadow-card)" }}
        >
          <ArrowDown className="h-3.5 w-3.5" />
          <span>Latest</span>
        </button>
      ) : null}
    </div>
  );
}
