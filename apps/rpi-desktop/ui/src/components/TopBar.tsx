import {
  AlertTriangle,
  GitBranch,
  Lock,
  PanelLeft,
  PanelRight,
  RefreshCw,
  Server,
  Settings,
  ShieldAlert,
  SlidersHorizontal,
} from "lucide-react";
import { useState } from "react";
import type { Session, SessionPermissionsView } from "../protocol/types";
import { useDesktopStore } from "../store";

interface TopBarProps {
  session: Session | null;
  permissions: SessionPermissionsView | null;
  lockedReadOnly: boolean;
}

export function TopBar({ session, permissions, lockedReadOnly }: TopBarProps) {
  const connection = useDesktopStore((s) => s.connection);
  const versionMismatch = useDesktopStore((s) => s.versionMismatch);
  const prefs = useDesktopStore((s) => s.prefs);
  const restartLocalDaemon = useDesktopStore((s) => s.restartLocalDaemon);
  const renameSession = useDesktopStore((s) => s.renameSession);
  const ensureSessionOpen = useDesktopStore((s) => s.ensureSessionOpen);
  const updateSessionPermissions = useDesktopStore((s) => s.updateSessionPermissions);
  const updatePreferences = useDesktopStore((s) => s.updatePreferences);
  const toggleRightSurface = useDesktopStore((s) => s.toggleRightSurface);
  const setConnectionModalOpen = useDesktopStore((s) => s.setConnectionModalOpen);
  const setSettingsModalOpen = useDesktopStore((s) => s.setSettingsModalOpen);

  const [editingTitle, setEditingTitle] = useState(false);
  const [draftTitle, setDraftTitle] = useState("");

  const hasUntrustedRepoPolicy =
    session !== null &&
    permissions !== null &&
    permissions.workspaceTrust === "untrusted" &&
    ((permissions.ignoredUntrustedCount ?? 0) > 0 ||
      Boolean(
        permissions.repoPolicySummary &&
          ((permissions.repoPolicySummary.allowRuleCount ?? 0) > 0 ||
            (permissions.repoPolicySummary.modeRelaxations?.length ?? 0) > 0)
      ));

  const rightOpen = prefs?.rightSurfaceOpen ?? false;
  const rightTab = prefs?.rightSurfaceTab ?? "inspector";

  const commitTitle = async () => {
    setEditingTitle(false);
    if (!session) return;
    const trimmed = draftTitle.trim();
    if (trimmed && trimmed !== (session.title ?? "")) {
      await renameSession(session.id, trimmed);
    }
  };

  return (
    <header className="shrink-0 border-b border-zinc-800/80 bg-zinc-950/90">
      <div className="flex h-12 items-center gap-3 px-4">
        {/* Sidebar Toggle */}
        <button
          type="button"
          onClick={() =>
            void updatePreferences({ sidebarCollapsed: !(prefs?.sidebarCollapsed ?? false) })
          }
          title="Toggle sidebar"
          className="rounded-lg p-1.5 text-zinc-400 transition hover:bg-zinc-800/80 hover:text-zinc-100"
        >
          <PanelLeft className="h-4 w-4" />
        </button>

        {/* Connection Pill */}
        <button
          type="button"
          onClick={() => setConnectionModalOpen(true)}
          className="inline-flex items-center gap-2 rounded-full border border-zinc-800 bg-zinc-900/90 px-2.5 py-1 text-xs text-zinc-300 transition hover:border-zinc-700 hover:text-zinc-100"
        >
          <span
            className={`h-2 w-2 rounded-full ${
              connection?.connected
                ? versionMismatch
                  ? "bg-amber-400"
                  : "bg-emerald-400"
                : "bg-rose-500"
            }`}
          />
          <Server className="h-3 w-3 text-zinc-500" />
          <span className="max-w-[140px] truncate font-medium">
            {connection?.profileName ?? "Disconnected"}
          </span>
        </button>

        <div className="h-4 w-px bg-zinc-800" />

        {/* Session Title & Workspace CWD */}
        {session ? (
          <div className="min-w-0 flex-1">
            <div className="flex items-center gap-2">
              {editingTitle ? (
                <input
                  autoFocus
                  value={draftTitle}
                  onChange={(e) => setDraftTitle(e.target.value)}
                  onBlur={() => void commitTitle()}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") void commitTitle();
                    if (e.key === "Escape") setEditingTitle(false);
                  }}
                  className="w-64 rounded border border-sky-500 bg-zinc-900 px-2 py-0.5 text-sm font-medium text-zinc-100 focus:outline-none"
                />
              ) : (
                <button
                  type="button"
                  onClick={() => {
                    setDraftTitle(session.title ?? "");
                    setEditingTitle(true);
                  }}
                  title="Click to rename session"
                  className="truncate text-sm font-medium text-zinc-100 hover:text-sky-300"
                >
                  {session.title || session.id}
                </button>
              )}
              {!session.loaded ? (
                <span className="rounded bg-zinc-800/80 px-1.5 py-0.5 text-[10px] text-zinc-400">
                  disk · read-only until send
                </span>
              ) : null}
            </div>
            <div className="truncate font-mono text-[11px] text-zinc-500">{session.cwd}</div>
          </div>
        ) : (
          <div className="flex-1 text-xs text-zinc-500">Select or create a session</div>
        )}

        {/* Right Surface Switchers & Settings */}
        <div className="flex items-center gap-1">
          <button
            type="button"
            disabled={!session}
            onClick={() => void toggleRightSurface("inspector")}
            title="Toggle Inspector panel"
            className={`inline-flex items-center gap-1.5 rounded-lg px-2.5 py-1.5 text-xs font-medium transition disabled:opacity-40 ${
              rightOpen && rightTab === "inspector"
                ? "bg-zinc-800 text-zinc-100"
                : "text-zinc-400 hover:bg-zinc-800/60 hover:text-zinc-200"
            }`}
          >
            <SlidersHorizontal className="h-3.5 w-3.5" />
            <span className="hidden sm:inline">Inspector</span>
          </button>
          <button
            type="button"
            disabled={!session}
            onClick={() => void toggleRightSurface("tree")}
            title="Toggle Conversation Tree panel"
            className={`inline-flex items-center gap-1.5 rounded-lg px-2.5 py-1.5 text-xs font-medium transition disabled:opacity-40 ${
              rightOpen && rightTab === "tree"
                ? "bg-zinc-800 text-zinc-100"
                : "text-zinc-400 hover:bg-zinc-800/60 hover:text-zinc-200"
            }`}
          >
            <GitBranch className="h-3.5 w-3.5" />
            <span className="hidden sm:inline">Tree</span>
          </button>
          <button
            type="button"
            disabled={!session}
            onClick={() => void toggleRightSurface()}
            title="Collapse/Expand right panel"
            className="rounded-lg p-1.5 text-zinc-400 transition hover:bg-zinc-800/80 hover:text-zinc-100 disabled:opacity-40"
          >
            <PanelRight className="h-4 w-4" />
          </button>
          <button
            type="button"
            onClick={() => setSettingsModalOpen(true)}
            title="Host Configuration ($RPI_HOME/config.toml)"
            className="rounded-lg p-1.5 text-zinc-400 transition hover:bg-zinc-800/80 hover:text-zinc-100"
          >
            <Settings className="h-4 w-4" />
          </button>
        </div>
      </div>

      {/* Exception Banner 1: Daemon Protocol Version Mismatch */}
      {versionMismatch ? (
        <div className="flex items-center justify-between gap-3 border-t border-amber-500/30 bg-amber-950/35 px-4 py-2 text-xs text-amber-200">
          <div className="flex items-center gap-2">
            <AlertTriangle className="h-4 w-4 shrink-0 text-amber-400" />
            <span>
              Local daemon protocol version mismatch (running{" "}
              <code className="font-mono">{versionMismatch.running}</code>, expected{" "}
              <code className="font-mono">{versionMismatch.expected}</code>).
            </span>
          </div>
          <button
            type="button"
            onClick={() => void restartLocalDaemon(false)}
            className="inline-flex items-center gap-1.5 rounded-md bg-amber-500/20 px-2.5 py-1 font-medium text-amber-100 hover:bg-amber-500/30"
          >
            <RefreshCw className="h-3.5 w-3.5" />
            Restart Local Daemon
          </button>
        </div>
      ) : null}

      {/* Exception Banner 2: 423 session_locked Read-Only Degradation */}
      {lockedReadOnly && session ? (
        <div className="flex items-center justify-between gap-3 border-t border-amber-500/30 bg-amber-950/30 px-4 py-2 text-xs text-amber-200">
          <div className="flex items-center gap-2">
            <Lock className="h-4 w-4 shrink-0 text-amber-400" />
            <span>
              This session is locked by another process (for example{" "}
              <code className="font-mono">rpi --embedded</code>). Viewing in read-only mode.
            </span>
          </div>
          <button
            type="button"
            onClick={() => void ensureSessionOpen(session.id)}
            className="rounded-md border border-amber-500/40 px-2.5 py-1 font-medium text-amber-100 hover:bg-amber-500/20"
          >
            Retry Open
          </button>
        </div>
      ) : null}

      {/* Exception Banner 3: Untrusted Repository `.rpi/config.toml` (Zero popup on normal dirs) */}
      {hasUntrustedRepoPolicy && session ? (
        <div className="flex flex-wrap items-center justify-between gap-3 border-t border-sky-500/25 bg-sky-950/30 px-4 py-2 text-xs text-sky-100">
          <div className="flex items-center gap-2">
            <ShieldAlert className="h-4 w-4 shrink-0 text-sky-400" />
            <span>
              Repo config <code className="font-mono">.rpi/config.toml</code> is ignored because
              this workspace is untrusted
              {permissions?.repoPolicySummary
                ? ` (${permissions.repoPolicySummary.allowRuleCount} allow rule(s))`
                : ""}
              .
            </span>
          </div>
          <div className="flex items-center gap-1.5">
            <button
              type="button"
              onClick={() =>
                void updateSessionPermissions(session.id, { workspaceTrust: "trust" })
              }
              className="rounded-md bg-sky-600 px-2.5 py-1 font-medium text-white hover:bg-sky-500"
            >
              Trust
            </button>
            <button
              type="button"
              onClick={() =>
                void updateSessionPermissions(session.id, { workspaceTrust: "trust_parent" })
              }
              className="rounded-md border border-sky-500/40 px-2.5 py-1 font-medium text-sky-200 hover:bg-sky-500/20"
            >
              Trust Parent
            </button>
            <button
              type="button"
              onClick={() =>
                void updateSessionPermissions(session.id, { workspaceTrust: "untrust" })
              }
              className="rounded-md border border-zinc-700 px-2.5 py-1 text-zinc-300 hover:bg-zinc-800"
            >
              Keep Ignored
            </button>
          </div>
        </div>
      ) : null}
    </header>
  );
}
