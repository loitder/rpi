import {
  Archive,
  ArchiveRestore,
  ChevronDown,
  ChevronRight,
  FolderOpen,
  FolderPlus,
  GitFork,
  Loader2,
  Monitor,
  Moon,
  MoreHorizontal,
  PanelLeftClose,
  Pencil,
  Plus,
  PowerOff,
  Search,
  Settings,
  ShieldAlert,
  Sun,
  Trash2,
  X,
} from "lucide-react";
import { useMemo, useState } from "react";
import type { Session, ThemeMode } from "../protocol/types";
import { useDesktopStore } from "../store";

function basename(path: string): string {
  const cleaned = path.replace(/\/+$/, "");
  const idx = cleaned.lastIndexOf("/");
  return idx >= 0 ? cleaned.slice(idx + 1) || cleaned : cleaned;
}

const NEXT_THEME_MODE: Record<ThemeMode, ThemeMode> = {
  system: "light",
  light: "dark",
  dark: "system",
};

export function Sidebar() {
  const sessions = useDesktopStore((s) => s.sessions);
  const sessionOrder = useDesktopStore((s) => s.sessionOrder);
  const activeSessionId = useDesktopStore((s) => s.activeSessionId);
  const prefs = useDesktopStore((s) => s.prefs);
  const connection = useDesktopStore((s) => s.connection);
  const versionMismatch = useDesktopStore((s) => s.versionMismatch);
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
  const updatePreferences = useDesktopStore((s) => s.updatePreferences);
  const setCommandPaletteOpen = useDesktopStore((s) => s.setCommandPaletteOpen);
  const setApprovalDrawerOpen = useDesktopStore((s) => s.setApprovalDrawerOpen);
  const openSettings = useDesktopStore((s) => s.openSettings);

  const [collapsedGroups, setCollapsedGroups] = useState<Record<string, boolean>>({});
  const [menuSessionId, setMenuSessionId] = useState<string | null>(null);
  const [renamingId, setRenamingId] = useState<string | null>(null);
  const [renameDraft, setRenameDraft] = useState("");
  const [confirmDelete, setConfirmDelete] = useState<Session | null>(null);

  const pendingApprovalsCount = Object.keys(approvals).length;
  const themeMode: ThemeMode = prefs?.themeMode ?? "system";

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
    <aside className="flex h-full w-[264px] shrink-0 flex-col border-r border-[var(--border-subtle)] bg-[var(--bg-sidebar)]">
      {/* Brand & Quick Actions */}
      <div className="space-y-2.5 px-3 pt-3 pb-2.5">
        <div className="flex items-center justify-between px-1">
          <div className="flex items-center gap-2">
            <span className="flex h-6 w-6 items-center justify-center rounded-lg bg-[var(--btn-primary-bg)] font-mono text-[11px] font-bold tracking-tight text-[var(--btn-primary-text)]">
              r
            </span>
            <span className="text-[13px] font-semibold tracking-tight text-[var(--text-primary)]">
              rpi
            </span>
          </div>
          <button
            type="button"
            onClick={() => void updatePreferences({ sidebarCollapsed: true })}
            title="Collapse sidebar (⌘B)"
            className="rounded-lg p-1 text-[var(--text-muted)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
          >
            <PanelLeftClose className="h-4 w-4" />
          </button>
        </div>

        <button
          type="button"
          onClick={() => setCommandPaletteOpen(true)}
          className="flex w-full items-center gap-2 rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] px-2.5 py-1.5 text-xs text-[var(--text-muted)] transition hover:border-[var(--border-default)] hover:text-[var(--text-secondary)]"
          style={{ boxShadow: "var(--shadow-xs)" }}
        >
          <Search className="h-3.5 w-3.5 shrink-0" />
          <span className="flex-1 text-left">Search sessions...</span>
          <kbd className="rounded-md bg-[var(--bg-surface-subtle)] px-1.5 py-0.5 font-mono text-[10px] text-[var(--text-muted)]">
            ⌘K
          </kbd>
        </button>

        <div className="flex items-center gap-1.5">
          <button
            type="button"
            onClick={() => void addWorkspace()}
            className="inline-flex flex-1 items-center justify-center gap-1.5 rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)]/80 px-2.5 py-1.5 text-xs font-medium text-[var(--text-secondary)] transition hover:border-[var(--border-default)] hover:bg-[var(--bg-surface)] hover:text-[var(--text-primary)]"
          >
            <FolderPlus className="h-3.5 w-3.5 text-[var(--accent)]" />
            Add Workspace
          </button>
          <button
            type="button"
            onClick={() => void setShowArchived(!showArchived)}
            title={showArchived ? "Hide archived sessions" : "Show archived sessions"}
            className={`rounded-xl border px-2.5 py-1.5 text-xs transition ${
              showArchived
                ? "border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--accent-text)]"
                : "border-[var(--border-subtle)] bg-[var(--bg-surface)]/60 text-[var(--text-muted)] hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
            }`}
          >
            <Archive className="h-3.5 w-3.5" />
          </button>
        </div>
      </div>

      {/* Grouped Workspaces & Sessions */}
      <div className="flex-1 overflow-y-auto px-2 py-1.5">
        {workspaceGroups.length === 0 ? (
          <div className="px-3 py-10 text-center text-xs leading-relaxed text-[var(--text-muted)]">
            No workspaces yet. Click{" "}
            <span className="font-medium text-[var(--text-secondary)]">Add Workspace</span> to start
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
                <div className="group flex items-center gap-1 rounded-lg px-2 py-1 text-xs text-[var(--text-secondary)] transition hover:bg-[var(--bg-surface-hover)]/70">
                  <button
                    type="button"
                    onClick={() => toggleGroup(cwd)}
                    className="flex min-w-0 flex-1 items-center gap-1.5 text-left"
                    title={cwd}
                  >
                    {isCollapsed ? (
                      <ChevronRight className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
                    ) : (
                      <ChevronDown className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
                    )}
                    <FolderOpen className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
                    <span className="truncate font-semibold text-[var(--text-secondary)]">
                      {basename(cwd)}
                    </span>
                    <span className="font-mono text-[10px] text-[var(--text-muted)]">
                      {groupSessions.length}
                    </span>
                  </button>
                  <button
                    type="button"
                    onClick={() => void createSession(cwd)}
                    title={`New session in ${cwd}`}
                    className="rounded-md p-1 text-[var(--text-muted)] opacity-70 transition hover:bg-[var(--bg-surface-active)] hover:text-[var(--text-primary)] group-hover:opacity-100"
                  >
                    <Plus className="h-3.5 w-3.5" />
                  </button>
                  {isPinnedEmpty ? (
                    <button
                      type="button"
                      onClick={() => void unpinWorkspace(cwd)}
                      title="Unpin empty workspace"
                      className="rounded-md p-1 text-[var(--text-muted)] opacity-0 transition hover:bg-[var(--bg-surface-active)] hover:text-[var(--text-primary)] group-hover:opacity-100"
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
                        className="w-full rounded-lg px-2.5 py-1.5 text-left text-[11.5px] text-[var(--text-muted)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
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
                              className={`group flex cursor-pointer items-center gap-2 rounded-xl px-2.5 py-1.5 text-[12.5px] transition ${
                                isActive
                                  ? "border border-[var(--border-subtle)] bg-[var(--bg-surface)] font-medium text-[var(--text-primary)]"
                                  : "border border-transparent text-[var(--text-secondary)] hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
                              }`}
                              style={isActive ? { boxShadow: "var(--shadow-xs)" } : undefined}
                            >
                              {/* Status indicator */}
                              {session.status === "busy" || session.status === "cancelling" ? (
                                <Loader2 className="h-3 w-3 shrink-0 animate-spin text-[var(--accent)]" />
                              ) : session.status === "requires_action" ? (
                                <span
                                  className="h-2 w-2 shrink-0 animate-pulse rounded-full"
                                  style={{ backgroundColor: "var(--warning-solid)" }}
                                />
                              ) : session.status === "faulted" ? (
                                <span
                                  className="h-2 w-2 shrink-0 rounded-full"
                                  style={{ backgroundColor: "var(--danger-solid)" }}
                                />
                              ) : (
                                <span
                                  className="h-1.5 w-1.5 shrink-0 rounded-full"
                                  style={{
                                    backgroundColor: session.loaded
                                      ? "var(--success-solid)"
                                      : "var(--border-strong)",
                                  }}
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
                                  className="min-w-0 flex-1 rounded-md border border-[var(--accent)] bg-[var(--bg-input)] px-1.5 py-0.5 text-xs text-[var(--text-primary)] focus:outline-none"
                                />
                              ) : (
                                <span
                                  className={`min-w-0 flex-1 truncate ${
                                    isArchived ? "italic text-[var(--text-muted)]" : ""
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
                                className="rounded-md p-0.5 text-[var(--text-muted)] opacity-0 transition hover:bg-[var(--bg-surface-active)] hover:text-[var(--text-primary)] group-hover:opacity-100"
                              >
                                <MoreHorizontal className="h-3.5 w-3.5" />
                              </button>
                            </div>

                            {/* Session Lifecycle Action Menu */}
                            {isMenuOpen ? (
                              <div
                                onMouseLeave={() => setMenuSessionId(null)}
                                className="absolute top-full right-1 z-30 mt-1 w-44 rounded-xl border border-[var(--border-default)] bg-[var(--bg-surface)] py-1 text-xs"
                                style={{ boxShadow: "var(--shadow-modal)" }}
                              >
                                <button
                                  type="button"
                                  onClick={() => {
                                    setMenuSessionId(null);
                                    setRenameDraft(session.title ?? "");
                                    setRenamingId(session.id);
                                  }}
                                  className="flex w-full items-center gap-2 px-3 py-1.5 text-left text-[var(--text-primary)] hover:bg-[var(--bg-surface-hover)]"
                                >
                                  <Pencil className="h-3.5 w-3.5 text-[var(--text-muted)]" />
                                  Rename
                                </button>
                                <button
                                  type="button"
                                  onClick={() => {
                                    setMenuSessionId(null);
                                    void forkSession(session.id);
                                  }}
                                  className="flex w-full items-center gap-2 px-3 py-1.5 text-left text-[var(--text-primary)] hover:bg-[var(--bg-surface-hover)]"
                                >
                                  <GitFork className="h-3.5 w-3.5 text-[var(--text-muted)]" />
                                  Fork
                                </button>
                                <button
                                  type="button"
                                  onClick={() => {
                                    setMenuSessionId(null);
                                    void archiveSession(session.id, !isArchived);
                                  }}
                                  className="flex w-full items-center gap-2 px-3 py-1.5 text-left text-[var(--text-primary)] hover:bg-[var(--bg-surface-hover)]"
                                >
                                  {isArchived ? (
                                    <ArchiveRestore className="h-3.5 w-3.5 text-[var(--text-muted)]" />
                                  ) : (
                                    <Archive className="h-3.5 w-3.5 text-[var(--text-muted)]" />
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
                                    className="flex w-full items-center gap-2 px-3 py-1.5 text-left text-[var(--text-primary)] hover:bg-[var(--bg-surface-hover)]"
                                  >
                                    <PowerOff className="h-3.5 w-3.5 text-[var(--text-muted)]" />
                                    Unload (Release Lock)
                                  </button>
                                ) : null}
                                <div className="my-1 border-t border-[var(--border-subtle)]" />
                                <button
                                  type="button"
                                  onClick={() => {
                                    setMenuSessionId(null);
                                    setConfirmDelete(session);
                                  }}
                                  className="flex w-full items-center gap-2 px-3 py-1.5 text-left transition hover:bg-[var(--danger-bg)]"
                                  style={{ color: "var(--danger-text)" }}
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
        <div className="border-t border-[var(--border-subtle)] px-2.5 pt-2.5">
          <button
            type="button"
            onClick={() => setApprovalDrawerOpen(true)}
            className="flex w-full items-center justify-between rounded-xl border px-3 py-2 text-xs font-medium transition hover:brightness-95"
            style={{
              borderColor: "var(--warning-border)",
              backgroundColor: "var(--warning-bg)",
              color: "var(--warning-text)",
            }}
          >
            <span className="inline-flex items-center gap-2">
              <ShieldAlert className="h-4 w-4" />
              Pending Approvals
            </span>
            <span
              className="rounded-full px-2 py-0.5 font-mono text-[11px] font-bold text-white"
              style={{ backgroundColor: "var(--warning-solid)" }}
            >
              {pendingApprovalsCount}
            </span>
          </button>
        </div>
      ) : null}

      {/* Bottom Utility Dock: Connection Status + Quick Theme + Settings */}
      <div className="mt-auto border-t border-[var(--border-subtle)] p-2.5">
        <div className="flex items-center gap-1">
          <button
            type="button"
            onClick={() => openSettings("connections")}
            title="Daemon & Connection Profiles"
            className="flex min-w-0 flex-1 items-center gap-2 rounded-xl px-2.5 py-1.5 text-left text-xs text-[var(--text-secondary)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
          >
            <span
              className="h-2 w-2 shrink-0 rounded-full"
              style={{
                backgroundColor: connection?.connected
                  ? versionMismatch
                    ? "var(--warning-solid)"
                    : "var(--success-solid)"
                  : "var(--danger-solid)",
              }}
            />
            <span className="truncate font-medium">
              {connection?.profileName ?? "Disconnected"}
            </span>
          </button>

          <button
            type="button"
            onClick={() => void updatePreferences({ themeMode: NEXT_THEME_MODE[themeMode] })}
            title={`Theme: ${themeMode} (click to switch)`}
            className="rounded-xl p-1.5 text-[var(--text-muted)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
          >
            {themeMode === "light" ? (
              <Sun className="h-4 w-4" />
            ) : themeMode === "dark" ? (
              <Moon className="h-4 w-4" />
            ) : (
              <Monitor className="h-4 w-4" />
            )}
          </button>

          <button
            type="button"
            onClick={() => openSettings("appearance")}
            title="Settings (⌘,)"
            className="rounded-xl p-1.5 text-[var(--text-muted)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
          >
            <Settings className="h-4 w-4" />
          </button>
        </div>
      </div>

      {/* Permanent Delete Confirmation Modal */}
      {confirmDelete ? (
        <div
          className="fixed inset-0 z-50 flex items-center justify-center p-4 backdrop-blur-xs"
          style={{ backgroundColor: "var(--bg-overlay)" }}
        >
          <div
            className="w-full max-w-sm rounded-2xl border border-[var(--border-default)] bg-[var(--bg-surface)] p-5"
            style={{ boxShadow: "var(--shadow-modal)" }}
          >
            <h3 className="text-sm font-semibold text-[var(--text-primary)]">
              Delete session permanently?
            </h3>
            <p className="mt-1.5 text-xs leading-relaxed text-[var(--text-secondary)]">
              This removes{" "}
              <code className="rounded bg-[var(--bg-surface-subtle)] px-1 py-0.5 font-mono text-[var(--text-primary)]">
                {confirmDelete.title || confirmDelete.id}
              </code>{" "}
              and its JSONL log file permanently.
              {confirmDelete.activeRunId
                ? " An active run is currently executing and will be force-cancelled."
                : ""}
            </p>
            <div className="mt-4 flex justify-end gap-2">
              <button
                type="button"
                onClick={() => setConfirmDelete(null)}
                className="rounded-lg border border-[var(--border-default)] px-3 py-1.5 text-xs font-medium text-[var(--text-secondary)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
              >
                Cancel
              </button>
              <button
                type="button"
                onClick={() => void handleDeleteConfirm()}
                className="rounded-lg px-3 py-1.5 text-xs font-semibold text-white transition hover:brightness-110"
                style={{ backgroundColor: "var(--danger-solid)" }}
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
