import { Bell, Keyboard, Power, SendHorizontal, Sliders } from "lucide-react";
import type { SendShortcut } from "../../protocol/types";
import { useDesktopStore } from "../../store";

function ToggleSwitch({
  checked,
  onChange,
  label,
  description,
}: {
  checked: boolean;
  onChange: (next: boolean) => void;
  label: string;
  description: string;
}) {
  return (
    <div className="flex items-center justify-between gap-4 py-2.5">
      <div className="min-w-0">
        <div className="text-xs font-medium text-[var(--text-primary)]">{label}</div>
        <div className="mt-0.5 text-[11px] leading-relaxed text-[var(--text-muted)]">
          {description}
        </div>
      </div>
      <button
        type="button"
        role="switch"
        aria-checked={checked}
        onClick={() => onChange(!checked)}
        className="relative inline-flex h-5 w-9 shrink-0 cursor-pointer items-center rounded-full border transition-colors"
        style={{
          backgroundColor: checked ? "var(--accent)" : "var(--bg-surface-active)",
          borderColor: checked ? "var(--accent)" : "var(--border-default)",
        }}
      >
        <span
          className={`inline-block h-3.5 w-3.5 rounded-full bg-white shadow-xs transition-transform ${
            checked ? "translate-x-4" : "translate-x-0.5"
          }`}
        />
      </button>
    </div>
  );
}

const SHORTCUTS: Array<{ keys: string; description: string }> = [
  { keys: "⌘ K", description: "Open Command Palette & session switcher" },
  { keys: "⌘ ,", description: "Open Settings Center" },
  { keys: "⌘ B", description: "Toggle left Workspaces & Sessions sidebar" },
  { keys: "⌘ .", description: "Toggle right Inspector / Tree panel" },
  { keys: "⇧ Tab", description: "Cycle safe permission mode (Auto ↔ Read-only)" },
];

