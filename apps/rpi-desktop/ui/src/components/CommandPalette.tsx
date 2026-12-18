import { FolderPlus, MessageSquare, Plus, Search, Server, Settings } from "lucide-react";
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
  const setConnectionModalOpen = useDesktopStore((s) => s.setConnectionModalOpen);
  const setSettingsModalOpen = useDesktopStore((s) => s.setSettingsModalOpen);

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

    if (activeCwd) {
      actions.push({
        id: "action:new-session",
        label: "New session in current workspace",
        sublabel: activeCwd,
        kind: "action",
        run: () => {
          setOpen(false);
          void createSession(activeCwd);
        },
      });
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
        id: "action:connections",
        label: "Manage Daemon & Remote Connections",
        sublabel: "Switch profiles, view daemon logs, restart daemon",
        kind: "action",
        run: () => {
          setOpen(false);
          setConnectionModalOpen(true);
        },
      },
      {
        id: "action:settings",
        label: "Open Host Settings",
        sublabel: "Edit $RPI_HOME/config.toml providers, defaults, sandbox",
        kind: "action",
        run: () => {
          setOpen(false);
          setSettingsModalOpen(true);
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
    setConnectionModalOpen,
    setSettingsModalOpen,
  ]);

  if (!open) return null;

  return (
    <div
      onClick={() => setOpen(false)}
      className="fixed inset-0 z-50 flex items-start justify-center bg-black/65 pt-[14vh] backdrop-blur-xs"
    >
      <div
        onClick={(e) => e.stopPropagation()}
        className="w-full max-w-xl overflow-hidden rounded-2xl border border-zinc-800 bg-zinc-900 shadow-2xl"
      >
        <div className="flex items-center gap-2.5 border-b border-zinc-800 px-4 py-3">
          <Search className="h-4 w-4 text-zinc-500" />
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
            className="flex-1 bg-transparent text-sm text-zinc-100 placeholder-zinc-500 focus:outline-none"
          />
          <kbd className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400">
            ESC
          </kbd>
        </div>

        <div className="max-h-80 overflow-y-auto p-1.5">
          {items.length === 0 ? (
            <div className="py-8 text-center text-xs text-zinc-500">No matches found.</div>
          ) : (
            items.map((item, idx) => (
              <button
                key={item.id}
                type="button"
                onClick={item.run}
                onMouseEnter={() => setSelectedIdx(idx)}
                className={`flex w-full items-center gap-3 rounded-lg px-3 py-2 text-left text-xs ${
                  idx === selectedIdx
                    ? "bg-zinc-800 text-zinc-100"
                    : "text-zinc-300 hover:bg-zinc-800/50"
                }`}
              >
                {item.id === "action:new-session" ? (
                  <Plus className="h-3.5 w-3.5 shrink-0 text-sky-400" />
                ) : item.id === "action:add-workspace" ? (
                  <FolderPlus className="h-3.5 w-3.5 shrink-0 text-sky-400" />
                ) : item.id === "action:connections" ? (
                  <Server className="h-3.5 w-3.5 shrink-0 text-zinc-400" />
                ) : item.id === "action:settings" ? (
                  <Settings className="h-3.5 w-3.5 shrink-0 text-zinc-400" />
                ) : (
                  <MessageSquare className="h-3.5 w-3.5 shrink-0 text-zinc-500" />
                )}
                <div className="min-w-0 flex-1">
                  <div className="truncate font-medium">{item.label}</div>
                  <div className="truncate font-mono text-[10.5px] text-zinc-500">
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
