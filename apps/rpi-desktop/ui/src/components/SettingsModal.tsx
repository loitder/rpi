import { Cpu, Palette, Server, Shield, SlidersHorizontal, X } from "lucide-react";
import { useEffect, type ComponentType } from "react";
import type { SettingsTab } from "../protocol/types";
import { useDesktopStore } from "../store";
import { AppearanceTab } from "./settings/AppearanceTab";
import { ConnectionsTab } from "./settings/ConnectionsTab";
import { GeneralTab } from "./settings/GeneralTab";
import { ModelsTab } from "./settings/ModelsTab";
import { RuntimeTab } from "./settings/RuntimeTab";

const NAV_ITEMS: Array<{
  id: SettingsTab;
  label: string;
  description: string;
  icon: ComponentType<{ className?: string }>;
}> = [
  {
    id: "appearance",
    label: "Appearance",
    description: "Theme, accent & typography",
    icon: Palette,
  },
  {
    id: "general",
    label: "General",
    description: "Shortcuts, timeline & alerts",
    icon: SlidersHorizontal,
  },
  {
    id: "models",
    label: "Models",
    description: "Providers, keys & model list",
    icon: Cpu,
  },
  {
    id: "runtime",
    label: "Runtime & Safety",
    description: "Permissions, sandbox & limits",
    icon: Shield,
  },
  {
    id: "connections",
    label: "Connections",
    description: "Local daemon & remote hosts",
    icon: Server,
  },
];

export function SettingsModal() {
  const open = useDesktopStore((s) => s.settingsModalOpen);
  const activeTab = useDesktopStore((s) => s.settingsTab);
  const setOpen = useDesktopStore((s) => s.setSettingsModalOpen);
  const setTab = useDesktopStore((s) => s.setSettingsTab);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        setOpen(false);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [open, setOpen]);

  if (!open) return null;

  return (
    <div
      onClick={() => setOpen(false)}
      className="fixed inset-0 z-50 flex items-center justify-center p-4 backdrop-blur-xs"
      style={{ backgroundColor: "var(--bg-overlay)" }}
    >
      <div
        onClick={(e) => e.stopPropagation()}
        className="flex h-[min(86vh,720px)] w-full max-w-4xl overflow-hidden rounded-2xl border border-[var(--border-default)] bg-[var(--bg-canvas)]"
        style={{ boxShadow: "var(--shadow-modal)" }}
      >
        {/* Left Navigation Rail */}
        <aside className="flex w-56 shrink-0 flex-col border-r border-[var(--border-subtle)] bg-[var(--bg-sidebar)] p-3">
          <div className="mb-3 flex items-center justify-between px-2 pt-1">
            <span className="text-xs font-semibold uppercase tracking-wider text-[var(--text-muted)]">
              Settings
            </span>
            <kbd className="rounded bg-[var(--bg-surface-subtle)] px-1.5 py-0.5 font-mono text-[10px] text-[var(--text-muted)]">
              ⌘,
            </kbd>
          </div>

          <nav className="space-y-1">
            {NAV_ITEMS.map((item) => {
              const Icon = item.icon;
              const selected = activeTab === item.id;
              return (
                <button
                  key={item.id}
                  type="button"
                  onClick={() => setTab(item.id)}
                  className={`flex w-full items-center gap-2.5 rounded-xl px-2.5 py-2 text-left transition ${
                    selected
                      ? "border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-[var(--text-primary)]"
                      : "border border-transparent text-[var(--text-secondary)] hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
                  }`}
                  style={selected ? { boxShadow: "var(--shadow-xs)" } : undefined}
                >
                  <Icon
                    className={`h-4 w-4 shrink-0 ${
                      selected ? "text-[var(--accent)]" : "text-[var(--text-muted)]"
                    }`}
                  />
                  <div className="min-w-0">
                    <div className="text-xs font-medium">{item.label}</div>
                    <div className="truncate text-[10.5px] text-[var(--text-muted)]">
                      {item.description}
                    </div>
                  </div>
                </button>
              );
            })}
          </nav>

          <div className="mt-auto border-t border-[var(--border-subtle)] px-2 pt-3 text-[10.5px] text-[var(--text-muted)]">
            <div className="font-medium text-[var(--text-secondary)]">rpi Desktop</div>
            <div className="mt-0.5">UI prefs: desktop.json</div>
            <div>Host config: config.toml</div>
          </div>
        </aside>

        {/* Right Content Area */}
        <div className="flex min-w-0 flex-1 flex-col overflow-hidden bg-[var(--bg-canvas)]">
          <div className="flex h-12 shrink-0 items-center justify-end border-b border-[var(--border-subtle)] px-4">
            <button
              type="button"
              onClick={() => setOpen(false)}
              title="Close (ESC)"
              className="rounded-lg p-1.5 text-[var(--text-muted)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
            >
              <X className="h-4 w-4" />
            </button>
          </div>

          <div className="flex-1 overflow-y-auto p-6">
            {activeTab === "appearance" ? (
              <AppearanceTab />
            ) : activeTab === "general" ? (
              <GeneralTab />
            ) : activeTab === "models" ? (
              <ModelsTab onCloseModal={() => setOpen(false)} />
            ) : activeTab === "runtime" ? (
              <RuntimeTab onCloseModal={() => setOpen(false)} />
            ) : (
              <ConnectionsTab onCloseModal={() => setOpen(false)} />
            )}
          </div>
        </div>
      </div>
    </div>
  );
}
