import {
  Archive,
  ArchiveRestore,
  ChevronDown,
  ChevronRight,
  FolderOpen,
  FolderPlus,
  GitFork,
  Loader2,
  MoreHorizontal,
  Pencil,
  Plus,
  PowerOff,
  Search,
  ShieldAlert,
  Trash2,
  X,
} from "lucide-react";
import { useMemo, useState } from "react";
import type { Session } from "../protocol/types";
import { useDesktopStore } from "../store";

function basename(path: string): string {
  const cleaned = path.replace(/\/+$/, "");
  const idx = cleaned.lastIndexOf("/");
  return idx >= 0 ? cleaned.slice(idx + 1) || cleaned : cleaned;
}

export function Sidebar() {
  const sessions = useDesktopStore((s) => s.sessions);
  const sessionOrder = useDesktopStore((s) => s.sessionOrder);
  const activeSessionId = useDesktopStore((s) => s.activeSessionId);
  const prefs = useDesktopStore((s) => s.prefs);
  const approvals = useDesktopStore((s) => s.approvals);
  const showArchived = useDesktopStore((s) => s.showArchived);

  const selectSession = useDesktopStore((s) => s.selectSession);
  const createSession = useDesktopStore((s) => s.createSession);
  const renameSession = useDesktopStore((s) => s.renameSession);
  const archiveSession = useDesktopStore((s) => s.archiveSession);
  const forkSession = useDesktopStore((s) => s.forkSession);
  const closeSession = useDesktopStore((s) => s.closeSession);
  const deleteSession = useDesktopStore((s) => s.deleteSession);
  const addWorkspace = useDesktopStore((s) => s.addWorkspace);
  const unpinWorkspace = useDesktopStore((s) => s.unpinWorkspace);
  const setShowArchived = useDesktopStore((s) => s.setShowArchived);
  const setCommandPaletteOpen = useDesktopStore((s) => s.setCommandPaletteOpen);
  const setApprovalDrawerOpen = useDesktopStore((s) => s.setApprovalDrawerOpen);

  const [collapsedGroups, setCollapsedGroups] = useState<Record<string, boolean>>({});
  const [menuSessionId, setMenuSessionId] = useState<string | null>(null);
  const [renamingId, setRenamingId] = useState<string | null>(null);
  const [renameDraft, setRenameDraft] = useState("");
  const [confirmDelete, setConfirmDelete] = useState<Session | null>(null);

  const pendingApprovalsCount = Object.keys(approvals).length;

  // Auto-discover workspaces from GET /v1/sessions cwd ∪ pinned workspaces in desktop.json.
  const workspaceGroups = useMemo(() => {
    const map = new Map<string, Session[]>();
    for (const pinned of prefs?.pinnedWorkspaces ?? []) {
      map.set(pinned, []);
    }
    for (const sid of sessionOrder) {
      const s = sessions[sid];
      if (!s) continue;
      const list = map.get(s.cwd) ?? [];
      list.push(s);
      map.set(s.cwd, list);
    }
    return Array.from(map.entries()).sort((a, b) => {
      const aLatest = a[1][0]?.updatedAt ?? "";
      const bLatest = b[1][0]?.updatedAt ?? "";
      if (aLatest !== bLatest) return bLatest > aLatest ? 1 : -1;
      return a[0].localeCompare(b[0]);
    });
  }, [sessions, sessionOrder, prefs?.pinnedWorkspaces]);

  const toggleGroup = (cwd: string) => {
    setCollapsedGroups((prev) => ({ ...prev, [cwd]: !prev[cwd] }));
  };

  const handleRenameCommit = async (sessionId: string) => {
    setRenamingId(null);
    if (renameDraft.trim()) {
      await renameSession(sessionId, renameDraft.trim());
    }
  };

  const handleDeleteConfirm = async () => {
    if (!confirmDelete) return;
    const target = confirmDelete;
    setConfirmDelete(null);
    const force = Boolean(target.activeRunId);
    try {
      await deleteSession(target.id, force);
    } catch {
      // Toast already surfaced by store.
    }
  };

  if (prefs?.sidebarCollapsed) {
    return null;
  }

  return (
    <aside className="flex h-full w-68 shrink-0 flex-col border-r border-zinc-800/80 bg-zinc-950">
      {/* Top Action Bar */}
      <div className="space-y-2 border-b border-zinc-800/80 p-3">
        <button
          type="button"
          onClick={() => setCommandPaletteOpen(true)}
          className="flex w-full items-center gap-2 rounded-lg border border-zinc-800 bg-zinc-900/70 px-2.5 py-1.5 text-xs text-zinc-400 transition hover:border-zinc-700 hover:text-zinc-200"
        >
          <Search className="h-3.5 w-3.5" />
          <span className="flex-1 text-left">Search sessions...</span>
          <kbd className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-zinc-500">
            ⌘K
          </kbd>
        </button>

        <div className="flex items-center justify-between gap-2">
          <button
            type="button"
            onClick={() => void addWorkspace()}
            className="inline-flex flex-1 items-center justify-center gap-1.5 rounded-lg border border-zinc-800 bg-zinc-900/50 px-2.5 py-1.5 text-xs font-medium text-zinc-300 transition hover:border-zinc-700 hover:bg-zinc-900 hover:text-zinc-100"
          >
            <FolderPlus className="h-3.5 w-3.5 text-sky-400" />
            Add Workspace
          </button>
          <button
            type="button"
            onClick={() => void setShowArchived(!showArchived)}
            title={showArchived ? "Hide archived sessions" : "Show archived sessions"}
            className={`rounded-lg border px-2 py-1.5 text-xs transition ${
              showArchived
                ? "border-sky-500/40 bg-sky-500/15 text-sky-300"
                : "border-zinc-800 text-zinc-500 hover:text-zinc-300"
            }`}
          >
            <Archive className="h-3.5 w-3.5" />
          </button>
        </div>
      </div>

      {/* Grouped Workspaces & Sessions */}
      <div className="flex-1 overflow-y-auto px-2 py-2">
        {workspaceGroups.length === 0 ? (
          <div className="px-3 py-8 text-center text-xs text-zinc-500">
            No workspaces yet. Click <span className="text-zinc-300">Add Workspace</span> to start
            a session.
          </div>
        ) : (
          workspaceGroups.map(([cwd, groupSessions]) => {
            const isCollapsed = Boolean(collapsedGroups[cwd]);
            const isPinnedEmpty =
              groupSessions.length === 0 && (prefs?.pinnedWorkspaces ?? []).includes(cwd);

            return (
              <div key={cwd} className="mb-3">
                {/* Workspace Group Header */}
                <div className="group flex items-center gap-1 rounded-md px-1.5 py-1 text-xs text-zinc-400 hover:bg-zinc-900/70">
                  <button
                    type="button"
                    onClick={() => toggleGroup(cwd)}
                    className="flex min-w-0 flex-1 items-center gap-1.5 text-left"
                    title={cwd}
                  >
                    {isCollapsed ? (
                      <ChevronRight className="h-3.5 w-3.5 shrink-0 text-zinc-600" />
                    ) : (
                      <ChevronDown className="h-3.5 w-3.5 shrink-0 text-zinc-600" />
                    )}
                    <FolderOpen className="h-3.5 w-3.5 shrink-0 text-zinc-500" />
                    <span className="truncate font-semibold text-zinc-300">{basename(cwd)}</span>
                    <span className="font-mono text-[10px] text-zinc-600">
                      {groupSessions.length}
                    </span>
                  </button>
                  <button
                    type="button"
                    onClick={() => void createSession(cwd)}
                    title={`New session in ${cwd}`}
                    className="rounded p-1 text-zinc-500 opacity-70 transition hover:bg-zinc-800 hover:text-zinc-100 group-hover:opacity-100"
                  >
                    <Plus className="h-3.5 w-3.5" />
                  </button>
                  {isPinnedEmpty ? (
                    <button
                      type="button"
                      onClick={() => void unpinWorkspace(cwd)}
                      title="Unpin empty workspace"
                      className="rounded p-1 text-zinc-600 opacity-0 transition hover:bg-zinc-800 hover:text-zinc-300 group-hover:opacity-100"
                    >
                      <X className="h-3 w-3" />
                    </button>
                  ) : null}
                </div>

                {/* Sessions list */}
                {!isCollapsed ? (
                  <div className="mt-0.5 space-y-0.5 pl-2">
                    {groupSessions.length === 0 ? (
                      <button
                        type="button"
                        onClick={() => void createSession(cwd)}
                        className="w-full rounded-lg px-2.5 py-1.5 text-left text-[11.5px] text-zinc-500 hover:bg-zinc-900 hover:text-zinc-300"
                      >
                        + Start first session
                      </button>
                    ) : (
                      groupSessions.map((session) => {
                        const isActive = session.id === activeSessionId;
                        const isMenuOpen = menuSessionId === session.id;
                        const isRenaming = renamingId === session.id;
                        const isArchived = Boolean(session.archivedAt);

                        return (
                          <div key={session.id} className="relative">
                            <div
                              onClick={() => {
                                if (!isRenaming) void selectSession(session.id);
                              }}
                              className={`group flex cursor-pointer items-center gap-2 rounded-lg px-2.5 py-1.5 text-xs transition ${
                                isActive
                                  ? "bg-zinc-800/90 text-zinc-100"
                                  : "text-zinc-400 hover:bg-zinc-900/90 hover:text-zinc-200"
                              }`}
                            >
                              {/* Status indicator */}
                              {session.status === "busy" || session.status === "cancelling" ? (
                                <Loader2 className="h-3 w-3 shrink-0 animate-spin text-sky-400" />
                              ) : session.status === "requires_action" ? (
                                <span className="h-2 w-2 shrink-0 animate-pulse rounded-full bg-amber-400" />
                              ) : session.status === "faulted" ? (
                                <span className="h-2 w-2 shrink-0 rounded-full bg-rose-500" />
                              ) : (
                                <span
                                  className={`h-1.5 w-1.5 shrink-0 rounded-full ${
                                    session.loaded ? "bg-emerald-400/70" : "bg-zinc-700"
                                  }`}
                                />
                              )}

                              {isRenaming ? (
                                <input
                                  autoFocus
                                  value={renameDraft}
                                  onClick={(e) => e.stopPropagation()}
                                  onChange={(e) => setRenameDraft(e.target.value)}
                                  onBlur={() => void handleRenameCommit(session.id)}
                                  onKeyDown={(e) => {
                                    if (e.key === "Enter") void handleRenameCommit(session.id);
                                    if (e.key === "Escape") setRenamingId(null);
                                  }}
                                  className="min-w-0 flex-1 rounded border border-sky-500 bg-zinc-950 px-1.5 py-0.5 text-xs text-zinc-100 focus:outline-none"
                                />
                              ) : (
                                <span
                                  className={`min-w-0 flex-1 truncate ${
                                    isArchived ? "italic text-zinc-500" : ""
                                  }`}
                                >
                                  {session.title || session.id}
                                </span>
                              )}

                              <button
                                type="button"
                                onClick={(e) => {
                                  e.stopPropagation();
                                  setMenuSessionId(isMenuOpen ? null : session.id);
                                }}
                                className="rounded p-0.5 text-zinc-500 opacity-0 transition hover:bg-zinc-700 hover:text-zinc-100 group-hover:opacity-100"
                              >
                                <MoreHorizontal className="h-3.5 w-3.5" />
                              </button>
                            </div>

                            {/* Session Lifecycle Action Menu */}
                            {isMenuOpen ? (
                              <div
                                onMouseLeave={() => setMenuSessionId(null)}
                                className="absolute top-full right-1 z-30 mt-1 w-44 rounded-lg border border-zinc-800 bg-zinc-900 py-1 text-xs shadow-xl"
                              >
                                <button
                                  type="button"
                                  onClick={() => {
                                    setMenuSessionId(null);
                                    setRenameDraft(session.title ?? "");
                                    setRenamingId(session.id);
                                  }}
                                  className="flex w-full items-center gap-2 px-3 py-1.5 text-left text-zinc-200 hover:bg-zinc-800"
                                >
                                  <Pencil className="h-3.5 w-3.5 text-zinc-400" />
                                  Rename
                                </button>
                                <button
                                  type="button"
                                  onClick={() => {
                                    setMenuSessionId(null);
                                    void forkSession(session.id);
                                  }}
                                  className="flex w-full items-center gap-2 px-3 py-1.5 text-left text-zinc-200 hover:bg-zinc-800"
                                >
                                  <GitFork className="h-3.5 w-3.5 text-zinc-400" />
                                  Fork
                                </button>
                                <button
                                  type="button"
                                  onClick={() => {
                                    setMenuSessionId(null);
                                    void archiveSession(session.id, !isArchived);
                                  }}
                                  className="flex w-full items-center gap-2 px-3 py-1.5 text-left text-zinc-200 hover:bg-zinc-800"
                                >
                                  {isArchived ? (
                                    <ArchiveRestore className="h-3.5 w-3.5 text-zinc-400" />
                                  ) : (
                                    <Archive className="h-3.5 w-3.5 text-zinc-400" />
                                  )}
                                  {isArchived ? "Unarchive" : "Archive"}
                                </button>
                                {session.loaded ? (
                                  <button
                                    type="button"
                                    onClick={() => {
                                      setMenuSessionId(null);
                                      void closeSession(session.id, false);
                                    }}
                                    className="flex w-full items-center gap-2 px-3 py-1.5 text-left text-zinc-200 hover:bg-zinc-800"
                                  >
                                    <PowerOff className="h-3.5 w-3.5 text-zinc-400" />
                                    Unload (Release Lock)
                                  </button>
                                ) : null}
                                <div className="my-1 border-t border-zinc-800" />
                                <button
                                  type="button"
                                  onClick={() => {
                                    setMenuSessionId(null);
                                    setConfirmDelete(session);
                                  }}
                                  className="flex w-full items-center gap-2 px-3 py-1.5 text-left text-rose-400 hover:bg-rose-950/50"
                                >
                                  <Trash2 className="h-3.5 w-3.5" />
                                  Delete
                                </button>
                              </div>
                            ) : null}
                          </div>
                        );
                      })
                    )}
                  </div>
                ) : null}
              </div>
            );
          })
        )}
      </div>

      {/* Footer Pending Approvals Badge (hidden when 0 per Exception-First design) */}
      {pendingApprovalsCount > 0 ? (
        <div className="border-t border-zinc-800/80 p-2.5">
          <button
            type="button"
            onClick={() => setApprovalDrawerOpen(true)}
            className="flex w-full items-center justify-between rounded-xl border border-amber-500/40 bg-amber-500/15 px-3 py-2 text-xs font-medium text-amber-200 transition hover:bg-amber-500/25"
          >
            <span className="inline-flex items-center gap-2">
              <ShieldAlert className="h-4 w-4 text-amber-400" />
              Pending Approvals
            </span>
            <span className="rounded-full bg-amber-400 px-2 py-0.5 font-mono text-[11px] font-bold text-zinc-950">
              {pendingApprovalsCount}
            </span>
          </button>
        </div>
      ) : null}

      {/* Permanent Delete Confirmation Modal */}
      {confirmDelete ? (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 p-4 backdrop-blur-xs">
          <div className="w-full max-w-sm rounded-xl border border-zinc-800 bg-zinc-900 p-4 shadow-2xl">
            <h3 className="text-sm font-semibold text-zinc-100">Delete session permanently?</h3>
            <p className="mt-1.5 text-xs text-zinc-400">
              This removes <code className="font-mono text-zinc-200">{confirmDelete.title || confirmDelete.id}</code>{" "}
              and its JSONL log file permanently.
              {confirmDelete.activeRunId
                ? " An active run is currently executing and will be force-cancelled."
                : ""}
            </p>
            <div className="mt-4 flex justify-end gap-2">
              <button
                type="button"
                onClick={() => setConfirmDelete(null)}
                className="rounded-lg border border-zinc-700 px-3 py-1.5 text-xs text-zinc-300 hover:bg-zinc-800"
              >
                Cancel
              </button>
              <button
                type="button"
                onClick={() => void handleDeleteConfirm()}
                className="rounded-lg bg-rose-600 px-3 py-1.5 text-xs font-semibold text-white hover:bg-rose-500"
              >
                {confirmDelete.activeRunId ? "Force Delete" : "Delete"}
              </button>
            </div>
          </div>
        </div>
      ) : null}
    </aside>
  );
}
