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

  const list = Object.values(approvals).sort((a, b) =>
    a.createdAt.localeCompare(b.createdAt)
  );

  return (
    <div className="fixed inset-0 z-40 flex justify-end bg-black/50 backdrop-blur-xs">
      <div className="flex h-full w-full max-w-lg flex-col border-l border-zinc-800 bg-zinc-950 shadow-2xl">
        <div className="flex items-center justify-between border-b border-zinc-800 px-4 py-3">
          <div className="flex items-center gap-2 text-sm font-semibold text-zinc-100">
            <ShieldAlert className="h-4 w-4 text-amber-400" />
            <span>Global Pending Approvals ({list.length})</span>
          </div>
          <button
            type="button"
            onClick={() => setOpen(false)}
            className="rounded-lg p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        <div className="flex-1 space-y-3 overflow-y-auto p-4">
          {list.length === 0 ? (
            <div className="py-12 text-center text-xs text-zinc-500">
              All clear — no pending tool approvals across any session.
            </div>
          ) : (
            list.map((approval) => {
              const session = sessions[approval.sessionId];
              return (
                <div key={approval.id} className="space-y-1">
                  <div className="flex items-center justify-between px-1 text-[11px] text-zinc-400">
                    <span className="truncate font-medium text-zinc-300">
                      {session?.title || approval.sessionId}
                    </span>
                    <span className="truncate font-mono text-[10.5px] text-zinc-500">
                      {approval.cwd}
                    </span>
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
