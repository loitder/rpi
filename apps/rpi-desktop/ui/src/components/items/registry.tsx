import { ChevronDown, ChevronRight, Layers, Sparkles } from "lucide-react";
import { useState, type ReactNode } from "react";
import type { ContentPart, Item } from "../../protocol/types";
import { MarkdownView } from "./MarkdownView";
import { ReasoningCard } from "./ReasoningCard";
import { ToolCallCard } from "./ToolCallCard";

export interface ItemRenderContext {
  streamingArgs?: string;
  streamingOutput?: unknown[];
}

export type CustomItemRenderer = (
  item: Extract<Item, { type: "custom" }>,
  ctx: ItemRenderContext
) => ReactNode;

const customRenderers = new Map<string, CustomItemRenderer>();

/**
 * Registers a forward-compatible custom `Item` renderer keyed by `item.kind`
 * (used for future Stage 2+ / Stage 3 / Stage 4 screenshot and GUI action cards).
 */
export function registerCustomItemRenderer(kind: string, renderer: CustomItemRenderer): void {
  customRenderers.set(kind, renderer);
}

function renderImageSrc(part: Extract<ContentPart, { type: "image" }>): string | null {
  if (part.data) {
    return `data:${part.mediaType};base64,${part.data}`;
  }
  if (part.uri) {
    return part.uri;
  }
  return null;
}

function UserMessageView({ item }: { item: Extract<Item, { type: "user_message" }> }) {
  const texts = item.content.filter((p) => p.type === "text");
  const images = item.content.filter((p) => p.type === "image");
  const files = item.content.filter((p) => p.type === "file");

  return (
    <div className="my-3 flex justify-end">
      <div className="max-w-[82%] rounded-2xl border border-zinc-800 bg-zinc-900/90 px-4 py-2.5 shadow-sm">
        {item.delivery !== "prompt" ? (
          <div className="mb-1 inline-flex items-center rounded bg-sky-500/15 px-1.5 py-0.5 text-[10px] font-medium uppercase tracking-wider text-sky-300">
            {item.delivery === "steer" ? "Steer" : "Follow-up"}
          </div>
        ) : null}
        {texts.map((part, idx) => (
          <div
            key={`t-${idx}`}
            className="whitespace-pre-wrap text-[14px] leading-relaxed text-zinc-100"
          >
            {part.text}
          </div>
        ))}
        {images.length > 0 ? (
          <div className="mt-2 flex flex-wrap gap-2">
            {images.map((img, idx) => {
              const src = renderImageSrc(img);
              return src ? (
                <img
                  key={`img-${idx}`}
                  src={src}
                  alt="Attachment"
                  className="max-h-40 rounded-lg border border-zinc-700/80 object-contain"
                />
              ) : null;
            })}
          </div>
        ) : null}
        {files.length > 0 ? (
          <div className="mt-2 flex flex-wrap gap-1.5">
            {files.map((f, idx) => (
              <span
                key={`f-${idx}`}
                className="rounded border border-zinc-700 bg-zinc-800 px-2 py-0.5 font-mono text-[11px] text-zinc-300"
              >
                {f.name ?? f.path ?? f.uri ?? "file"}
              </span>
            ))}
          </div>
        ) : null}
      </div>
    </div>
  );
}

function AssistantMessageView({ item }: { item: Extract<Item, { type: "assistant_message" }> }) {
  const text = item.content
    .filter((p) => p.type === "text")
    .map((p) => p.text)
    .join("\n");
  const isCommentary = item.phase === "commentary";

  if (!text.trim() && item.status === "in_progress") {
    return (
      <div className="my-2 flex items-center gap-2 text-xs text-zinc-500">
        <Sparkles className="h-3.5 w-3.5 animate-pulse text-sky-400" />
        <span>Generating...</span>
      </div>
    );
  }

  return (
    <div className={isCommentary ? "my-1.5 pl-1" : "my-3 pl-1"}>
      <MarkdownView text={text} muted={isCommentary} />
    </div>
  );
}

function CompactionCard({ item }: { item: Extract<Item, { type: "compaction" }> }) {
  const [expanded, setExpanded] = useState(false);
  return (
    <div className="my-4">
      <div className="flex items-center gap-2">
        <div className="h-px flex-1 bg-zinc-800" />
        <button
          type="button"
          onClick={() => setExpanded((prev) => !prev)}
          className="inline-flex items-center gap-1.5 rounded-full border border-zinc-800 bg-zinc-900 px-3 py-1 text-[11px] text-zinc-400 transition hover:border-zinc-700 hover:text-zinc-200"
        >
          <Layers className="h-3 w-3 text-sky-400" />
          <span>Context compacted</span>
          {expanded ? <ChevronDown className="h-3 w-3" /> : <ChevronRight className="h-3 w-3" />}
        </button>
        <div className="h-px flex-1 bg-zinc-800" />
      </div>
      {expanded ? (
        <div className="mt-2 rounded-lg border border-zinc-800 bg-zinc-900/60 p-3 text-xs leading-relaxed whitespace-pre-wrap text-zinc-300">
          {item.summary}
        </div>
      ) : null}
    </div>
  );
}

function DefaultCustomCard({ item }: { item: Extract<Item, { type: "custom" }> }) {
  return (
    <div className="my-2 rounded-lg border border-zinc-800 bg-zinc-900/40 p-2.5 text-xs">
      <div className="mb-1 font-mono text-[11px] text-zinc-400">custom:{item.kind}</div>
      <pre className="overflow-auto font-mono text-[11px] text-zinc-300">
        {JSON.stringify(item.data, null, 2)}
      </pre>
    </div>
  );
}

export function renderTimelineItem(item: Item, ctx: ItemRenderContext): ReactNode {
  switch (item.type) {
    case "user_message":
      return <UserMessageView item={item} />;
    case "assistant_message":
      return <AssistantMessageView item={item} />;
    case "reasoning":
      return <ReasoningCard item={item} />;
    case "tool_call":
      return (
        <ToolCallCard
          item={item}
          streamingArgs={ctx.streamingArgs}
          streamingOutput={ctx.streamingOutput}
        />
      );
    case "compaction":
      return <CompactionCard item={item} />;
    case "custom": {
      const custom = customRenderers.get(item.kind);
      return custom ? custom(item, ctx) : <DefaultCustomCard item={item} />;
    }
    default:
      return null;
  }
}
