import { AlertCircle, FolderPlus, Loader2, RefreshCw, Settings, Terminal, X } from "lucide-react";
import { useEffect, useMemo } from "react";
import { ApprovalCard } from "./components/ApprovalCard";
import { ApprovalDrawer } from "./components/ApprovalDrawer";
import { ArtifactViewerDrawer } from "./components/ArtifactViewerDrawer";
import { CommandPalette } from "./components/CommandPalette";
import { Composer } from "./components/Composer";
import { InspectorWorkbench } from "./components/context/InspectorWorkbench";
import { SettingsModal } from "./components/SettingsModal";
import { Sidebar } from "./components/Sidebar";
import { Timeline } from "./components/Timeline";
import { TopBar } from "./components/TopBar";
import { TreeWorkbench } from "./components/tree/TreeWorkbench";
import { useDesktopStore } from "./store";
import { useThemeSync } from "./theme";

export function App() {
  const bootstrap = useDesktopStore((s) => s.bootstrap);
  const initialized = useDesktopStore((s) => s.initialized);
  const connecting = useDesktopStore((s) => s.connecting);
  const connection = useDesktopStore((s) => s.connection);
  const connectionError = useDesktopStore((s) => s.connectionError);
  const prefs = useDesktopStore((s) => s.prefs);
  const sessions = useDesktopStore((s) => s.sessions);
  const activeSessionId = useDesktopStore((s) => s.activeSessionId);
  const sessionData = useDesktopStore((s) => s.sessionData);
  const approvals = useDesktopStore((s) => s.approvals);
  const models = useDesktopStore((s) => s.models);
  const toast = useDesktopStore((s) => s.toast);
  const activeStageView = useDesktopStore((s) => s.activeStageView);
  const highlightedItemId = useDesktopStore((s) => s.highlightedItemId);

  const clearToast = useDesktopStore((s) => s.clearToast);
  const addWorkspace = useDesktopStore((s) => s.addWorkspace);
  const createSession = useDesktopStore((s) => s.createSession);
  const setActiveStageView = useDesktopStore((s) => s.setActiveStageView);
  const setCommandPaletteOpen = useDesktopStore((s) => s.setCommandPaletteOpen);
  const openSettings = useDesktopStore((s) => s.openSettings);
  const updatePreferences = useDesktopStore((s) => s.updatePreferences);
  const toggleSafePermissionMode = useDesktopStore((s) => s.toggleSafePermissionMode);

  useThemeSync(prefs);

  useEffect(() => {
    void bootstrap();
  }, [bootstrap]);

  // Global keyboard shortcuts:
  // Cmd/Ctrl+K (Command Palette), Cmd/Ctrl+, (Settings), Cmd/Ctrl+B (Sidebar),
  // Cmd/Ctrl+. (Right Surface), Shift+Tab (safe Auto <-> Read-only cycle).
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      const mod = e.metaKey || e.ctrlKey;
      if (mod && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setCommandPaletteOpen(true);
      } else if (mod && e.key === ",") {
        e.preventDefault();
        openSettings();
      } else if (mod && e.key.toLowerCase() === "b") {
        e.preventDefault();
        const collapsed = useDesktopStore.getState().prefs?.sidebarCollapsed ?? false;
        void updatePreferences({ sidebarCollapsed: !collapsed });
      } else if (mod && e.key === ".") {
        e.preventDefault();
        const cur = useDesktopStore.getState().activeStageView;
        setActiveStageView(cur === "context" ? "chat" : "context");
      } else if (mod && (e.key === "1" || e.key === "2" || e.key === "3")) {
        if (useDesktopStore.getState().activeSessionId) {
          e.preventDefault();
          setActiveStageView(e.key === "1" ? "chat" : e.key === "2" ? "context" : "tree");
        }
      } else if (e.shiftKey && e.key === "Tab") {
        // Guard against accidental full_access toggle: Shift+Tab cycles ONLY auto <-> read_only.
        e.preventDefault();
        void toggleSafePermissionMode();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [
    setCommandPaletteOpen,
    openSettings,
    updatePreferences,
    setActiveStageView,
    toggleSafePermissionMode,
  ]);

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

  const contentWidthClass = prefs?.contentWidth === "wide" ? "max-w-5xl" : "max-w-3xl";

  return (
    <div className="flex h-screen w-screen overflow-hidden bg-[var(--bg-canvas)] text-[var(--text-primary)]">
      {/* Left Pane: Workspaces & Sessions */}
      <Sidebar />

      {/* Center Stage: TopBar + Timeline + Pinned Approvals + Composer */}
      <main className="flex min-w-0 flex-1 flex-col overflow-hidden bg-[var(--bg-canvas)]">
        <TopBar
          session={activeSession}
          context={activeView?.context ?? null}
          permissions={activeView?.permissions ?? null}
          lockedReadOnly={activeView?.lockedReadOnly ?? false}
        />

        {!initialized || (connecting && !connection) ? (
          <div className="flex flex-1 flex-col items-center justify-center gap-3 text-sm text-[var(--text-secondary)]">
            <Loader2 className="h-5 w-5 animate-spin text-[var(--accent)]" />
            <span>Connecting to local rpi daemon...</span>
          </div>
        ) : connectionError && !connection ? (
          <div className="flex flex-1 items-center justify-center p-6">
            <div
              className="w-full max-w-lg rounded-2xl border p-6"
              style={{
                borderColor: "var(--danger-border)",
                backgroundColor: "var(--bg-surface)",
                boxShadow: "var(--shadow-card)",
              }}
            >
              <div
                className="flex items-center gap-2.5 text-sm font-semibold"
                style={{ color: "var(--danger-text)" }}
              >
                <AlertCircle className="h-5 w-5 shrink-0" />
                <span>Could not connect to rpi daemon</span>
              </div>
              <pre className="mt-3 max-h-56 overflow-auto rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-code)] p-3 font-mono text-xs whitespace-pre-wrap text-[var(--text-secondary)]">
                {connectionError.message}
              </pre>
              <div className="mt-4 flex flex-wrap items-center gap-2">
                <button
                  type="button"
                  onClick={() => void bootstrap()}
                  className="inline-flex items-center gap-1.5 rounded-lg bg-[var(--btn-primary-bg)] px-3.5 py-2 text-xs font-semibold text-[var(--btn-primary-text)] transition hover:bg-[var(--btn-primary-hover)]"
                >
                  <RefreshCw className="h-3.5 w-3.5" />
                  Retry Connection
                </button>
                <button
                  type="button"
                  onClick={() => openSettings("models")}
                  className="inline-flex items-center gap-1.5 rounded-lg border border-[var(--border-default)] bg-[var(--bg-surface-subtle)] px-3.5 py-2 text-xs font-medium text-[var(--text-primary)] transition hover:bg-[var(--bg-surface-hover)]"
                >
                  <Settings className="h-3.5 w-3.5" />
                  Configure Models &amp; Providers
                </button>
              </div>
            </div>
          </div>
        ) : !activeSession ? (
          <div className="flex flex-1 flex-col items-center justify-center px-6 text-center">
            <div
              className="mb-4 flex h-12 w-12 items-center justify-center rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)]"
              style={{ boxShadow: "var(--shadow-card)" }}
            >
              <Terminal className="h-5 w-5 text-[var(--accent)]" />
            </div>
            <h2 className="text-base font-semibold tracking-tight text-[var(--text-primary)]">
              Welcome to rpi
            </h2>
            <p className="mt-1.5 max-w-md text-xs leading-relaxed text-[var(--text-secondary)]">
              Connected to{" "}
              <code className="rounded bg-[var(--bg-surface-subtle)] px-1.5 py-0.5 font-mono text-[11px] text-[var(--text-primary)]">
                {connection?.profileName}
              </code>
              . Open a workspace folder or select a session from the sidebar to begin.
            </p>
            <div className="mt-5 flex flex-wrap items-center justify-center gap-2.5">
              <button
                type="button"
                onClick={() =>
                  void addWorkspace().then((cwd) => {
                    if (cwd) void createSession(cwd);
                  })
                }
                className="inline-flex items-center gap-2 rounded-xl bg-[var(--btn-primary-bg)] px-4 py-2 text-xs font-semibold text-[var(--btn-primary-text)] transition hover:bg-[var(--btn-primary-hover)]"
              >
                <FolderPlus className="h-4 w-4" />
                Open Workspace &amp; Start Session
              </button>
              <button
                type="button"
                onClick={() => openSettings("appearance")}
                className="inline-flex items-center gap-1.5 rounded-xl border border-[var(--border-default)] bg-[var(--bg-surface)] px-3.5 py-2 text-xs font-medium text-[var(--text-secondary)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
              >
                <Settings className="h-3.5 w-3.5" />
                Settings
                <kbd className="ml-0.5 rounded bg-[var(--bg-surface-subtle)] px-1 py-0.5 font-mono text-[10px] text-[var(--text-muted)]">
                  ⌘,
                </kbd>
              </button>
            </div>
          </div>
        ) : activeStageView === "context" && activeView ? (
          <InspectorWorkbench session={activeSession} view={activeView} />
        ) : activeStageView === "tree" && activeView ? (
          <TreeWorkbench session={activeSession} view={activeView} />
        ) : (
          <>
            <Timeline
              sessionId={activeSession.id}
              items={activeView?.items ?? []}
              streamingToolArgs={activeView?.streamingToolArgs ?? {}}
              streamingToolOutput={activeView?.streamingToolOutput ?? {}}
              highlightedItemId={highlightedItemId}
              loading={activeView?.loading ?? false}
              isBusy={isBusy}
              contentWidthClass={contentWidthClass}
              defaultExpandReasoning={prefs?.defaultExpandReasoning ?? false}
              defaultExpandTools={prefs?.defaultExpandTools ?? false}
            />

            {/* Inline Pinned Bottom Approval Card(s) for Active Session */}
            {activeSessionApprovals.length > 0 ? (
              <div
                className="space-y-2 border-t px-6 py-3"
                style={{
                  borderColor: "var(--warning-border)",
                  backgroundColor: "var(--bg-canvas)",
                }}
              >
                {activeSessionApprovals.map((apr) => (
                  <ApprovalCard
                    key={apr.id}
                    approval={apr}
                    contentWidthClass={contentWidthClass}
                  />
                ))}
              </div>
            ) : null}

            <Composer
              session={activeSession}
              models={models}
              permissions={activeView?.permissions ?? null}
              skills={activeView?.resources?.skills ?? []}
              lockedReadOnly={activeView?.lockedReadOnly ?? false}
              contentWidthClass={contentWidthClass}
              sendShortcut={prefs?.sendShortcut ?? "enter"}
            />
          </>
        )}
      </main>

      {/* Overlays & Modals */}
      <ApprovalDrawer />
      <ArtifactViewerDrawer />
      <CommandPalette />
      <SettingsModal />

      {/* Ephemeral Toast */}
      {toast ? (
        <div
          className="fixed right-5 bottom-5 z-50 flex max-w-sm items-center gap-2.5 rounded-xl border px-3.5 py-2.5 text-xs backdrop-blur-md"
          style={{
            backgroundColor:
              toast.level === "error"
                ? "var(--bg-surface)"
                : toast.level === "warning"
                ? "var(--bg-surface)"
                : "var(--bg-surface)",
            borderColor:
              toast.level === "error"
                ? "var(--danger-border)"
                : toast.level === "warning"
                ? "var(--warning-border)"
                : "var(--border-default)",
            color:
              toast.level === "error"
                ? "var(--danger-text)"
                : toast.level === "warning"
                ? "var(--warning-text)"
                : "var(--text-primary)",
            boxShadow: "var(--shadow-modal)",
          }}
        >
          <span className="flex-1 leading-relaxed">{toast.message}</span>
          <button
            type="button"
            onClick={clearToast}
            className="rounded-md p-0.5 text-[var(--text-muted)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
          >
            <X className="h-3.5 w-3.5" />
          </button>
        </div>
      ) : null}
    </div>
  );
}