export function GeneralTab() {
  const prefs = useDesktopStore((s) => s.prefs);
  const updatePreferences = useDesktopStore((s) => s.updatePreferences);

  const sendShortcut: SendShortcut = prefs?.sendShortcut ?? "enter";
  const defaultExpandReasoning = prefs?.defaultExpandReasoning ?? false;
  const defaultExpandTools = prefs?.defaultExpandTools ?? false;
  const notifyOnApproval = prefs?.notifyOnApproval ?? true;
  const notifyOnRunComplete = prefs?.notifyOnRunComplete ?? true;
  const stopIdleDaemonOnExit = prefs?.stopIdleDaemonOnExit ?? false;

  return (
    <div className="space-y-6">
      <div>
        <h3 className="text-sm font-semibold text-[var(--text-primary)]">General &amp; Behavior</h3>
        <p className="mt-0.5 text-xs text-[var(--text-secondary)]">
          Customize composer shortcuts, timeline density, desktop notifications, and app lifecycle.
        </p>
      </div>

      {/* Composer Send Shortcut */}
      <section className="rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4">
        <div className="mb-3 flex items-center gap-2 text-xs font-semibold text-[var(--text-primary)]">
          <SendHorizontal className="h-3.5 w-3.5 text-[var(--accent)]" />
          <span>Composer Submit Shortcut</span>
        </div>
        <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
          <button
            type="button"
            onClick={() => void updatePreferences({ sendShortcut: "enter" })}
            className="rounded-xl border p-3 text-left transition"
            style={{
              borderColor: sendShortcut === "enter" ? "var(--accent)" : "var(--border-subtle)",
              backgroundColor:
                sendShortcut === "enter" ? "var(--accent-soft)" : "var(--bg-surface-subtle)",
            }}
          >
            <div className="text-xs font-semibold text-[var(--text-primary)]">Enter to send</div>
            <div className="mt-0.5 text-[11px] text-[var(--text-muted)]">
              Press <kbd className="font-mono">Enter</kbd> to send,{" "}
              <kbd className="font-mono">⇧Enter</kbd> for a newline.
            </div>
          </button>

          <button
            type="button"
            onClick={() => void updatePreferences({ sendShortcut: "mod_enter" })}
            className="rounded-xl border p-3 text-left transition"
            style={{
              borderColor: sendShortcut === "mod_enter" ? "var(--accent)" : "var(--border-subtle)",
              backgroundColor:
                sendShortcut === "mod_enter" ? "var(--accent-soft)" : "var(--bg-surface-subtle)",
            }}
          >
            <div className="text-xs font-semibold text-[var(--text-primary)]">
              ⌘ / Ctrl + Enter to send
            </div>
            <div className="mt-0.5 text-[11px] text-[var(--text-muted)]">
              Press <kbd className="font-mono">Enter</kbd> for multi-line prompts without sending.
            </div>
          </button>
        </div>
      </section>

      {/* Timeline Defaults */}
      <section className="rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] px-4 py-2">
        <div className="flex items-center gap-2 border-b border-[var(--border-subtle)] py-2.5 text-xs font-semibold text-[var(--text-primary)]">
          <Sliders className="h-3.5 w-3.5 text-[var(--accent)]" />
          <span>Timeline Defaults</span>
        </div>
        <div className="divide-y divide-[var(--border-subtle)]">
          <ToggleSwitch
            checked={defaultExpandReasoning}
            onChange={(next) => void updatePreferences({ defaultExpandReasoning: next })}
            label="Expand reasoning blocks by default"
            description="Show model thinking steps expanded automatically for newly rendered items."
          />
          <ToggleSwitch
            checked={defaultExpandTools}
            onChange={(next) => void updatePreferences({ defaultExpandTools: next })}
            label="Expand tool call cards by default"
            description="Show arguments, diffs, and outputs expanded instead of compact single-line summaries."
          />
        </div>
      </section>

      {/* Notifications & Lifecycle */}
      <section className="rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] px-4 py-2">
        <div className="flex items-center gap-2 border-b border-[var(--border-subtle)] py-2.5 text-xs font-semibold text-[var(--text-primary)]">
          <Bell className="h-3.5 w-3.5 text-[var(--accent)]" />
          <span>Notifications &amp; Lifecycle</span>
        </div>
        <div className="divide-y divide-[var(--border-subtle)]">
          <ToggleSwitch
            checked={notifyOnApproval}
            onChange={(next) => void updatePreferences({ notifyOnApproval: next })}
            label="Approval required alerts"
            description="Send an OS notification when a background session pauses for tool approval."
          />
          <ToggleSwitch
            checked={notifyOnRunComplete}
            onChange={(next) => void updatePreferences({ notifyOnRunComplete: next })}
            label="Run completion alerts"
            description="Send an OS notification when a background session finishes executing."
          />
          <div className="flex items-center gap-2 pt-2 text-[11px] font-medium text-[var(--text-muted)]">
            <Power className="h-3 w-3" />
            <span>Daemon Shutdown</span>
          </div>
          <ToggleSwitch
            checked={stopIdleDaemonOnExit}
            onChange={(next) => void updatePreferences({ stopIdleDaemonOnExit: next })}
            label="Stop idle local daemon when quitting rpi Desktop"
            description="Closing the window hides to tray. When fully quitting, stop the shared local daemon only if zero runs are active."
          />
        </div>
      </section>

      {/* Keyboard Shortcuts Reference */}
      <section className="rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4">
        <div className="mb-2.5 flex items-center gap-2 text-xs font-semibold text-[var(--text-primary)]">
          <Keyboard className="h-3.5 w-3.5 text-[var(--accent)]" />
          <span>Keyboard Shortcuts</span>
        </div>
        <div className="divide-y divide-[var(--border-subtle)] text-xs">
          {SHORTCUTS.map((item) => (
            <div key={item.keys} className="flex items-center justify-between py-2">
              <span className="text-[var(--text-secondary)]">{item.description}</span>
              <kbd className="rounded-md border border-[var(--border-default)] bg-[var(--bg-surface-subtle)] px-2 py-0.5 font-mono text-[11px] text-[var(--text-primary)]">
                {item.keys}
              </kbd>
            </div>
          ))}
        </div>
      </section>
    </div>
  );
}
