import {
  AlertTriangle,
  Clock,
  ShieldAlert,
  ShieldCheck,
  ShieldOff,
  Terminal,
  XOctagon,
} from "lucide-react";
import { useEffect, useState } from "react";
import type { ApprovalDecision, ApprovalRequest, ApprovalScope } from "../protocol/types";
import { useDesktopStore } from "../store";

interface ApprovalCardProps {
  approval: ApprovalRequest;
  compact?: boolean;
  onJumpToSession?: () => void;
}

function formatScope(scope?: ApprovalScope | null): string | null {
  if (!scope) return null;
  switch (scope.kind) {
    case "command_prefix":
      return `prefix: ${scope.prefix.join(" ")}`;
    case "command":
      return `exact: ${scope.command}`;
    case "path":
      return `path: ${scope.path}`;
    case "directory":
      return `dir: ${scope.path}`;
    case "arguments":
      return "exact arguments";
    default:
      return null;
  }
}

function formatOrigin(approval: ApprovalRequest): string {
  switch (approval.origin.kind) {
    case "builtin":
      return "Builtin";
    case "mcp":
      return `MCP · ${approval.origin.server}/${approval.origin.tool}`;
    case "extension":
      return `Ext · ${approval.origin.name}`;
    case "dynamic":
      return "Dynamic";
    default:
      return "Tool";
  }
}

function riskBadgeStyle(level?: string | null): string {
  switch (level) {
    case "critical":
      return "border-rose-500/50 bg-rose-500/20 text-rose-200";
    case "high":
      return "border-orange-500/50 bg-orange-500/20 text-orange-200";
    case "medium":
      return "border-amber-500/40 bg-amber-500/15 text-amber-200";
    default:
      return "border-zinc-700 bg-zinc-800 text-zinc-300";
  }
}

