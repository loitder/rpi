import {
  AlertCircle,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Loader2,
  ShieldAlert,
  Terminal,
  Wrench,
  XCircle,
} from "lucide-react";
import { useState } from "react";
import type { ContentPart, Item, ToolOrigin } from "../../protocol/types";

type ToolCallItem = Extract<Item, { type: "tool_call" }>;

interface ToolCallCardProps {
  item: ToolCallItem;
  streamingArgs?: string;
  streamingOutput?: unknown[];
  defaultExpanded?: boolean;
}

function summarizeArgs(
  toolName: string,
  args: Record<string, unknown>,
  rawDelta?: string
): string {
  const command = typeof args.command === "string" ? args.command : null;
  const path =
    typeof args.path === "string"
      ? args.path
      : typeof args.file_path === "string"
      ? args.file_path
      : null;
  const pattern = typeof args.pattern === "string" ? args.pattern : null;

  if (command) return command.replace(/\s+/g, " ").trim();
  if (path && pattern) return `${pattern} in ${path}`;
  if (path) return path;
  if (pattern) return pattern;
  if (rawDelta && rawDelta.trim()) return rawDelta.slice(0, 80);

  const entries = Object.entries(args);
  if (entries.length === 0) return toolName;
  const first = entries[0];
  return `${first[0]}=${typeof first[1] === "string" ? first[1] : JSON.stringify(first[1])}`;
}

function originBadge(origin: ToolOrigin): string | null {
  if (origin.kind === "mcp") return `mcp:${origin.server}`;
  if (origin.kind === "extension") return `ext:${origin.name}`;
  if (origin.kind === "dynamic") return "dynamic";
  return null;
}

function renderOutputParts(parts?: ContentPart[] | null): string {
  if (!parts || parts.length === 0) return "";
  return parts
    .map((part) => {
      if (part.type === "text") return part.text;
      if (part.type === "file") {
        return `[file: ${part.path ?? part.uri ?? part.name ?? "attachment"}]`;
      }
      if (part.type === "image") return `[image: ${part.mediaType}]`;
      return JSON.stringify(part.data);
    })
    .join("\n");
}

function LightweightEditDiff({ oldText, newText }: { oldText: string; newText: string }) {
  const removed = oldText.split("\n");
  const added = newText.split("\n");
  return (
    <div className="overflow-x-auto rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-code)] font-mono text-[11.5px] leading-relaxed">
      {removed.map((line, idx) => (
        <div
          key={`r-${idx}`}
          className="px-2.5 py-0.5 whitespace-pre"
          style={{ backgroundColor: "var(--diff-del-bg)", color: "var(--diff-del-text)" }}
        >
          <span className="mr-2 select-none opacity-65">-</span>
          {line}
        </div>
      ))}
      {added.map((line, idx) => (
        <div
          key={`a-${idx}`}
          className="px-2.5 py-0.5 whitespace-pre"
          style={{ backgroundColor: "var(--diff-add-bg)", color: "var(--diff-add-text)" }}
        >
          <span className="mr-2 select-none opacity-65">+</span>
          {line}
        </div>
      ))}
    </div>
  );
}

