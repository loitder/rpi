import {
  AlertTriangle,
  Check,
  Copy,
  Gauge,
  GitBranch,
  Lock,
  MessageSquare,
  PanelLeft,
  RefreshCw,
  Settings,
  ShieldAlert,
} from "lucide-react";
import { useState } from "react";
import { formatCompactTokens } from "../analytics/contextMetrics";
import type {
  Session,
  SessionContextView,
  SessionPermissionsView,
  StageView,
} from "../protocol/types";
import { useDesktopStore } from "../store";

interface TopBarProps {
  session: Session | null;
  context: SessionContextView | null;
  permissions: SessionPermissionsView | null;
  lockedReadOnly: boolean;
}

export function TopBar({ session, context, permissions, lockedReadOnly }: TopBarProps) {
  const versionMismatch = useDesktopStore((s) => s.versionMismatch);
  const prefs = useDesktopStore((s) => s.prefs);
  const activeStageView = useDesktopStore((s) => s.activeStageView);
  const setActiveStageView = useDesktopStore((s) => s.setActiveStageView);
  const restartLocalDaemon = useDesktopStore((s) => s.restartLocalDaemon);
  const renameSession = useDesktopStore((s) => s.renameSession);
  const ensureSessionOpen = useDesktopStore((s) => s.ensureSessionOpen);
  const updateSessionPermissions = useDesktopStore((s) => s.updateSessionPermissions);
  const updatePreferences = useDesktopStore((s) => s.updatePreferences);
  const openSettings = useDesktopStore((s) => s.openSettings);

  const [editingTitle, setEditingTitle] = useState(false);
  const [draftTitle, setDraftTitle] = useState("");
  const [copiedPath, setCopiedPath] = useState(false);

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

  const sidebarCollapsed = prefs?.sidebarCollapsed ?? false;
  const utilization = context?.budget.utilization ?? null;
  const contextBadge =
    utilization !== null && utilization !== undefined
      ? `${Math.min(100, Math.round(utilization * 100))}%`
      : context
      ? formatCompactTokens(context.budget.currentInputTokens)
      : null;
  const contextTooltip = context
    ? `Inspector (⌘2 / ⌘.) · ${formatCompactTokens(context.budget.currentInputTokens)}${
        context.budget.usableInputTokens
          ? ` / ${formatCompactTokens(context.budget.usableInputTokens)} usable`
          : " tok"
      }${
        context.budget.lastStepCache
          ? ` · cache ${Math.round(context.budget.lastStepCache.hitRate * 100)}%`
          : ""
      } · ${context.budget.source}`
    : "Context anatomy, telemetry & policy (⌘2 / ⌘.)";

  const commitTitle = async () => {
    setEditingTitle(false);
    if (!session) return;
    const trimmed = draftTitle.trim();
    if (trimmed && trimmed !== (session.title ?? "")) {
      await renameSession(session.id, trimmed);
    }
  };

  const handleCopyCwd = async (cwd: string) => {
    try {
      await navigator.clipboard.writeText(cwd);
      setCopiedPath(true);
      window.setTimeout(() => setCopiedPath(false), 1500);
    } catch {
      // Clipboard may be unavailable.
    }
  };

  return (
    <header className="shrink-0 border-b border-[var(--border-subtle)] bg-[var(--bg-canvas)]/90 backdrop-blur-sm">
      <div className="flex h-[52px] items-center gap-3 px-4">
        {/* Sidebar Expand Button (shown when sidebar is collapsed) */}
        {sidebarCollapsed ? (
          <button
            type="button"
            onClick={() => void updatePreferences({ sidebarCollapsed: false })}
            title="Expand sidebar (⌘B)"
            className="rounded-lg p-1.5 text-[var(--text-secondary)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
          >
            <PanelLeft className="h-4 w-4" />
          </button>
        ) : null}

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
                  className="w-72 rounded-lg border border-[var(--accent)] bg-[var(--bg-input)] px-2 py-0.5 text-sm font-medium text-[var(--text-primary)] focus:outline-none"
                />
              ) : (
                <button
                  type="button"
                  onClick={() => {
                    setDraftTitle(session.title ?? "");
                    setEditingTitle(true);
                  }}
                  title="Click to rename session"
                  className="truncate text-[13.5px] font-semibold tracking-tight text-[var(--text-primary)] transition hover:text-[var(--accent-text)]"
                >
                  {session.title || session.id}
                </button>
              )}
              {!session.loaded ? (
                <span className="shrink-0 rounded-full border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)] px-2 py-0.5 text-[10px] font-medium text-[var(--text-muted)]">
                  disk · read-only until send
                </span>
              ) : null}
            </div>
            <button
              type="button"
              onClick={() => void handleCopyCwd(session.cwd)}
              title="Click to copy workspace path"
              className="group inline-flex max-w-full items-center gap-1 font-mono text-[11px] text-[var(--text-muted)] transition hover:text-[var(--text-secondary)]"
            >
              <span className="truncate">{session.cwd}</span>
              {copiedPath ? (
                <Check
                  className="h-3 w-3 shrink-0"
                  style={{ color: "var(--success-text)" }}
                />
              ) : (
                <Copy className="h-2.5 w-2.5 shrink-0 opacity-0 transition group-hover:opacity-100" />
              )}
            </button>
          </div>
        ) : (
          <div className="flex-1 text-xs text-[var(--text-muted)]">
            Select or create a session
          </div>
        )}

        {/* Stage Segmented Switcher (Chat | Context | Tree) & Quick Settings */}
        <div className="flex items-center gap-1.5">
          {session ? (
            <div className="flex items-center rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)] p-0.5">
              {(
                [
                  { id: "chat", label: "Chat", icon: MessageSquare, title: "Conversation timeline (⌘1)" },
                  { id: "context", label: "Inspector", icon: Gauge, title: contextTooltip },
                  { id: "tree", label: "Tree", icon: GitBranch, title: "Context-aware conversation DAG (⌘3)" },
                ] as Array<{ id: StageView; label: string; icon: typeof MessageSquare; title: string }>
              ).map((tab) => {
                const Icon = tab.icon;
                const active = activeStageView === tab.id;
                return (
                  <button
                    key={tab.id}
                    type="button"
                    onClick={() => setActiveStageView(tab.id)}
                    title={tab.title}
                    className={`inline-flex items-center gap-1.5 rounded-lg px-2.5 py-1 text-xs font-medium transition ${
                      active
                        ? "bg-[var(--bg-surface)] text-[var(--text-primary)]"
                        : "text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
                    }`}
                    style={active ? { boxShadow: "var(--shadow-xs)" } : undefined}
                  >
                    <Icon className="h-3.5 w-3.5" />
                    <span className="hidden sm:inline">{tab.label}</span>
                    {tab.id === "context" && contextBadge ? (
                      <span className="rounded bg-[var(--bg-surface-subtle)] px-1 py-0.2 font-mono text-[10px] text-[var(--text-muted)] tabular-nums">
                        {contextBadge}
                      </span>
                    ) : null}
                  </button>
                );
              })}
            </div>
          ) : null}

          {sidebarCollapsed ? (
            <button
              type="button"
              onClick={() => openSettings("appearance")}
              title="Settings (⌘,)"
              className="rounded-lg p-1.5 text-[var(--text-muted)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
            >
              <Settings className="h-4 w-4" />
            </button>
          ) : null}
        </div>
      </div>

      {/* Exception Banner 1: Daemon Protocol Version Mismatch */}
      {versionMismatch ? (
        <div
          className="flex items-center justify-between gap-3 border-t px-4 py-2 text-xs"
          style={{
            borderColor: "var(--warning-border)",
            backgroundColor: "var(--warning-bg)",
            color: "var(--warning-text)",
          }}
        >
          <div className="flex items-center gap-2">
            <AlertTriangle className="h-4 w-4 shrink-0" />
            <span>
              Local daemon protocol version mismatch (running{" "}
              <code className="font-mono font-semibold">{versionMismatch.running}</code>, expected{" "}
              <code className="font-mono font-semibold">{versionMismatch.expected}</code>).
            </span>
          </div>
          <button
            type="button"
            onClick={() => void restartLocalDaemon(false)}
            className="inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1 font-medium transition hover:brightness-95"
            style={{
              borderColor: "var(--warning-border)",
              backgroundColor: "var(--bg-surface)",
              color: "var(--warning-text)",
            }}
          >
            <RefreshCw className="h-3.5 w-3.5" />
            Restart Local Daemon
          </button>
        </div>
      ) : null}

      {/* Exception Banner 2: 423 session_locked Read-Only Degradation */}
      {lockedReadOnly && session ? (
        <div
          className="flex items-center justify-between gap-3 border-t px-4 py-2 text-xs"
          style={{
            borderColor: "var(--warning-border)",
            backgroundColor: "var(--warning-bg)",
            color: "var(--warning-text)",
          }}
        >
          <div className="flex items-center gap-2">
            <Lock className="h-4 w-4 shrink-0" />
            <span>
              This session is locked by another process (for example{" "}
              <code className="font-mono">rpi --embedded</code>). Viewing in read-only mode.
            </span>
          </div>
          <button
            type="button"
            onClick={() => void ensureSessionOpen(session.id)}
            className="rounded-lg border px-2.5 py-1 font-medium transition hover:brightness-95"
            style={{
              borderColor: "var(--warning-border)",
              backgroundColor: "var(--bg-surface)",
              color: "var(--warning-text)",
            }}
          >
            Retry Open
          </button>
        </div>
      ) : null}

      {/* Exception Banner 3: Untrusted Repository `.rpi/config.toml` (Zero popup on normal dirs) */}
      {hasUntrustedRepoPolicy && session ? (
        <div
          className="flex flex-wrap items-center justify-between gap-3 border-t px-4 py-2 text-xs"
          style={{
            borderColor: "var(--accent-border)",
            backgroundColor: "var(--accent-soft)",
            color: "var(--accent-text)",
          }}
        >
          <div className="flex items-center gap-2">
            <ShieldAlert className="h-4 w-4 shrink-0" />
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
              className="rounded-lg bg-[var(--accent)] px-2.5 py-1 font-medium text-[var(--accent-fg)] transition hover:bg-[var(--accent-hover)]"
            >
              Trust
            </button>
            <button
              type="button"
              onClick={() =>
                void updateSessionPermissions(session.id, { workspaceTrust: "trust_parent" })
              }
              className="rounded-lg border border-[var(--accent-border)] bg-[var(--bg-surface)] px-2.5 py-1 font-medium text-[var(--accent-text)] transition hover:bg-[var(--bg-surface-hover)]"
            >
              Trust Parent
            </button>
            <button
              type="button"
              onClick={() =>
                void updateSessionPermissions(session.id, { workspaceTrust: "untrust" })
              }
              className="rounded-lg border border-[var(--border-default)] bg-[var(--bg-surface)] px-2.5 py-1 text-[var(--text-secondary)] transition hover:bg-[var(--bg-surface-hover)]"
            >
              Keep Ignored
            </button>
          </div>
        </div>
      ) : null}
    </header>
  );
}
