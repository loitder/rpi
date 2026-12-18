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
  loading: boolean;
  isBusy: boolean;
}

export function Timeline({
  sessionId,
  items,
  streamingToolArgs,
  streamingToolOutput,
  loading,
  isBusy,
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
      <div className="flex flex-1 items-center justify-center text-sm text-zinc-500">
        <Loader2 className="mr-2 h-4 w-4 animate-spin" />
        Loading session history...
      </div>
    );
  }

  if (items.length === 0) {
    return (
      <div className="flex flex-1 flex-col items-center justify-center px-6 text-center">
        <div className="mb-3 flex h-11 w-11 items-center justify-center rounded-xl border border-zinc-800 bg-zinc-900/70">
          <MessageSquarePlus className="h-5 w-5 text-zinc-400" />
        </div>
        <h3 className="text-sm font-medium text-zinc-200">Ready when you are</h3>
        <p className="mt-1 max-w-sm text-xs text-zinc-500">
          Type a prompt below, paste a screenshot, or type <code className="font-mono text-zinc-300">/</code> to invoke a workspace skill.
        </p>
      </div>
    );
  }

  return (
    <div className="relative flex-1 overflow-hidden">
      <div
        ref={parentRef}
        onScroll={handleScroll}
        className="h-full overflow-y-auto px-6 py-4"
      >
        <div
          className="relative mx-auto max-w-3xl"
          style={{ height: `${virtualizer.getTotalSize()}px` }}
        >
          {virtualizer.getVirtualItems().map((vItem) => {
            const item = items[vItem.index];
            if (!item) return null;
            return (
              <div
                key={vItem.key}
                data-index={vItem.index}
                ref={virtualizer.measureElement}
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
                })}
              </div>
            );
          })}
        </div>

        {isBusy ? (
          <div className="mx-auto mt-3 flex max-w-3xl items-center gap-2 text-xs text-zinc-500">
            <Loader2 className="h-3.5 w-3.5 animate-spin text-sky-400" />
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
          className="absolute right-6 bottom-4 inline-flex items-center gap-1.5 rounded-full border border-zinc-700 bg-zinc-900/95 px-3 py-1.5 text-xs text-zinc-200 shadow-lg backdrop-blur transition hover:bg-zinc-800"
        >
          <ArrowDown className="h-3.5 w-3.5" />
          <span>Latest</span>
        </button>
      ) : null}
    </div>
  );
}
