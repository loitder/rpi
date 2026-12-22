import {
  FolderPlus,
  Gauge,
  GitBranch,
  MessageSquare,
  Palette,
  Plus,
  Scissors,
  Search,
  Server,
  Settings,
} from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { useDesktopStore } from "../store";

export function CommandPalette() {
  const open = useDesktopStore((s) => s.commandPaletteOpen);
  const setOpen = useDesktopStore((s) => s.setCommandPaletteOpen);
  const sessions = useDesktopStore((s) => s.sessions);
  const sessionOrder = useDesktopStore((s) => s.sessionOrder);
  const activeSessionId = useDesktopStore((s) => s.activeSessionId);
  const selectSession = useDesktopStore((s) => s.selectSession);
  const createSession = useDesktopStore((s) => s.createSession);
  const addWorkspace = useDesktopStore((s) => s.addWorkspace);
  const openSettings = useDesktopStore((s) => s.openSettings);
  const setActiveStageView = useDesktopStore((s) => s.setActiveStageView);
  const pruneSession = useDesktopStore((s) => s.pruneSession);

  const [query, setQuery] = useState("");
  const [selectedIdx, setSelectedIdx] = useState(0);

  useEffect(() => {
    if (open) {
      setQuery("");
      setSelectedIdx(0);
    }
  }, [open]);

  const items = useMemo(() => {
    const q = query.trim().toLowerCase();
    const activeCwd = activeSessionId ? sessions[activeSessionId]?.cwd : undefined;

    const actions: Array<{
      id: string;
      label: string;
      sublabel: string;
      kind: "action" | "session";
      run: () => void;
    }> = [];

    if (activeCwd && activeSessionId) {
      actions.push(
        {
          id: "action:new-session",
          label: "New session in current workspace",
          sublabel: activeCwd,
          kind: "action",
          run: () => {
            setOpen(false);
            void createSession(activeCwd);
          },
        },
        {
          id: "action:view-context",
          label: "Context Observability & Budget Dashboard",
          sublabel: "Inspect 12-way token breakdown, prompt cache prefix, prune & compact",
          kind: "action",
          run: () => {
            setOpen(false);
            setActiveStageView("context");
          },
        },
        {
          id: "action:view-tree",
          label: "Conversation Tree (DAG) Workbench",
          sublabel: "Browse immutable branches, checkout nodes, or fork session",
          kind: "action",
          run: () => {
            setOpen(false);
            setActiveStageView("tree");
          },
        },
        {
          id: "action:view-chat",
          label: "Chat Timeline",
          sublabel: "Return to conversation timeline and composer",
          kind: "action",
          run: () => {
            setOpen(false);
            setActiveStageView("chat");
          },
        },
        {
          id: "action:prune-session",
          label: "Prune Aged Tool Outputs",
          sublabel: "Cache-aware tool output pruning for current session",
          kind: "action",
          run: () => {
            setOpen(false);
            void pruneSession(activeSessionId);
          },
        }
      );
    }

    actions.push(
      {
        id: "action:add-workspace",
        label: "Add workspace folder...",
        sublabel: "Open native directory picker",
        kind: "action",
        run: () => {
          setOpen(false);
          void addWorkspace().then((dir) => {
            if (dir) void createSession(dir);
          });
        },
      },
      {
        id: "action:appearance",
        label: "Appearance & Theme Settings",
        sublabel: "Switch light/dark palettes, accent color, font size, reading width",
        kind: "action",
        run: () => {
          setOpen(false);
          openSettings("appearance");
        },
      },
      {
        id: "action:models",
        label: "Models & Providers",
        sublabel: "Configure providers, fetch models, choose default model",
        kind: "action",
        run: () => {
          setOpen(false);
          openSettings("models");
        },
      },
      {
        id: "action:runtime",
        label: "Runtime & Safety Defaults",
        sublabel: "Default permission mode, OS sandbox, max steps & idle unload",
        kind: "action",
        run: () => {
          setOpen(false);
          openSettings("runtime");
        },
      },
      {
        id: "action:connections",
        label: "Daemon & Remote Connections",
        sublabel: "Switch profiles, view daemon logs, restart local daemon",
        kind: "action",
        run: () => {
          setOpen(false);
          openSettings("connections");
        },
      }
    );

    for (const sid of sessionOrder) {
      const s = sessions[sid];
      if (!s) continue;
      actions.push({
        id: `session:${s.id}`,
        label: s.title || s.id,
        sublabel: `${s.cwd} · ${s.model.id}`,
        kind: "session",
        run: () => {
          setOpen(false);
          void selectSession(s.id);
        },
      });
    }

    if (!q) return actions.slice(0, 14);
    return actions
      .filter(
        (item) =>
          item.label.toLowerCase().includes(q) || item.sublabel.toLowerCase().includes(q)
      )
      .slice(0, 14);
  }, [
    query,
    sessions,
    sessionOrder,
    activeSessionId,
    setOpen,
    createSession,
    addWorkspace,
    selectSession,
    openSettings,
    setActiveStageView,
    pruneSession,
  ]);

  if (!open) return null;

  return (
    <div
      onClick={() => setOpen(false)}
      className="fixed inset-0 z-50 flex items-start justify-center pt-[14vh] backdrop-blur-xs"
      style={{ backgroundColor: "var(--bg-overlay)" }}
    >
      <div
        onClick={(e) => e.stopPropagation()}
        className="w-full max-w-xl overflow-hidden rounded-2xl border border-[var(--border-default)] bg-[var(--bg-surface)]"
        style={{ boxShadow: "var(--shadow-modal)" }}
      >
        <div className="flex items-center gap-2.5 border-b border-[var(--border-subtle)] px-4 py-3">
          <Search className="h-4 w-4 text-[var(--text-muted)]" />
          <input
            autoFocus
            value={query}
            onChange={(e) => {
              setQuery(e.target.value);
              setSelectedIdx(0);
            }}
            onKeyDown={(e) => {
              if (e.key === "Escape") {
                setOpen(false);
              } else if (e.key === "ArrowDown") {
                e.preventDefault();
                setSelectedIdx((i) => (items.length ? (i + 1) % items.length : 0));
              } else if (e.key === "ArrowUp") {
                e.preventDefault();
                setSelectedIdx((i) => (items.length ? (i - 1 + items.length) % items.length : 0));
              } else if (e.key === "Enter" && items[selectedIdx]) {
                e.preventDefault();
                items[selectedIdx].run();
              }
            }}
            placeholder="Jump to session or run a command..."
            className="flex-1 bg-transparent text-sm text-[var(--text-primary)] placeholder-[var(--text-muted)] focus:outline-none"
          />
          <kbd className="rounded-md bg-[var(--bg-surface-subtle)] px-1.5 py-0.5 font-mono text-[10px] text-[var(--text-muted)]">
            ESC
          </kbd>
        </div>

        <div className="max-h-80 overflow-y-auto p-1.5">
          {items.length === 0 ? (
            <div className="py-8 text-center text-xs text-[var(--text-muted)]">
              No matches found.
            </div>
          ) : (
            items.map((item, idx) => (
              <button
                key={item.id}
                type="button"
                onClick={item.run}
                onMouseEnter={() => setSelectedIdx(idx)}
                className={`flex w-full items-center gap-3 rounded-xl px-3 py-2 text-left text-xs transition ${
                  idx === selectedIdx
                    ? "bg-[var(--bg-surface-hover)] text-[var(--text-primary)]"
                    : "text-[var(--text-secondary)] hover:bg-[var(--bg-surface-subtle)]"
                }`}
              >
                {item.id === "action:new-session" ? (
                  <Plus className="h-3.5 w-3.5 shrink-0 text-[var(--accent)]" />
                ) : item.id === "action:view-context" ? (
                  <Gauge className="h-3.5 w-3.5 shrink-0 text-[var(--accent)]" />
                ) : item.id === "action:view-tree" ? (
                  <GitBranch className="h-3.5 w-3.5 shrink-0 text-[var(--accent)]" />
                ) : item.id === "action:prune-session" ? (
                  <Scissors className="h-3.5 w-3.5 shrink-0 text-[var(--accent)]" />
                ) : item.id === "action:add-workspace" ? (
                  <FolderPlus className="h-3.5 w-3.5 shrink-0 text-[var(--accent)]" />
                ) : item.id === "action:appearance" ? (
                  <Palette className="h-3.5 w-3.5 shrink-0 text-[var(--accent)]" />
                ) : item.id === "action:connections" ? (
                  <Server className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
                ) : item.id === "action:models" || item.id === "action:runtime" ? (
                  <Settings className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
                ) : (
                  <MessageSquare className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
                )}
                <div className="min-w-0 flex-1">
                  <div className="truncate font-medium text-[var(--text-primary)]">
                    {item.label}
                  </div>
                  <div className="truncate font-mono text-[10.5px] text-[var(--text-muted)]">
                    {item.sublabel}
                  </div>
                </div>
              </button>
            ))
          )}
        </div>
      </div>
    </div>
  );
}
