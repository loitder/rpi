import { ShieldAlert, X } from "lucide-react";
import { useDesktopStore } from "../store";
import { ApprovalCard } from "./ApprovalCard";

export function ApprovalDrawer() {
  const open = useDesktopStore((s) => s.approvalDrawerOpen);
  const setOpen = useDesktopStore((s) => s.setApprovalDrawerOpen);
  const approvals = useDesktopStore((s) => s.approvals);
  const sessions = useDesktopStore((s) => s.sessions);
  const selectSession = useDesktopStore((s) => s.selectSession);

  if (!open) return null;

  const list = Object.values(approvals).sort((a, b) => a.createdAt.localeCompare(b.createdAt));

  return (
    <div
      onClick={() => setOpen(false)}
      className="fixed inset-0 z-40 flex justify-end backdrop-blur-xs"
      style={{ backgroundColor: "var(--bg-overlay)" }}
    >
      <div
        onClick={(e) => e.stopPropagation()}
        className="flex h-full w-full max-w-lg flex-col border-l border-[var(--border-default)] bg-[var(--bg-canvas)]"
        style={{ boxShadow: "var(--shadow-modal)" }}
      >
        <div className="flex items-center justify-between border-b border-[var(--border-subtle)] px-5 py-3.5">
          <div className="flex items-center gap-2 text-sm font-semibold text-[var(--text-primary)]">
            <ShieldAlert className="h-4 w-4" style={{ color: "var(--warning-text)" }} />
            <span>Global Pending Approvals ({list.length})</span>
          </div>
          <button
            type="button"
            onClick={() => setOpen(false)}
            className="rounded-lg p-1 text-[var(--text-muted)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        <div className="flex-1 space-y-3 overflow-y-auto p-4">
          {list.length === 0 ? (
            <div className="py-12 text-center text-xs text-[var(--text-muted)]">
              All clear — no pending tool approvals across any session.
            </div>
          ) : (
            list.map((approval) => {
              const session = sessions[approval.sessionId];
              return (
                <div key={approval.id} className="space-y-1.5">
                  <div className="flex items-center justify-between px-1 text-[11px] text-[var(--text-muted)]">
                    <span className="truncate font-medium text-[var(--text-secondary)]">
                      {session?.title || approval.sessionId}
                    </span>
                    <span className="truncate font-mono text-[10.5px]">{approval.cwd}</span>
                  </div>
                  <ApprovalCard
                    approval={approval}
                    compact
                    onJumpToSession={() => {
                      setOpen(false);
                      void selectSession(approval.sessionId);
                    }}
                  />
                </div>
              );
            })
          )}
        </div>
      </div>
    </div>
  );
}
