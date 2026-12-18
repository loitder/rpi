import { GitBranch, SlidersHorizontal, X } from "lucide-react";
import { useRef, type ReactNode } from "react";
import type { Session } from "../protocol/types";
import { useDesktopStore, type SessionViewState } from "../store";
import { InspectorTab } from "./surfaces/InspectorTab";
import { TreeTab } from "./surfaces/TreeTab";

export interface SurfaceTabDefinition {
  id: string;
  label: string;
  icon: ReactNode;
  render: (props: { session: Session; view: SessionViewState }) => ReactNode;
}

/**
 * Pluggable Right-Side Workspace Surface registry.
 *
 * Stage 1 registers only real, functional modules (`inspector` and `tree`).
 * Stage 2+ (`files`/`diff`), Stage 3 (`browser`), and Stage 4 (`computer`) plug into this exact
 * registry without refactoring the shell layout.
 */
const SURFACE_TABS: SurfaceTabDefinition[] = [
  {
    id: "inspector",
    label: "Inspector",
    icon: <SlidersHorizontal className="h-3.5 w-3.5" />,
    render: ({ session, view }) => <InspectorTab session={session} view={view} />,
  },
  {
    id: "tree",
    label: "Tree",
    icon: <GitBranch className="h-3.5 w-3.5" />,
    render: ({ session, view }) => <TreeTab session={session} view={view} />,
  },
];

interface RightSurfaceProps {
  session: Session | null;
  view: SessionViewState | null;
}

export function RightSurface({ session, view }: RightSurfaceProps) {
  const prefs = useDesktopStore((s) => s.prefs);
  const toggleRightSurface = useDesktopStore((s) => s.toggleRightSurface);
  const setRightSurfaceWidth = useDesktopStore((s) => s.setRightSurfaceWidth);
  const loadSessionTree = useDesktopStore((s) => s.loadSessionTree);
  const refreshInspectorData = useDesktopStore((s) => s.refreshInspectorData);

  const draggingRef = useRef(false);

  if (!prefs?.rightSurfaceOpen || !session || !view) {
    return null;
  }

  const activeTabId = prefs.rightSurfaceTab || "inspector";
  const activeTab = SURFACE_TABS.find((t) => t.id === activeTabId) ?? SURFACE_TABS[0];
  const width = prefs.rightSurfaceWidth || 360;

  const startResize = (startX: number) => {
    draggingRef.current = true;
    const startWidth = width;

    const onMove = (ev: MouseEvent) => {
      if (!draggingRef.current) return;
      const delta = startX - ev.clientX;
      const next = Math.max(280, Math.min(680, startWidth + delta));
      void setRightSurfaceWidth(next);
    };

    const onUp = () => {
      draggingRef.current = false;
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
    };

    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
  };

  return (
    <aside
      style={{ width: `${width}px` }}
      className="relative flex h-full shrink-0 flex-col border-l border-[var(--border-subtle)] bg-[var(--bg-sidebar)]"
    >
      {/* Drag Resize Handle */}
      <div
        onMouseDown={(e) => startResize(e.clientX)}
        className="absolute top-0 bottom-0 left-0 z-10 w-1 cursor-col-resize transition hover:bg-[var(--accent)]/50"
      />

      {/* Surface Tabs Header */}
      <div className="flex h-[52px] shrink-0 items-center justify-between border-b border-[var(--border-subtle)] px-3">
        <div className="flex items-center gap-1">
          {SURFACE_TABS.map((tab) => {
            const selected = tab.id === activeTab.id;
            return (
              <button
                key={tab.id}
                type="button"
                onClick={() => {
                  if (tab.id !== activeTab.id) {
                    void toggleRightSurface(tab.id as "inspector" | "tree");
                  } else if (tab.id === "tree") {
                    void loadSessionTree(session.id);
                  } else {
                    void refreshInspectorData(session.id);
                  }
                }}
                className={`inline-flex items-center gap-1.5 rounded-lg px-2.5 py-1 text-xs font-medium transition ${
                  selected
                    ? "border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-[var(--text-primary)]"
                    : "text-[var(--text-secondary)] hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
                }`}
                style={selected ? { boxShadow: "var(--shadow-xs)" } : undefined}
              >
                {tab.icon}
                <span>{tab.label}</span>
              </button>
            );
          })}
        </div>
        <button
          type="button"
          onClick={() => void toggleRightSurface()}
          className="rounded-lg p-1 text-[var(--text-muted)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
        >
          <X className="h-3.5 w-3.5" />
        </button>
      </div>

      {/* Surface Body */}
      <div className="flex-1 overflow-y-auto p-3.5">{activeTab.render({ session, view })}</div>
    </aside>
  );
}
