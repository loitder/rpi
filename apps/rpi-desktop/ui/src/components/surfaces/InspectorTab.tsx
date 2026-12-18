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
        <div className="rounded-xl border border-zinc-800 bg-zinc-900/50 p-3.5 text-zinc-400">
          <p className="font-medium text-zinc-200">Session not loaded in daemon memory</p>
          <p className="mt-1">
            History and conversation tree are browsed lock-free. Open the session to inspect live
            sandbox diagnostics, session grants, and loaded workspace resources.
          </p>
          <button
            type="button"
            onClick={() => void ensureSessionOpen(session.id)}
            className="mt-3 rounded-lg bg-zinc-100 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-white"
          >
            Load Session
          </button>
        </div>

        {/* Cumulative Usage is available directly on persisted Session snapshot */}
        <section className="rounded-xl border border-zinc-800/80 bg-zinc-900/40 p-3">
          <h4 className="mb-2 flex items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
            <Cpu className="h-3.5 w-3.5" />
            Session Usage
          </h4>
          <div className="grid grid-cols-2 gap-2 font-mono text-[11px]">
            <div className="rounded bg-zinc-950/70 p-2">
              <div className="text-zinc-500">Input</div>
              <div className="text-zinc-100">{fmtNum(session.usage.inputTokens)}</div>
            </div>
            <div className="rounded bg-zinc-950/70 p-2">
              <div className="text-zinc-500">Output</div>
              <div className="text-zinc-100">{fmtNum(session.usage.outputTokens)}</div>
            </div>
          </div>
        </section>
      </div>
    );
  }

  return (
    <div className="space-y-4 text-xs">
      <div className="flex items-center justify-between">
        <span className="font-mono text-[11px] text-zinc-500">{session.id}</span>
        <button
          type="button"
          onClick={() => void refreshInspectorData(session.id)}
          className="inline-flex items-center gap-1 rounded px-2 py-1 text-[11px] text-zinc-400 hover:bg-zinc-800 hover:text-zinc-200"
        >
          <RefreshCw className="h-3 w-3" />
          Refresh
        </button>
      </div>

      {/* 1. Permissions & Sandbox Diagnostics */}
      <section className="rounded-xl border border-zinc-800/80 bg-zinc-900/40 p-3">
        <h4 className="mb-2.5 flex items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
          <Shield className="h-3.5 w-3.5" />
          Permissions &amp; OS Sandbox
        </h4>
        {permissions ? (
          <div className="space-y-2">
            <div className="grid grid-cols-2 gap-2">
              <div className="rounded-lg bg-zinc-950/80 p-2">
                <div className="text-[10px] text-zinc-500">Mode</div>
                <div className="mt-0.5 font-mono font-medium text-zinc-100">
                  {permissions.mode}
                </div>
              </div>
              <div className="rounded-lg bg-zinc-950/80 p-2">
                <div className="text-[10px] text-zinc-500">Sandbox</div>
                <div
                  className={`mt-0.5 font-mono font-medium ${
                    permissions.sandboxActive ? "text-emerald-300" : "text-amber-300"
                  }`}
                >
                  {permissions.sandboxMode} ({permissions.sandboxActive ? "active" : "inactive"})
                </div>
              </div>
            </div>
            <div className="flex items-center justify-between text-[11px] text-zinc-400">
              <span>Workspace trust</span>
              <span className="font-mono text-zinc-200">{permissions.workspaceTrust}</span>
            </div>
            {permissions.sandboxUnavailableReason ? (
              <div className="flex items-start gap-1.5 rounded-lg border border-amber-500/30 bg-amber-950/20 p-2 text-[11px] text-amber-200">
                <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0" />
                <span>{permissions.sandboxUnavailableReason}</span>
              </div>
            ) : null}
            {shadowedWarnings.length > 0 ? (
              <div className="space-y-1 rounded-lg border border-amber-500/25 bg-amber-950/15 p-2 text-[11px] text-amber-200">
                <div className="font-semibold">Shadowed rules</div>
                {shadowedWarnings.map((w, i) => (
                  <div key={i} className="text-amber-300/90">
                    {w}
                  </div>
                ))}
              </div>
            ) : null}

            {/* Session Grants */}
            <div className="pt-2">
              <div className="mb-1.5 flex items-center justify-between">
                <span className="text-[11px] font-medium text-zinc-300">
                  Session Grants ({sessionGrants.length})
                </span>
                {sessionGrants.length > 0 ? (
                  <button
                    type="button"
                    onClick={() => void clearSessionGrants(session.id)}
                    className="text-[11px] text-rose-400 hover:underline"
                  >
                    Clear all
                  </button>
                ) : null}
              </div>
              {sessionGrants.length === 0 ? (
                <div className="text-[11px] text-zinc-500">No temporary session grants active.</div>
              ) : (
                <div className="space-y-1.5">
                  {sessionGrants.map((grant) => (
                    <div
                      key={grant.id}
                      className="flex items-center justify-between gap-2 rounded-lg border border-zinc-800 bg-zinc-950/80 px-2.5 py-1.5"
                    >
                      <div className="min-w-0">
                        <div className="truncate font-mono text-[11px] text-zinc-200">
                          {grant.summary}
                        </div>
                        <div className="font-mono text-[10px] text-zinc-500">{grant.id}</div>
                      </div>
                      <button
                        type="button"
                        onClick={() => void revokeSessionGrant(session.id, grant.id)}
                        title="Revoke grant"
                        className="rounded p-1 text-zinc-500 hover:bg-zinc-800 hover:text-rose-400"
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
                <summary className="cursor-pointer text-[11px] text-zinc-400 hover:text-zinc-200">
                  Effective Rules ({effectiveRules.length})
                </summary>
                <div className="mt-1.5 max-h-40 space-y-1 overflow-y-auto">
                  {effectiveRules.map((rule) => (
                    <div
                      key={`${rule.tier}-${rule.id}`}
                      className="rounded border border-zinc-800/80 bg-zinc-950/60 px-2 py-1 text-[10.5px]"
                    >
                      <div className="flex items-center justify-between">
                        <span className="font-mono text-zinc-200">{rule.id}</span>
                        <span
                          className={`font-mono uppercase ${
                            rule.effect === "deny"
                              ? "text-rose-400"
                              : rule.effect === "allow"
                              ? "text-emerald-400"
                              : "text-amber-400"
                          }`}
                        >
                          {rule.effect}
                        </span>
                      </div>
                      <div className="truncate text-zinc-500">
                        {rule.tier} · {rule.summary}
                      </div>
                    </div>
                  ))}
                </div>
              </details>
            ) : null}
          </div>
        ) : (
          <div className="text-zinc-500">Loading permissions...</div>
        )}
      </section>

      {/* 2. Effective Resources (AGENTS.md / Skills / Tools) */}
      <section className="rounded-xl border border-zinc-800/80 bg-zinc-900/40 p-3">
        <h4 className="mb-2.5 flex items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
          <BookOpen className="h-3.5 w-3.5" />
          Workspace Resources
        </h4>
        {resources ? (
          <div className="space-y-3">
            <div>
              <div className="mb-1 text-[11px] font-medium text-zinc-300">
                Instructions ({instructions.length})
              </div>
              {instructions.length === 0 ? (
                <div className="text-[11px] text-zinc-500">None discovered.</div>
              ) : (
                <ul className="space-y-1 font-mono text-[10.5px] text-zinc-400">
                  {instructions.map((path) => (
                    <li key={path} className="truncate" title={path}>
                      {path}
                    </li>
                  ))}
                </ul>
              )}
            </div>

            <div>
              <div className="mb-1 flex items-center gap-1 text-[11px] font-medium text-zinc-300">
                <Sparkles className="h-3 w-3 text-sky-400" />
                Skills ({skills.length})
              </div>
              {skills.length === 0 ? (
                <div className="text-[11px] text-zinc-500">No skills discovered.</div>
              ) : (
                <div className="flex flex-wrap gap-1.5">
                  {skills.map((skill) => (
                    <span
                      key={skill.name}
                      title={skill.description ?? skill.path}
                      className="rounded-md border border-zinc-800 bg-zinc-950 px-2 py-0.5 font-mono text-[10.5px] text-sky-300"
                    >
                      /{skill.name}
                    </span>
                  ))}
                </div>
              )}
            </div>

            <div>
              <div className="mb-1 flex items-center gap-1 text-[11px] font-medium text-zinc-300">
                <Wrench className="h-3 w-3 text-zinc-400" />
                Tools ({tools.length})
              </div>
              <div className="flex flex-wrap gap-1">
                {tools.map((t) => (
                  <span
                    key={t.name}
                    title={t.description}
                    className="rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.5 font-mono text-[10.5px] text-zinc-300"
                  >
                    {t.name}
                  </span>
                ))}
              </div>
            </div>
          </div>
        ) : (
          <div className="text-zinc-500">Loading resources...</div>
        )}
      </section>

      {/* 3. Token Usage Breakdown & One-Click Compact */}
      <section className="rounded-xl border border-zinc-800/80 bg-zinc-900/40 p-3">
        <h4 className="mb-2.5 flex items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
          <Cpu className="h-3.5 w-3.5" />
          Usage &amp; Context Compaction
        </h4>
        <div className="grid grid-cols-3 gap-1.5 font-mono text-[11px]">
          <div className="rounded bg-zinc-950/80 p-2">
            <div className="text-[10px] text-zinc-500">Input</div>
            <div className="text-zinc-100">{fmtNum(session.usage.inputTokens)}</div>
          </div>
          <div className="rounded bg-zinc-950/80 p-2">
            <div className="text-[10px] text-zinc-500">Output</div>
            <div className="text-zinc-100">{fmtNum(session.usage.outputTokens)}</div>
          </div>
          <div className="rounded bg-zinc-950/80 p-2">
            <div className="text-[10px] text-zinc-500">Total</div>
            <div className="text-zinc-100">{fmtNum(session.usage.totalTokens)}</div>
          </div>
        </div>

        {/* Per-Step Usage Breakdown */}
        {Object.keys(view.stepsByRun).length > 0 ? (
          <div className="mt-3 space-y-1.5">
            <div className="text-[11px] font-medium text-zinc-400">Recent Steps</div>
            <div className="max-h-36 space-y-1 overflow-y-auto">
              {Object.values(view.stepsByRun)
                .flat()
                .slice(-10)
                .reverse()
                .map((step) => (
                  <div
                    key={`${step.runId}-${step.stepIndex}`}
                    className="flex items-center justify-between rounded bg-zinc-950/70 px-2 py-1 font-mono text-[10.5px]"
                  >
                    <span className="truncate text-zinc-300">
                      #{step.stepIndex} · {step.finishReason ?? step.status}
                    </span>
                    <span className="shrink-0 text-zinc-500">
                      {fmtNum(step.usage.inputTokens)}↑ / {fmtNum(step.usage.outputTokens)}↓
                    </span>
                  </div>
                ))}
            </div>
          </div>
        ) : null}

        {/* One-Click Compact */}
        <div className="mt-3 border-t border-zinc-800/70 pt-3">
          <div className="mb-1.5 flex items-center gap-1 text-[11px] font-medium text-zinc-300">
            <Layers className="h-3 w-3 text-sky-400" />
            Compact Context
          </div>
          <input
            type="text"
            value={compactSummary}
            disabled={!isIdle || compacting}
            onChange={(e) => setCompactSummary(e.target.value)}
            placeholder="Optional summary (auto-generated if blank)"
            className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-200 placeholder-zinc-500 focus:border-zinc-700 focus:outline-none disabled:opacity-50"
          />
          <button
            type="button"
            disabled={!isIdle || compacting}
            onClick={() => void handleCompact()}
            className="mt-2 inline-flex w-full items-center justify-center gap-1.5 rounded-lg border border-zinc-700 bg-zinc-800 px-3 py-1.5 text-xs font-medium text-zinc-100 transition hover:bg-zinc-700 disabled:opacity-45"
          >
            <ShieldCheck className="h-3.5 w-3.5 text-sky-400" />
            {compacting ? "Compacting..." : isIdle ? "Compact Session" : "Idle required to compact"}
          </button>
        </div>
      </section>
    </div>
  );
}
