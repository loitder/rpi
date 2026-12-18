import { ChevronDown, ChevronRight, Layers, Sparkles } from "lucide-react";
import { useState, type ReactNode } from "react";
import type { ContentPart, Item } from "../../protocol/types";
import { MarkdownView } from "./MarkdownView";
import { ReasoningCard } from "./ReasoningCard";
import { ToolCallCard } from "./ToolCallCard";

export interface ItemRenderContext {
  streamingArgs?: string;
  streamingOutput?: unknown[];
  defaultExpandReasoning?: boolean;
  defaultExpandTools?: boolean;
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
    <div className="my-3.5 flex justify-end">
      <div
        className="max-w-[82%] rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-user-bubble)] px-4 py-2.5"
        style={{ boxShadow: "var(--shadow-xs)" }}
      >
        {item.delivery !== "prompt" ? (
          <div className="mb-1 inline-flex items-center rounded-md bg-[var(--accent-soft)] px-1.5 py-0.5 text-[10px] font-semibold uppercase tracking-wider text-[var(--accent-text)]">
            {item.delivery === "steer" ? "Steer" : "Follow-up"}
          </div>
        ) : null}
        {texts.map((part, idx) => (
          <div
            key={`t-${idx}`}
            className="whitespace-pre-wrap text-[var(--text-primary)]"
            style={{ fontSize: "var(--prose-size)", lineHeight: "var(--prose-leading)" }}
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
                  className="max-h-44 rounded-xl border border-[var(--border-default)] object-contain"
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
                className="rounded-md border border-[var(--border-default)] bg-[var(--bg-surface)] px-2 py-0.5 font-mono text-[11px] text-[var(--text-secondary)]"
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
      <div className="my-2 flex items-center gap-2 text-xs text-[var(--text-muted)]">
        <Sparkles className="h-3.5 w-3.5 animate-pulse text-[var(--accent)]" />
        <span>Generating...</span>
      </div>
    );
  }

  return (
    <div className={isCommentary ? "my-1.5 pl-1" : "my-3.5 pl-1"}>
      <MarkdownView text={text} muted={isCommentary} />
    </div>
  );
}

function CompactionCard({ item }: { item: Extract<Item, { type: "compaction" }> }) {
  const [expanded, setExpanded] = useState(false);
  return (
    <div className="my-4">
      <div className="flex items-center gap-2.5">
        <div className="h-px flex-1 bg-[var(--border-subtle)]" />
        <button
          type="button"
          onClick={() => setExpanded((prev) => !prev)}
          className="inline-flex items-center gap-1.5 rounded-full border border-[var(--border-subtle)] bg-[var(--bg-surface)] px-3 py-1 text-[11px] font-medium text-[var(--text-secondary)] transition hover:border-[var(--border-default)] hover:text-[var(--text-primary)]"
          style={{ boxShadow: "var(--shadow-xs)" }}
        >
          <Layers className="h-3 w-3 text-[var(--accent)]" />
          <span>Context compacted</span>
          {expanded ? <ChevronDown className="h-3 w-3" /> : <ChevronRight className="h-3 w-3" />}
        </button>
        <div className="h-px flex-1 bg-[var(--border-subtle)]" />
      </div>
      {expanded ? (
        <div className="mt-2.5 rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)] p-3.5 text-xs leading-relaxed whitespace-pre-wrap text-[var(--text-secondary)]">
          {item.summary}
        </div>
      ) : null}
    </div>
  );
}

function DefaultCustomCard({ item }: { item: Extract<Item, { type: "custom" }> }) {
  return (
    <div className="my-2 rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)] p-3 text-xs">
      <div className="mb-1 font-mono text-[11px] text-[var(--text-muted)]">custom:{item.kind}</div>
      <pre className="overflow-auto font-mono text-[11px] text-[var(--text-secondary)]">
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
      return (
        <ReasoningCard item={item} defaultExpanded={ctx.defaultExpandReasoning ?? false} />
      );
    case "tool_call":
      return (
        <ToolCallCard
          item={item}
          streamingArgs={ctx.streamingArgs}
          streamingOutput={ctx.streamingOutput}
          defaultExpanded={ctx.defaultExpandTools ?? false}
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
