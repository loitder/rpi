import {
  AlertTriangle,
  Clock,
  ShieldAlert,
  ShieldCheck,
  ShieldOff,
  Terminal,
  XOctagon,
} from "lucide-react";
import { useEffect, useState, type CSSProperties } from "react";
import type { ApprovalDecision, ApprovalRequest, ApprovalScope } from "../protocol/types";
import { useDesktopStore } from "../store";

interface ApprovalCardProps {
  approval: ApprovalRequest;
  compact?: boolean;
  contentWidthClass?: string;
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

function riskBadgeStyle(level?: string | null): CSSProperties {
  switch (level) {
    case "critical":
    case "high":
      return {
        borderColor: "var(--danger-border)",
        backgroundColor: "var(--danger-bg)",
        color: "var(--danger-text)",
      };
    case "medium":
      return {
        borderColor: "var(--warning-border)",
        backgroundColor: "var(--warning-bg)",
        color: "var(--warning-text)",
      };
    default:
      return {
        borderColor: "var(--border-default)",
        backgroundColor: "var(--bg-surface-subtle)",
        color: "var(--text-secondary)",
      };
  }
}

export function ApprovalCard({
  approval,
  compact = false,
  contentWidthClass = "max-w-3xl",
  onJumpToSession,
}: ApprovalCardProps) {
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
      className={`rounded-2xl border bg-[var(--bg-surface)] ${
        compact ? "p-3.5" : `mx-auto w-full ${contentWidthClass} p-4`
      }`}
      style={{
        borderColor: "var(--warning-border)",
        boxShadow: "var(--shadow-card)",
      }}
    >
      {/* Header row */}
      <div className="flex flex-wrap items-center gap-2 text-xs">
        <ShieldAlert className="h-4 w-4 shrink-0" style={{ color: "var(--warning-text)" }} />
        <span className="font-semibold text-[var(--text-primary)]">{approval.toolName}</span>
        <span className="rounded-md bg-[var(--bg-surface-subtle)] px-1.5 py-0.5 font-mono text-[10.5px] text-[var(--text-secondary)]">
          {formatOrigin(approval)}
        </span>
        <span className="rounded-md bg-[var(--bg-surface-subtle)] px-1.5 py-0.5 text-[10.5px] text-[var(--text-muted)]">
          {approval.kind.replace(/_/g, " ")}
        </span>
        {approval.riskLevel ? (
          <span
            className="rounded-md border px-1.5 py-0.5 text-[10.5px] font-semibold uppercase"
            style={riskBadgeStyle(approval.riskLevel)}
          >
            {approval.riskLevel}
          </span>
        ) : null}
        {approval.ruleId ? (
          <span className="font-mono text-[10.5px] text-[var(--text-muted)]">
            rule:{approval.ruleId}
          </span>
        ) : null}
        {remainingSec !== null ? (
          <span
            className="ml-auto inline-flex items-center gap-1 font-mono text-[11px]"
            style={{ color: remainingSec <= 15 ? "var(--danger-text)" : "var(--text-muted)" }}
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
              className="inline-flex items-center gap-1 rounded-md border px-1.5 py-0.5 text-[10.5px]"
              style={{
                borderColor: "var(--danger-border)",
                backgroundColor: "var(--danger-bg)",
                color: "var(--danger-text)",
              }}
            >
              <AlertTriangle className="h-3 w-3" />
              {badge}
            </span>
          ))}
        </div>
      ) : null}

      {/* Reason */}
      <p className="mt-2 text-xs leading-relaxed text-[var(--text-secondary)]">{approval.reason}</p>

      {/* Command / Path preview */}
      {command ? (
        <div className="mt-2 flex items-start gap-2 rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-code)] px-3 py-2 font-mono text-xs text-[var(--text-primary)]">
          <Terminal className="mt-0.5 h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
          <code className="break-all whitespace-pre-wrap">{command}</code>
        </div>
      ) : target ? (
        <div className="mt-2 rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-code)] px-3 py-1.5 font-mono text-xs break-all text-[var(--text-primary)]">
          {target}
        </div>
      ) : Object.keys(args).length > 0 ? (
        <pre className="mt-2 max-h-32 overflow-auto rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-code)] p-2.5 font-mono text-[11px] text-[var(--text-secondary)]">
          {JSON.stringify(args, null, 2)}
        </pre>
      ) : null}

      {scopeText && allowed.has("allow_session") ? (
        <div className="mt-2 text-[11px] text-[var(--text-muted)]">
          Session scope:{" "}
          <code className="rounded bg-[var(--bg-surface-subtle)] px-1 py-0.5 font-mono text-[var(--text-primary)]">
            {scopeText}
          </code>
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
            className="flex-1 rounded-lg border border-[var(--border-default)] bg-[var(--bg-input)] px-2.5 py-1.5 text-xs text-[var(--text-primary)] placeholder-[var(--text-muted)] focus:border-[var(--accent)] focus:outline-none"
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
            className="rounded-lg px-3 py-1.5 text-xs font-medium text-white transition hover:brightness-110 disabled:opacity-50"
            style={{ backgroundColor: "var(--danger-solid)" }}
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
            className="inline-flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-xs font-medium text-white transition hover:brightness-110 disabled:opacity-50"
            style={{ backgroundColor: "var(--success-solid)" }}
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
            className="inline-flex items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-medium transition hover:brightness-95 disabled:opacity-50"
            style={{
              borderColor: "var(--success-border)",
              backgroundColor: "var(--success-bg)",
              color: "var(--success-text)",
            }}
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
            className="inline-flex items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-medium transition hover:brightness-95 disabled:opacity-50"
            style={{
              borderColor: "var(--accent-border)",
              backgroundColor: "var(--accent-soft)",
              color: "var(--accent-text)",
            }}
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
            className="inline-flex items-center gap-1.5 rounded-lg border border-[var(--border-default)] bg-[var(--bg-surface-subtle)] px-3 py-1.5 text-xs font-medium text-[var(--text-primary)] transition hover:bg-[var(--bg-surface-hover)] disabled:opacity-50"
          >
            <ShieldOff className="h-3.5 w-3.5 text-[var(--text-muted)]" />
            Deny
          </button>
        ) : null}

        {allowed.has("deny_always") ? (
          <button
            type="button"
            disabled={submitting}
            onClick={() => void handleDecision("deny_always")}
            title="Persists deny rule to $RPI_HOME/workspaces.toml"
            className="inline-flex items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-medium transition hover:brightness-95 disabled:opacity-50"
            style={{
              borderColor: "var(--danger-border)",
              backgroundColor: "var(--danger-bg)",
              color: "var(--danger-text)",
            }}
          >
            Always Deny
          </button>
        ) : null}

        {allowed.has("cancel_run") ? (
          <button
            type="button"
            disabled={submitting}
            onClick={() => void handleDecision("cancel_run")}
            className="inline-flex items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-medium transition hover:brightness-95 disabled:opacity-50"
            style={{
              borderColor: "var(--danger-border)",
              backgroundColor: "var(--danger-bg)",
              color: "var(--danger-text)",
            }}
          >
            <XOctagon className="h-3.5 w-3.5" />
            Cancel Run
          </button>
        ) : null}

        {onJumpToSession ? (
          <button
            type="button"
            onClick={onJumpToSession}
            className="ml-auto text-xs font-medium text-[var(--accent-text)] hover:underline"
          >
            Open session →
          </button>
        ) : null}
      </div>
    </div>
  );
}
