import { AlertCircle, FolderPlus, Loader2, RefreshCw, Settings, Terminal, X } from "lucide-react";
import { useEffect, useMemo } from "react";
import { ApprovalCard } from "./components/ApprovalCard";
import { ApprovalDrawer } from "./components/ApprovalDrawer";
import { CommandPalette } from "./components/CommandPalette";
import { Composer } from "./components/Composer";
import { ConnectionModal } from "./components/ConnectionModal";
import { RightSurface } from "./components/RightSurface";
import { SettingsModal } from "./components/SettingsModal";
import { Sidebar } from "./components/Sidebar";
import { Timeline } from "./components/Timeline";
import { TopBar } from "./components/TopBar";
import { useDesktopStore } from "./store";

export function App() {
  const bootstrap = useDesktopStore((s) => s.bootstrap);
  const initialized = useDesktopStore((s) => s.initialized);
  const connecting = useDesktopStore((s) => s.connecting);
  const connection = useDesktopStore((s) => s.connection);
  const connectionError = useDesktopStore((s) => s.connectionError);
  const sessions = useDesktopStore((s) => s.sessions);
  const activeSessionId = useDesktopStore((s) => s.activeSessionId);
  const sessionData = useDesktopStore((s) => s.sessionData);
  const approvals = useDesktopStore((s) => s.approvals);
  const models = useDesktopStore((s) => s.models);
  const toast = useDesktopStore((s) => s.toast);

  const clearToast = useDesktopStore((s) => s.clearToast);
  const addWorkspace = useDesktopStore((s) => s.addWorkspace);
  const createSession = useDesktopStore((s) => s.createSession);
  const setCommandPaletteOpen = useDesktopStore((s) => s.setCommandPaletteOpen);
  const setSettingsModalOpen = useDesktopStore((s) => s.setSettingsModalOpen);
  const toggleSafePermissionMode = useDesktopStore((s) => s.toggleSafePermissionMode);

  useEffect(() => {
    void bootstrap();
  }, [bootstrap]);

  // Global keyboard shortcuts: Cmd/Ctrl+K (command palette), Shift+Tab (safe auto <-> read_only).
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setCommandPaletteOpen(true);
      } else if (e.shiftKey && e.key === "Tab") {
        // Guard against accidental full_access toggle: Shift+Tab cycles ONLY auto <-> read_only.
        e.preventDefault();
        void toggleSafePermissionMode();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [setCommandPaletteOpen, toggleSafePermissionMode]);

  const activeSession = activeSessionId ? sessions[activeSessionId] ?? null : null;
  const activeView = activeSessionId ? sessionData[activeSessionId] ?? null : null;

  const activeSessionApprovals = useMemo(() => {
    if (!activeSessionId) return [];
    return Object.values(approvals)
      .filter((a) => a.sessionId === activeSessionId && a.status === "pending")
      .sort((a, b) => a.createdAt.localeCompare(b.createdAt));
  }, [approvals, activeSessionId]);

  const isBusy =
    activeSession !== null &&
    (activeSession.status === "busy" ||
      activeSession.status === "requires_action" ||
      activeSession.status === "cancelling");

  return (
    <div className="flex h-screen w-screen overflow-hidden bg-zinc-950 text-zinc-100">
      {/* Left Pane: Workspaces & Sessions */}
      <Sidebar />

      {/* Center Stage: TopBar + Timeline + Pinned Approvals + Composer */}
      <main className="flex min-w-0 flex-1 flex-col overflow-hidden bg-zinc-950">
        <TopBar
          session={activeSession}
          permissions={activeView?.permissions ?? null}
          lockedReadOnly={activeView?.lockedReadOnly ?? false}
        />

        {!initialized || (connecting && !connection) ? (
          <div className="flex flex-1 flex-col items-center justify-center gap-3 text-sm text-zinc-400">
            <Loader2 className="h-6 w-6 animate-spin text-sky-400" />
            <span>Connecting to local rpi daemon...</span>
          </div>
        ) : connectionError && !connection ? (
          <div className="flex flex-1 items-center justify-center p-6">
            <div className="w-full max-w-lg rounded-2xl border border-rose-500/30 bg-zinc-900/70 p-6 shadow-xl">
              <div className="flex items-center gap-2.5 text-sm font-semibold text-rose-300">
                <AlertCircle className="h-5 w-5 shrink-0" />
                <span>Could not connect to rpi daemon</span>
              </div>
              <pre className="mt-3 max-h-56 overflow-auto rounded-lg border border-zinc-800 bg-zinc-950 p-3 font-mono text-xs whitespace-pre-wrap text-zinc-300">
                {connectionError.message}
              </pre>
              <div className="mt-4 flex flex-wrap items-center gap-2">
                <button
                  type="button"
                  onClick={() => void bootstrap()}
                  className="inline-flex items-center gap-1.5 rounded-lg bg-zinc-100 px-3.5 py-2 text-xs font-semibold text-zinc-950 hover:bg-white"
                >
                  <RefreshCw className="h-3.5 w-3.5" />
                  Retry Connection
                </button>
                <button
                  type="button"
                  onClick={() => setSettingsModalOpen(true)}
                  className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-700 bg-zinc-800 px-3.5 py-2 text-xs font-medium text-zinc-200 hover:bg-zinc-700"
                >
                  <Settings className="h-3.5 w-3.5" />
                  Configure $RPI_HOME/config.toml
                </button>
              </div>
            </div>
          </div>
        ) : !activeSession ? (
          <div className="flex flex-1 flex-col items-center justify-center px-6 text-center">
            <div className="mb-4 flex h-12 w-12 items-center justify-center rounded-2xl border border-zinc-800 bg-zinc-900">
              <Terminal className="h-6 w-6 text-sky-400" />
            </div>
            <h2 className="text-base font-semibold text-zinc-100">rpi Desktop</h2>
            <p className="mt-1.5 max-w-md text-xs text-zinc-400">
              Connected to <code className="font-mono text-zinc-200">{connection?.profileName}</code>.
              Add a workspace folder or select a session from the sidebar to start.
            </p>
            <button
              type="button"
              onClick={() =>
                void addWorkspace().then((cwd) => {
                  if (cwd) void createSession(cwd);
                })
              }
              className="mt-5 inline-flex items-center gap-2 rounded-xl bg-zinc-100 px-4 py-2 text-xs font-semibold text-zinc-950 transition hover:bg-white"
            >
              <FolderPlus className="h-4 w-4" />
              Open Workspace &amp; Start Session
            </button>
          </div>
        ) : (
          <>
            <Timeline
              sessionId={activeSession.id}
              items={activeView?.items ?? []}
              streamingToolArgs={activeView?.streamingToolArgs ?? {}}
              streamingToolOutput={activeView?.streamingToolOutput ?? {}}
              loading={activeView?.loading ?? false}
              isBusy={isBusy}
            />

            {/* Inline Pinned Bottom Approval Card(s) for Active Session */}
            {activeSessionApprovals.length > 0 ? (
              <div className="space-y-2 border-t border-amber-500/20 bg-zinc-950/95 px-6 py-3">
                {activeSessionApprovals.map((apr) => (
                  <ApprovalCard key={apr.id} approval={apr} />
                ))}
              </div>
            ) : null}

            <Composer
              session={activeSession}
              models={models}
              permissions={activeView?.permissions ?? null}
              skills={activeView?.resources?.skills ?? []}
              lockedReadOnly={activeView?.lockedReadOnly ?? false}
            />
          </>
        )}
      </main>

      {/* Right Pluggable Surface (Collapsed by default; Stage 1: Inspector & Tree) */}
      <RightSurface session={activeSession} view={activeView} />

      {/* Overlays & Modals */}
      <ApprovalDrawer />
      <CommandPalette />
      <ConnectionModal />
      <SettingsModal />

      {/* Ephemeral Toast */}
      {toast ? (
        <div
          className={`fixed right-5 bottom-5 z-50 flex max-w-sm items-center gap-2.5 rounded-xl border px-3.5 py-2.5 text-xs shadow-2xl ${
            toast.level === "error"
              ? "border-rose-500/40 bg-rose-950/95 text-rose-100"
              : toast.level === "warning"
              ? "border-amber-500/40 bg-amber-950/95 text-amber-100"
              : "border-zinc-700 bg-zinc-900/95 text-zinc-100"
          }`}
        >
          <span className="flex-1">{toast.message}</span>
          <button
            type="button"
            onClick={clearToast}
            className="rounded p-0.5 opacity-70 hover:opacity-100"
          >
            <X className="h-3.5 w-3.5" />
          </button>
        </div>
      ) : null}
    </div>
  );
}