export function ApprovalCard({ approval, compact = false, onJumpToSession }: ApprovalCardProps) {
  const replyApproval = useDesktopStore((s) => s.replyApproval);
  const [submitting, setSubmitting] = useState(false);
  const [showDenyReason, setShowDenyReason] = useState(false);
  const [denyReason, setDenyReason] = useState("");
  const [remainingSec, setRemainingSec] = useState<number | null>(null);

  useEffect(() => {
    if (!approval.expiresAt) {
      setRemainingSec(null);
      return;
    }
    const deadline = Date.parse(approval.expiresAt);
    if (Number.isNaN(deadline)) return;

    const tick = () => {
      const left = Math.max(0, Math.ceil((deadline - Date.now()) / 1000));
      setRemainingSec(left);
    };
    tick();
    const id = window.setInterval(tick, 1000);
    return () => window.clearInterval(id);
  }, [approval.expiresAt]);

  const args = approval.arguments as Record<string, unknown>;
  const command = typeof args.command === "string" ? args.command : null;
  const target =
    approval.targetPath ??
    (typeof args.path === "string" ? args.path : null) ??
    (typeof args.file_path === "string" ? args.file_path : null);
  const scopeText = formatScope(approval.sessionScope);

  const allowed = new Set<ApprovalDecision>(approval.allowedDecisions);

  const handleDecision = async (decision: ApprovalDecision) => {
    setSubmitting(true);
    try {
      await replyApproval(
        approval.id,
        decision,
        decision === "deny" || decision === "deny_always" ? denyReason : undefined
      );
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div
      className={`rounded-xl border border-amber-500/40 bg-zinc-900/95 shadow-lg ${
        compact ? "p-3" : "mx-auto w-full max-w-3xl p-4"
      }`}
    >
      {/* Header row */}
      <div className="flex flex-wrap items-center gap-2 text-xs">
        <ShieldAlert className="h-4 w-4 shrink-0 text-amber-400" />
        <span className="font-semibold text-zinc-100">{approval.toolName}</span>
        <span className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[10.5px] text-zinc-300">
          {formatOrigin(approval)}
        </span>
        <span className="rounded bg-zinc-800/80 px-1.5 py-0.5 text-[10.5px] text-zinc-400">
          {approval.kind.replace(/_/g, " ")}
        </span>
        {approval.riskLevel ? (
          <span
            className={`rounded border px-1.5 py-0.5 text-[10.5px] font-medium uppercase ${riskBadgeStyle(
              approval.riskLevel
            )}`}
          >
            {approval.riskLevel}
          </span>
        ) : null}
        {approval.ruleId ? (
          <span className="font-mono text-[10.5px] text-zinc-500">rule:{approval.ruleId}</span>
        ) : null}
        {remainingSec !== null ? (
          <span
            className={`ml-auto inline-flex items-center gap-1 font-mono text-[11px] ${
              remainingSec <= 15 ? "text-rose-400" : "text-zinc-400"
            }`}
          >
            <Clock className="h-3 w-3" />
            {remainingSec}s
          </span>
        ) : null}
      </div>

      {/* Risk badges */}
      {approval.riskBadges && approval.riskBadges.length > 0 ? (
        <div className="mt-2 flex flex-wrap gap-1.5">
          {approval.riskBadges.map((badge) => (
            <span
              key={badge}
              className="inline-flex items-center gap-1 rounded bg-rose-950/60 px-1.5 py-0.5 text-[10.5px] text-rose-300"
            >
              <AlertTriangle className="h-3 w-3" />
              {badge}
            </span>
          ))}
        </div>
      ) : null}

      {/* Reason */}
      <p className="mt-2 text-xs text-zinc-300">{approval.reason}</p>

      {/* Command / Path preview */}
      {command ? (
        <div className="mt-2 flex items-start gap-2 rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-2 font-mono text-xs text-zinc-200">
          <Terminal className="mt-0.5 h-3.5 w-3.5 shrink-0 text-zinc-500" />
          <code className="break-all whitespace-pre-wrap">{command}</code>
        </div>
      ) : target ? (
        <div className="mt-2 rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 font-mono text-xs text-zinc-200 break-all">
          {target}
        </div>
      ) : Object.keys(args).length > 0 ? (
        <pre className="mt-2 max-h-32 overflow-auto rounded-lg border border-zinc-800 bg-zinc-950 p-2 font-mono text-[11px] text-zinc-300">
          {JSON.stringify(args, null, 2)}
        </pre>
      ) : null}

      {scopeText && allowed.has("allow_session") ? (
        <div className="mt-2 text-[11px] text-zinc-400">
          Session scope: <code className="font-mono text-zinc-200">{scopeText}</code>
        </div>
      ) : null}

      {/* Optional Deny Reason */}
      {showDenyReason ? (
        <div className="mt-2.5 flex items-center gap-2">
          <input
            type="text"
            value={denyReason}
            onChange={(e) => setDenyReason(e.target.value)}
            placeholder="Optional denial reason for the model..."
            className="flex-1 rounded-lg border border-zinc-700 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-500 focus:border-sky-500 focus:outline-none"
            onKeyDown={(e) => {
              if (e.key === "Enter") {
                void handleDecision("deny");
              }
            }}
          />
          <button
            type="button"
            disabled={submitting}
            onClick={() => void handleDecision("deny")}
            className="rounded-lg bg-rose-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-rose-500 disabled:opacity-50"
          >
            Confirm Deny
          </button>
        </div>
      ) : null}

      {/* Decision buttons strictly matching `allowedDecisions` */}
      <div className="mt-3 flex flex-wrap items-center gap-2">
        {allowed.has("allow_once") ? (
          <button
            type="button"
            disabled={submitting}
            onClick={() => void handleDecision("allow_once")}
            className="inline-flex items-center gap-1.5 rounded-lg bg-emerald-600 px-3 py-1.5 text-xs font-medium text-white transition hover:bg-emerald-500 disabled:opacity-50"
          >
            <ShieldCheck className="h-3.5 w-3.5" />
            Allow Once
          </button>
        ) : null}

        {allowed.has("allow_session") ? (
          <button
            type="button"
            disabled={submitting}
            onClick={() => void handleDecision("allow_session")}
            className="inline-flex items-center gap-1.5 rounded-lg border border-emerald-500/40 bg-emerald-500/15 px-3 py-1.5 text-xs font-medium text-emerald-200 transition hover:bg-emerald-500/25 disabled:opacity-50"
          >
            Allow for Session
          </button>
        ) : null}

        {allowed.has("allow_always") ? (
          <button
            type="button"
            disabled={submitting}
            onClick={() => void handleDecision("allow_always")}
            title="Persists rule to $RPI_HOME/workspaces.toml (zero repo pollution)"
            className="inline-flex items-center gap-1.5 rounded-lg border border-sky-500/40 bg-sky-500/15 px-3 py-1.5 text-xs font-medium text-sky-200 transition hover:bg-sky-500/25 disabled:opacity-50"
          >
            Always Allow
          </button>
        ) : null}

        {allowed.has("deny") ? (
          <button
            type="button"
            disabled={submitting}
            onClick={() => {
              if (showDenyReason) {
                void handleDecision("deny");
              } else {
                setShowDenyReason(true);
              }
            }}
            className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-700 bg-zinc-800 px-3 py-1.5 text-xs font-medium text-zinc-200 transition hover:bg-zinc-700 disabled:opacity-50"
          >
            <ShieldOff className="h-3.5 w-3.5 text-zinc-400" />
            Deny
          </button>
        ) : null}

        {allowed.has("deny_always") ? (
          <button
            type="button"
            disabled={submitting}
            onClick={() => void handleDecision("deny_always")}
            title="Persists deny rule to $RPI_HOME/workspaces.toml"
            className="inline-flex items-center gap-1.5 rounded-lg border border-rose-500/35 bg-rose-500/10 px-3 py-1.5 text-xs font-medium text-rose-300 transition hover:bg-rose-500/20 disabled:opacity-50"
          >
            Always Deny
          </button>
        ) : null}

        {allowed.has("cancel_run") ? (
          <button
            type="button"
            disabled={submitting}
            onClick={() => void handleDecision("cancel_run")}
            className="inline-flex items-center gap-1.5 rounded-lg border border-rose-500/40 bg-rose-950/40 px-3 py-1.5 text-xs font-medium text-rose-300 transition hover:bg-rose-900/50 disabled:opacity-50"
          >
            <XOctagon className="h-3.5 w-3.5" />
            Cancel Run
          </button>
        ) : null}

        {onJumpToSession ? (
          <button
            type="button"
            onClick={onJumpToSession}
            className="ml-auto text-xs text-sky-400 hover:text-sky-300 hover:underline"
          >
            Open session →
          </button>
        ) : null}
      </div>
    </div>
  );
}
