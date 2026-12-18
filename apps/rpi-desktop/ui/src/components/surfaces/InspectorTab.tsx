import {
  AlertTriangle,
  BookOpen,
  Cpu,
  Layers,
  RefreshCw,
  Shield,
  ShieldCheck,
  Sparkles,
  Trash2,
  Wrench,
} from "lucide-react";
import { useState } from "react";
import type { Session } from "../../protocol/types";
import { useDesktopStore, type SessionViewState } from "../../store";

interface InspectorTabProps {
  session: Session;
  view: SessionViewState;
}

function fmtNum(n?: number | null): string {
  if (n === null || n === undefined) return "—";
  return n.toLocaleString();
}

export function InspectorTab({ session, view }: InspectorTabProps) {
  const ensureSessionOpen = useDesktopStore((s) => s.ensureSessionOpen);
  const refreshInspectorData = useDesktopStore((s) => s.refreshInspectorData);
  const revokeSessionGrant = useDesktopStore((s) => s.revokeSessionGrant);
  const clearSessionGrants = useDesktopStore((s) => s.clearSessionGrants);
  const compactSession = useDesktopStore((s) => s.compactSession);

  const [compactSummary, setCompactSummary] = useState("");
  const [compacting, setCompacting] = useState(false);

  const permissions = view.permissions;
  const resources = view.resources;
  const isIdle = session.status === "idle";
  const shadowedWarnings = permissions?.shadowedWarnings ?? [];
  const sessionGrants = permissions?.sessionGrants ?? [];
  const effectiveRules = permissions?.effectiveRules ?? [];
  const instructions = resources?.instructions ?? [];
  const skills = resources?.skills ?? [];
  const tools = resources?.tools ?? [];

  const handleCompact = async () => {
    setCompacting(true);
    try {
      await compactSession(session.id, compactSummary.trim() || undefined);
      setCompactSummary("");
    } finally {
      setCompacting(false);
    }
  };

  if (!session.loaded) {
    return (
      <div className="space-y-4 text-xs">
        <div className="rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4 text-[var(--text-secondary)]">
          <p className="font-semibold text-[var(--text-primary)]">
            Session not loaded in daemon memory
          </p>
          <p className="mt-1 leading-relaxed">
            History and conversation tree are browsed lock-free. Open the session to inspect live
            sandbox diagnostics, session grants, and loaded workspace resources.
          </p>
          <button
            type="button"
            onClick={() => void ensureSessionOpen(session.id)}
            className="mt-3 rounded-lg bg-[var(--btn-primary-bg)] px-3 py-1.5 text-xs font-semibold text-[var(--btn-primary-text)] transition hover:bg-[var(--btn-primary-hover)]"
          >
            Load Session
          </button>
        </div>

        {/* Cumulative Usage is available directly on persisted Session snapshot */}
        <section className="rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-3.5">
          <h4 className="mb-2 flex items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wider text-[var(--text-muted)]">
            <Cpu className="h-3.5 w-3.5" />
            Session Usage
          </h4>
          <div className="grid grid-cols-2 gap-2 font-mono text-[11px]">
            <div className="rounded-xl bg-[var(--bg-surface-subtle)] p-2.5">
              <div className="text-[10px] text-[var(--text-muted)]">Input</div>
              <div className="mt-0.5 text-[var(--text-primary)]">
                {fmtNum(session.usage.inputTokens)}
              </div>
            </div>
            <div className="rounded-xl bg-[var(--bg-surface-subtle)] p-2.5">
              <div className="text-[10px] text-[var(--text-muted)]">Output</div>
              <div className="mt-0.5 text-[var(--text-primary)]">
                {fmtNum(session.usage.outputTokens)}
              </div>
            </div>
          </div>
        </section>
      </div>
    );
  }

  return (
    <div className="space-y-3.5 text-xs">
      <div className="flex items-center justify-between px-0.5">
        <span className="font-mono text-[11px] text-[var(--text-muted)]">{session.id}</span>
        <button
          type="button"
          onClick={() => void refreshInspectorData(session.id)}
          className="inline-flex items-center gap-1 rounded-lg px-2 py-1 text-[11px] text-[var(--text-secondary)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
        >
          <RefreshCw className="h-3 w-3" />
          Refresh
        </button>
      </div>

      {/* 1. Permissions & Sandbox Diagnostics */}
      <section className="rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-3.5">
        <h4 className="mb-2.5 flex items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wider text-[var(--text-muted)]">
          <Shield className="h-3.5 w-3.5" />
          Permissions &amp; OS Sandbox
        </h4>
        {permissions ? (
          <div className="space-y-2.5">
            <div className="grid grid-cols-2 gap-2">
              <div className="rounded-xl bg-[var(--bg-surface-subtle)] p-2.5">
                <div className="text-[10px] text-[var(--text-muted)]">Mode</div>
                <div className="mt-0.5 font-mono font-medium text-[var(--text-primary)]">
                  {permissions.mode}
                </div>
              </div>
              <div className="rounded-xl bg-[var(--bg-surface-subtle)] p-2.5">
                <div className="text-[10px] text-[var(--text-muted)]">Sandbox</div>
                <div
                  className="mt-0.5 font-mono font-medium"
                  style={{
                    color: permissions.sandboxActive
                      ? "var(--success-text)"
                      : "var(--warning-text)",
                  }}
                >
                  {permissions.sandboxMode} ({permissions.sandboxActive ? "active" : "inactive"})
                </div>
              </div>
            </div>
            <div className="flex items-center justify-between text-[11px] text-[var(--text-secondary)]">
              <span>Workspace trust</span>
              <span className="font-mono text-[var(--text-primary)]">
                {permissions.workspaceTrust}
              </span>
            </div>
            {permissions.sandboxUnavailableReason ? (
              <div
                className="flex items-start gap-1.5 rounded-xl border p-2.5 text-[11px]"
                style={{
                  borderColor: "var(--warning-border)",
                  backgroundColor: "var(--warning-bg)",
                  color: "var(--warning-text)",
                }}
              >
                <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0" />
                <span>{permissions.sandboxUnavailableReason}</span>
              </div>
            ) : null}
            {shadowedWarnings.length > 0 ? (
              <div
                className="space-y-1 rounded-xl border p-2.5 text-[11px]"
                style={{
                  borderColor: "var(--warning-border)",
                  backgroundColor: "var(--warning-bg)",
                  color: "var(--warning-text)",
                }}
              >
                <div className="font-semibold">Shadowed rules</div>
                {shadowedWarnings.map((w, i) => (
                  <div key={i}>{w}</div>
                ))}
              </div>
            ) : null}

            {/* Session Grants */}
            <div className="pt-1">
              <div className="mb-1.5 flex items-center justify-between">
                <span className="text-[11px] font-medium text-[var(--text-secondary)]">
                  Session Grants ({sessionGrants.length})
                </span>
                {sessionGrants.length > 0 ? (
                  <button
                    type="button"
                    onClick={() => void clearSessionGrants(session.id)}
                    className="text-[11px] hover:underline"
                    style={{ color: "var(--danger-text)" }}
                  >
                    Clear all
                  </button>
                ) : null}
              </div>
              {sessionGrants.length === 0 ? (
                <div className="text-[11px] text-[var(--text-muted)]">
                  No temporary session grants active.
                </div>
              ) : (
                <div className="space-y-1.5">
                  {sessionGrants.map((grant) => (
                    <div
                      key={grant.id}
                      className="flex items-center justify-between gap-2 rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)] px-2.5 py-1.5"
                    >
                      <div className="min-w-0">
                        <div className="truncate font-mono text-[11px] text-[var(--text-primary)]">
                          {grant.summary}
                        </div>
                        <div className="font-mono text-[10px] text-[var(--text-muted)]">
                          {grant.id}
                        </div>
                      </div>
                      <button
                        type="button"
                        onClick={() => void revokeSessionGrant(session.id, grant.id)}
                        title="Revoke grant"
                        className="rounded-md p-1 text-[var(--text-muted)] transition hover:bg-[var(--danger-bg)]"
                        style={{ color: "var(--text-muted)" }}
                      >
                        <Trash2 className="h-3.5 w-3.5" />
                      </button>
                    </div>
                  ))}
                </div>
              )}
            </div>

            {/* Effective Rules */}
            {effectiveRules.length > 0 ? (
              <details className="pt-1">
                <summary className="cursor-pointer text-[11px] text-[var(--text-secondary)] hover:text-[var(--text-primary)]">
                  Effective Rules ({effectiveRules.length})
                </summary>
                <div className="mt-1.5 max-h-40 space-y-1 overflow-y-auto">
                  {effectiveRules.map((rule) => (
                    <div
                      key={`${rule.tier}-${rule.id}`}
                      className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)] px-2.5 py-1.5 text-[10.5px]"
                    >
                      <div className="flex items-center justify-between">
                        <span className="font-mono text-[var(--text-primary)]">{rule.id}</span>
                        <span
                          className="font-mono font-semibold uppercase"
                          style={{
                            color:
                              rule.effect === "deny"
                                ? "var(--danger-text)"
                                : rule.effect === "allow"
                                ? "var(--success-text)"
                                : "var(--warning-text)",
                          }}
                        >
                          {rule.effect}
                        </span>
                      </div>
                      <div className="truncate text-[var(--text-muted)]">
                        {rule.tier} · {rule.summary}
                      </div>
                    </div>
                  ))}
                </div>
              </details>
            ) : null}
          </div>
        ) : (
          <div className="text-[var(--text-muted)]">Loading permissions...</div>
        )}
      </section>

      {/* 2. Effective Resources (AGENTS.md / Skills / Tools) */}
      <section className="rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-3.5">
        <h4 className="mb-2.5 flex items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wider text-[var(--text-muted)]">
          <BookOpen className="h-3.5 w-3.5" />
          Workspace Resources
        </h4>
        {resources ? (
          <div className="space-y-3">
            <div>
              <div className="mb-1 text-[11px] font-medium text-[var(--text-secondary)]">
                Instructions ({instructions.length})
              </div>
              {instructions.length === 0 ? (
                <div className="text-[11px] text-[var(--text-muted)]">None discovered.</div>
              ) : (
                <ul className="space-y-1 font-mono text-[10.5px] text-[var(--text-secondary)]">
                  {instructions.map((path) => (
                    <li key={path} className="truncate" title={path}>
                      {path}
                    </li>
                  ))}
                </ul>
              )}
            </div>

            <div>
              <div className="mb-1 flex items-center gap-1 text-[11px] font-medium text-[var(--text-secondary)]">
                <Sparkles className="h-3 w-3 text-[var(--accent)]" />
                Skills ({skills.length})
              </div>
              {skills.length === 0 ? (
                <div className="text-[11px] text-[var(--text-muted)]">No skills discovered.</div>
              ) : (
                <div className="flex flex-wrap gap-1.5">
                  {skills.map((skill) => (
                    <span
                      key={skill.name}
                      title={skill.description ?? skill.path}
                      className="rounded-md border border-[var(--accent-border)] bg-[var(--accent-soft)] px-2 py-0.5 font-mono text-[10.5px] text-[var(--accent-text)]"
                    >
                      /{skill.name}
                    </span>
                  ))}
                </div>
              )}
            </div>

            <div>
              <div className="mb-1 flex items-center gap-1 text-[11px] font-medium text-[var(--text-secondary)]">
                <Wrench className="h-3 w-3 text-[var(--text-muted)]" />
                Tools ({tools.length})
              </div>
              <div className="flex flex-wrap gap-1">
                {tools.map((t) => (
                  <span
                    key={t.name}
                    title={t.description}
                    className="rounded-md border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)] px-1.5 py-0.5 font-mono text-[10.5px] text-[var(--text-secondary)]"
                  >
                    {t.name}
                  </span>
                ))}
              </div>
            </div>
          </div>
        ) : (
          <div className="text-[var(--text-muted)]">Loading resources...</div>
        )}
      </section>

      {/* 3. Token Usage Breakdown & One-Click Compact */}
      <section className="rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-3.5">
        <h4 className="mb-2.5 flex items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wider text-[var(--text-muted)]">
          <Cpu className="h-3.5 w-3.5" />
          Usage &amp; Context Compaction
        </h4>
        <div className="grid grid-cols-3 gap-1.5 font-mono text-[11px]">
          <div className="rounded-xl bg-[var(--bg-surface-subtle)] p-2">
            <div className="text-[10px] text-[var(--text-muted)]">Input</div>
            <div className="mt-0.5 text-[var(--text-primary)]">
              {fmtNum(session.usage.inputTokens)}
            </div>
          </div>
          <div className="rounded-xl bg-[var(--bg-surface-subtle)] p-2">
            <div className="text-[10px] text-[var(--text-muted)]">Output</div>
            <div className="mt-0.5 text-[var(--text-primary)]">
              {fmtNum(session.usage.outputTokens)}
            </div>
          </div>
          <div className="rounded-xl bg-[var(--bg-surface-subtle)] p-2">
            <div className="text-[10px] text-[var(--text-muted)]">Total</div>
            <div className="mt-0.5 text-[var(--text-primary)]">
              {fmtNum(session.usage.totalTokens)}
            </div>
          </div>
        </div>

        {/* Per-Step Usage Breakdown */}
        {Object.keys(view.stepsByRun).length > 0 ? (
          <div className="mt-3 space-y-1.5">
            <div className="text-[11px] font-medium text-[var(--text-secondary)]">Recent Steps</div>
            <div className="max-h-36 space-y-1 overflow-y-auto">
              {Object.values(view.stepsByRun)
                .flat()
                .slice(-10)
                .reverse()
                .map((step) => (
                  <div
                    key={`${step.runId}-${step.stepIndex}`}
                    className="flex items-center justify-between rounded-lg bg-[var(--bg-surface-subtle)] px-2.5 py-1 font-mono text-[10.5px]"
                  >
                    <span className="truncate text-[var(--text-primary)]">
                      #{step.stepIndex} · {step.finishReason ?? step.status}
                    </span>
                    <span className="shrink-0 text-[var(--text-muted)]">
                      {fmtNum(step.usage.inputTokens)}↑ / {fmtNum(step.usage.outputTokens)}↓
                    </span>
                  </div>
                ))}
            </div>
          </div>
        ) : null}

        {/* One-Click Compact */}
        <div className="mt-3 border-t border-[var(--border-subtle)] pt-3">
          <div className="mb-1.5 flex items-center gap-1 text-[11px] font-medium text-[var(--text-secondary)]">
            <Layers className="h-3 w-3 text-[var(--accent)]" />
            Compact Context
          </div>
          <input
            type="text"
            value={compactSummary}
            disabled={!isIdle || compacting}
            onChange={(e) => setCompactSummary(e.target.value)}
            placeholder="Optional summary (auto-generated if blank)"
            className="w-full rounded-lg border border-[var(--border-default)] bg-[var(--bg-input)] px-2.5 py-1.5 text-xs text-[var(--text-primary)] placeholder-[var(--text-muted)] focus:border-[var(--accent)] focus:outline-none disabled:opacity-50"
          />
          <button
            type="button"
            disabled={!isIdle || compacting}
            onClick={() => void handleCompact()}
            className="mt-2 inline-flex w-full items-center justify-center gap-1.5 rounded-lg border border-[var(--border-default)] bg-[var(--bg-surface-subtle)] px-3 py-1.5 text-xs font-medium text-[var(--text-primary)] transition hover:bg-[var(--bg-surface-hover)] disabled:opacity-45"
          >
            <ShieldCheck className="h-3.5 w-3.5 text-[var(--accent)]" />
            {compacting
              ? "Compacting..."
              : isIdle
              ? "Compact Session"
              : "Idle required to compact"}
          </button>
        </div>
      </section>
    </div>
  );
}
