import { Check, GitBranch, GitCommit, GitFork, RefreshCw } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import type { Item, Session, SessionTreeNode } from "../../protocol/types";
import { useDesktopStore, type SessionViewState } from "../../store";

interface TreeTabProps {
  session: Session;
  view: SessionViewState;
}

function previewItemText(node: SessionTreeNode): string {
  const item: Item | null | undefined = node.item;
  if (!item) return `${node.itemType} (${node.itemId})`;
  switch (item.type) {
    case "user_message":
    case "assistant_message": {
      const txt = item.content
        .filter((p) => p.type === "text")
        .map((p) => p.text)
        .join(" ")
        .trim();
      return txt || `[${item.type}]`;
    }
    case "tool_call":
      return `${item.toolName}(${JSON.stringify(item.arguments).slice(0, 60)})`;
    case "reasoning":
      return item.summary ?? item.text?.slice(0, 80) ?? "reasoning";
    case "compaction":
      return `compaction: ${item.summary.slice(0, 80)}`;
    case "custom":
      return `custom:${item.kind}`;
    default:
      return node.itemType;
  }
}

export function TreeTab({ session, view }: TreeTabProps) {
  const loadSessionTree = useDesktopStore((s) => s.loadSessionTree);
  const checkoutBranch = useDesktopStore((s) => s.checkoutBranch);
  const forkSession = useDesktopStore((s) => s.forkSession);

  const [selectedId, setSelectedId] = useState<string | null>(null);

  useEffect(() => {
    void loadSessionTree(session.id);
  }, [session.id, loadSessionTree]);

  const tree = view.tree;
  const isIdle = session.status === "idle" || !session.loaded;

  const enrichedNodes = useMemo(() => {
    if (!tree) return [];
    const byId = new Map<string, SessionTreeNode>();
    const childCount = new Map<string, number>();
    for (const n of tree.nodes) {
      byId.set(n.itemId, n);
      const parentKey = n.parentItemId ?? "__root__";
      childCount.set(parentKey, (childCount.get(parentKey) ?? 0) + 1);
    }

    const depthOf = (node: SessionTreeNode): number => {
      let depth = 0;
      let cur = node.parentItemId;
      const seen = new Set<string>();
      while (cur && !seen.has(cur) && depth < 12) {
        seen.add(cur);
        const p = byId.get(cur);
        if (!p) break;
        if ((childCount.get(cur) ?? 0) > 1) {
          depth += 1;
        }
        cur = p.parentItemId;
      }
      return depth;
    };

    return tree.nodes.map((node) => ({
      node,
      indent: depthOf(node),
      isBranchPoint: (childCount.get(node.itemId) ?? 0) > 1,
    }));
  }, [tree]);

  const selectedNode = useMemo(
    () => tree?.nodes.find((n) => n.itemId === selectedId) ?? null,
    [tree, selectedId]
  );

  return (
    <div className="flex h-full flex-col gap-3 text-xs">
      <div className="flex items-center justify-between">
        <div className="flex items-center gap-1.5 text-[var(--text-secondary)]">
          <GitBranch className="h-3.5 w-3.5 text-[var(--accent)]" />
          <span>{tree ? `${tree.nodes.length} nodes` : "Loading tree..."}</span>
        </div>
        <div className="flex items-center gap-1.5">
          <button
            type="button"
            disabled={!isIdle}
            onClick={() => void checkoutBranch(session.id, null)}
            title="Check out empty root context (while idle)"
            className="rounded-lg border border-[var(--border-default)] bg-[var(--bg-surface)] px-2 py-1 text-[11px] text-[var(--text-secondary)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)] disabled:opacity-40"
          >
            Checkout Root
          </button>
          <button
            type="button"
            onClick={() => void loadSessionTree(session.id)}
            className="rounded-lg p-1 text-[var(--text-muted)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
          >
            <RefreshCw className="h-3.5 w-3.5" />
          </button>
        </div>
      </div>

      {/* Tree Node List */}
      <div className="flex-1 space-y-1 overflow-y-auto pr-1">
        {!tree || enrichedNodes.length === 0 ? (
          <div className="py-8 text-center text-[var(--text-muted)]">
            No committed items in this conversation tree yet.
          </div>
        ) : (
          enrichedNodes.map(({ node, indent, isBranchPoint }) => {
            const isHead = tree.headItemId === node.itemId;
            const isSelected = selectedId === node.itemId;

            return (
              <button
                key={node.itemId}
                type="button"
                onClick={() => setSelectedId(node.itemId)}
                style={{
                  paddingLeft: `${8 + indent * 14}px`,
                  ...(isSelected
                    ? {
                        borderColor: "var(--accent-border)",
                        backgroundColor: "var(--accent-soft)",
                      }
                    : {}),
                }}
                className={`flex w-full items-center gap-2 rounded-xl border px-2 py-1.5 text-left transition ${
                  isSelected
                    ? "text-[var(--text-primary)]"
                    : node.onActivePath
                    ? "border-[var(--border-subtle)] bg-[var(--bg-surface)] text-[var(--text-primary)] hover:border-[var(--border-default)]"
                    : "border-transparent bg-transparent text-[var(--text-muted)] hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-secondary)]"
                }`}
              >
                <GitCommit
                  className="h-3.5 w-3.5 shrink-0"
                  style={{
                    color: isHead
                      ? "var(--success-text)"
                      : node.onActivePath
                      ? "var(--accent)"
                      : "var(--text-muted)",
                  }}
                />
                <div className="min-w-0 flex-1">
                  <div className="flex items-center gap-1.5">
                    <span className="font-mono text-[10.5px] font-medium">{node.itemType}</span>
                    {isHead ? (
                      <span
                        className="rounded px-1 font-mono text-[9.5px] font-semibold"
                        style={{
                          backgroundColor: "var(--success-bg)",
                          color: "var(--success-text)",
                        }}
                      >
                        HEAD
                      </span>
                    ) : null}
                    {isBranchPoint ? (
                      <span className="rounded bg-[var(--accent-soft)] px-1 font-mono text-[9.5px] text-[var(--accent-text)]">
                        branch
                      </span>
                    ) : null}
                  </div>
                  <div className="truncate text-[11px] opacity-80">{previewItemText(node)}</div>
                </div>
              </button>
            );
          })
        )}
      </div>

      {/* Selected Node Preview & Actions */}
      {selectedNode ? (
        <div className="shrink-0 rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-3.5">
          <div className="flex items-center justify-between">
            <span className="font-mono text-[11px] font-semibold text-[var(--text-primary)]">
              {selectedNode.itemId}
            </span>
            <span className="font-mono text-[10px] text-[var(--text-muted)]">
              {selectedNode.stepIndex ? `step ${selectedNode.stepIndex}` : selectedNode.itemType}
            </span>
          </div>
          <p className="mt-1.5 max-h-24 overflow-y-auto whitespace-pre-wrap text-[11.5px] text-[var(--text-secondary)]">
            {previewItemText(selectedNode)}
          </p>
          <div className="mt-3 flex items-center gap-2">
            <button
              type="button"
              disabled={!isIdle || tree?.headItemId === selectedNode.itemId}
              onClick={() => void checkoutBranch(session.id, selectedNode.itemId)}
              className="inline-flex flex-1 items-center justify-center gap-1.5 rounded-lg bg-[var(--accent)] px-2.5 py-1.5 text-xs font-medium text-[var(--accent-fg)] transition hover:bg-[var(--accent-hover)] disabled:opacity-40"
            >
              <Check className="h-3.5 w-3.5" />
              Checkout
            </button>
            <button
              type="button"
              onClick={() => void forkSession(session.id, selectedNode.itemId)}
              className="inline-flex flex-1 items-center justify-center gap-1.5 rounded-lg border border-[var(--border-default)] bg-[var(--bg-surface-subtle)] px-2.5 py-1.5 text-xs font-medium text-[var(--text-primary)] transition hover:bg-[var(--bg-surface-hover)]"
            >
              <GitFork className="h-3.5 w-3.5" />
              Fork Here
            </button>
          </div>
        </div>
      ) : null}
    </div>
  );
}