export function ToolCallCard({
  item,
  streamingArgs,
  streamingOutput,
  defaultExpanded = false,
}: ToolCallCardProps) {
  const [expanded, setExpanded] = useState(defaultExpanded);

  const summary = summarizeArgs(
    item.toolName,
    item.arguments as Record<string, unknown>,
    streamingArgs
  );
  const badge = originBadge(item.origin);

  const statusIcon = (() => {
    switch (item.status) {
      case "in_progress":
        return <Loader2 className="h-3.5 w-3.5 shrink-0 animate-spin text-[var(--accent)]" />;
      case "awaiting_approval":
        return (
          <ShieldAlert
            className="h-3.5 w-3.5 shrink-0"
            style={{ color: "var(--warning-text)" }}
          />
        );
      case "completed":
        return item.isError ? (
          <AlertCircle
            className="h-3.5 w-3.5 shrink-0"
            style={{ color: "var(--danger-text)" }}
          />
        ) : (
          <CheckCircle2
            className="h-3.5 w-3.5 shrink-0"
            style={{ color: "var(--success-text)" }}
          />
        );
      case "denied":
        return (
          <XCircle className="h-3.5 w-3.5 shrink-0" style={{ color: "var(--warning-text)" }} />
        );
      case "failed":
        return (
          <XCircle className="h-3.5 w-3.5 shrink-0" style={{ color: "var(--danger-text)" }} />
        );
      case "cancelled":
        return <XCircle className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />;
      default:
        return <Wrench className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />;
    }
  })();

  const argsRecord = item.arguments as Record<string, unknown>;
  const isEditWithStrings =
    item.toolName === "edit" &&
    typeof argsRecord.old_text === "string" &&
    typeof argsRecord.new_text === "string";
  const isEditAltStrings =
    item.toolName === "edit" &&
    typeof argsRecord.oldText === "string" &&
    typeof argsRecord.newText === "string";

  const liveStreamText =
    streamingOutput && streamingOutput.length > 0
      ? streamingOutput
          .map((chunk) =>
            typeof chunk === "string"
              ? chunk
              : chunk && typeof chunk === "object" && "text" in chunk
              ? String((chunk as { text: unknown }).text)
              : JSON.stringify(chunk)
          )
          .join("")
      : "";

  const settledOutput = renderOutputParts(item.output);
  const displayOutput = settledOutput || liveStreamText;

  const containerStyle =
    item.status === "awaiting_approval"
      ? {
          borderColor: "var(--warning-border)",
          backgroundColor: "var(--warning-bg)",
        }
      : item.isError || item.status === "failed"
      ? {
          borderColor: "var(--danger-border)",
          backgroundColor: "var(--danger-bg)",
        }
      : {
          borderColor: "var(--border-subtle)",
          backgroundColor: "var(--bg-surface-subtle)",
        };

  return (
    <div
      className="my-1.5 overflow-hidden rounded-xl border transition-colors"
      style={containerStyle}
    >
      <button
        type="button"
        onClick={() => setExpanded((prev) => !prev)}
        className="flex w-full items-center gap-2 px-3 py-1.5 text-left text-xs transition hover:bg-[var(--bg-surface-hover)]/60"
      >
        {expanded ? (
          <ChevronDown className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
        ) : (
          <ChevronRight className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
        )}
        {statusIcon}
        {item.toolName === "bash" ? (
          <Terminal className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
        ) : null}
        <span className="font-mono font-semibold text-[var(--text-primary)]">{item.toolName}</span>
        {badge ? (
          <span className="rounded-md bg-[var(--bg-surface)] px-1.5 py-0.5 font-mono text-[10px] text-[var(--text-secondary)]">
            {badge}
          </span>
        ) : null}
        <span className="min-w-0 flex-1 truncate font-mono text-[11.5px] text-[var(--text-secondary)]">
          {summary}
        </span>
        {item.approvalOutcome ? (
          <span className="rounded-md border border-[var(--border-subtle)] bg-[var(--bg-surface)] px-1.5 py-0.5 text-[10px] text-[var(--text-muted)]">
            {item.approvalOutcome}
          </span>
        ) : null}
      </button>

      {expanded ? (
        <div className="space-y-2.5 border-t border-[var(--border-subtle)] bg-[var(--bg-surface)]/70 px-3.5 py-3 text-xs">
          {isEditWithStrings ? (
            <LightweightEditDiff
              oldText={argsRecord.old_text as string}
              newText={argsRecord.new_text as string}
            />
          ) : isEditAltStrings ? (
            <LightweightEditDiff
              oldText={argsRecord.oldText as string}
              newText={argsRecord.newText as string}
            />
          ) : (
            <div>
              <div className="mb-1 text-[10px] font-semibold uppercase tracking-wider text-[var(--text-muted)]">
                Arguments
              </div>
              <pre className="max-h-56 overflow-auto rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-code)] p-2.5 font-mono text-[11.5px] text-[var(--text-secondary)]">
                {Object.keys(argsRecord).length > 0
                  ? JSON.stringify(argsRecord, null, 2)
                  : streamingArgs || "{}"}
              </pre>
            </div>
          )}

          {displayOutput ? (
            <div>
              <div className="mb-1 flex items-center justify-between text-[10px] font-semibold uppercase tracking-wider text-[var(--text-muted)]">
                <span>{settledOutput ? "Output" : "Live Output"}</span>
                {item.isError ? (
                  <span style={{ color: "var(--danger-text)" }}>error</span>
                ) : null}
              </div>
              <pre
                className="max-h-80 overflow-auto rounded-lg border p-2.5 font-mono text-[11.5px] whitespace-pre-wrap break-words"
                style={
                  item.isError
                    ? {
                        borderColor: "var(--danger-border)",
                        backgroundColor: "var(--danger-bg)",
                        color: "var(--danger-text)",
                      }
                    : {
                        borderColor: "var(--border-subtle)",
                        backgroundColor: "var(--bg-code)",
                        color: "var(--text-secondary)",
                      }
                }
              >
                {displayOutput}
              </pre>
            </div>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}
