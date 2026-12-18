import { RefreshCw, RotateCcw, Save, Shield, ShieldAlert, ShieldCheck } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import type { HostSettingsView } from "../../protocol/types";
import { parseIpcError } from "../../protocol/types";
import { useDesktopStore } from "../../store";

type PermMode = "read_only" | "auto" | "full_access";
type SandboxMode = "read-only" | "workspace-write" | "unrestricted";

const PERMISSION_OPTIONS: Array<{
  id: PermMode;
  label: string;
  desc: string;
  icon: typeof Shield;
  caution?: boolean;
}> = [
  {
    id: "read_only",
    label: "Read-only",
    desc: "Allows safe reads & searches; blocks or prompts before any write or shell mutation.",
    icon: Shield,
  },
  {
    id: "auto",
    label: "Auto (Recommended)",
    desc: "Workspace edits & safe tools run smoothly inside the OS sandbox; risky actions ask first.",
    icon: ShieldCheck,
  },
  {
    id: "full_access",
    label: "Full Access",
    desc: "Bypasses routine approval prompts (explicit Deny rules still cannot be bypassed).",
    icon: ShieldAlert,
    caution: true,
  },
];

const SANDBOX_OPTIONS: Array<{ id: SandboxMode; label: string; desc: string }> = [
  {
    id: "read-only",
    label: "Read-only",
    desc: "OS sandbox blocks all filesystem writes",
  },
  {
    id: "workspace-write",
    label: "Workspace Write",
    desc: "Writes restricted to active workspace directory",
  },
  {
    id: "unrestricted",
    label: "Unrestricted",
    desc: "Disables OS filesystem sandbox",
  },
];

export function RuntimeTab({ onCloseModal }: { onCloseModal: () => void }) {
  const transport = useDesktopStore((s) => s.transport);
  const connection = useDesktopStore((s) => s.connection);
  const restartLocalDaemon = useDesktopStore((s) => s.restartLocalDaemon);
  const showToast = useDesktopStore((s) => s.showToast);

  const [snapshot, setSnapshot] = useState<HostSettingsView | null>(null);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [savedNeedsRestart, setSavedNeedsRestart] = useState(false);

  const [permissionMode, setPermissionMode] = useState<PermMode>("auto");
  const [sandboxMode, setSandboxMode] = useState<SandboxMode>("workspace-write");
  const [maxSteps, setMaxSteps] = useState("");
  const [idleUnload, setIdleUnload] = useState("600");

  const hydrate = (view: HostSettingsView) => {
    setSnapshot(view);
    setPermissionMode(view.permissionMode);
    setSandboxMode(view.sandboxMode);
    setMaxSteps(view.maxSteps ? String(view.maxSteps) : "");
    setIdleUnload(view.idleUnloadSeconds ? String(view.idleUnloadSeconds) : "");
  };

  useEffect(() => {
    setLoading(true);
    void transport
      .getHostSettings()
      .then(hydrate)
      .catch((err) => showToast("error", parseIpcError(err).message))
      .finally(() => setLoading(false));
  }, [transport, showToast]);

  const isDirty = useMemo(() => {
    if (!snapshot) return false;
    return (
      permissionMode !== snapshot.permissionMode ||
      sandboxMode !== snapshot.sandboxMode ||
      (maxSteps.trim() ? Number(maxSteps) : null) !== (snapshot.maxSteps ?? null) ||
      (idleUnload.trim() ? Number(idleUnload) : null) !== (snapshot.idleUnloadSeconds ?? null)
    );
  }, [snapshot, permissionMode, sandboxMode, maxSteps, idleUnload]);

  const persist = async (andRestart: boolean) => {
    if (!snapshot) return;
    setSaving(true);
    try {
      const updated = await transport.updateHostSettings({
        model: snapshot.model ?? null,
        reasoning: snapshot.reasoning ?? null,
        permissionMode,
        sandboxMode,
        idleUnloadSeconds: idleUnload.trim() ? Number(idleUnload) : null,
        maxSteps: maxSteps.trim() ? Number(maxSteps) : null,
        providers: snapshot.providers.map((p) => ({
          name: p.name,
          api: p.api,
          baseUrl: p.baseUrl,
          models: p.models,
          maxTokens: p.maxTokens ?? null,
          contextWindow: p.contextWindow ?? null,
          imageInput: p.imageInput,
          apiKeyOverride: null,
        })),
      });
      hydrate(updated);
      if (andRestart) {
        setSavedNeedsRestart(false);
        onCloseModal();
        await restartLocalDaemon(false);
      } else {
        setSavedNeedsRestart(true);
        showToast("info", "Saved runtime defaults to $RPI_HOME/config.toml");
      }
    } catch (err) {
      showToast("error", parseIpcError(err).message);
    } finally {
      setSaving(false);
    }
  };

  const isLocalDaemon = !connection || connection.kind === "local_daemon";

  if (loading) {
    return (
      <div className="py-16 text-center text-xs text-[var(--text-muted)]">
        Loading runtime defaults...
      </div>
    );
  }

  const inputClass =
    "w-full rounded-xl border border-[var(--border-default)] bg-[var(--bg-input)] px-3 py-2 font-mono text-xs text-[var(--text-primary)] placeholder-[var(--text-muted)] focus:border-[var(--accent)] focus:outline-none";

  return (
    <div className="space-y-6 text-xs">
      <div className="flex flex-wrap items-start justify-between gap-2">
        <div>
          <h3 className="text-sm font-semibold text-[var(--text-primary)]">
            Runtime &amp; Safety
          </h3>
          <p className="mt-0.5 text-xs text-[var(--text-secondary)]">
            Host-wide permission defaults, OS sandbox policy, and daemon execution limits.
          </p>
        </div>
        {snapshot?.configPath ? (
          <span className="rounded-lg bg-[var(--bg-surface-subtle)] px-2 py-1 font-mono text-[10.5px] text-[var(--text-muted)]">
            {snapshot.configPath}
          </span>
        ) : null}
      </div>

      {savedNeedsRestart && !isDirty ? (
        <div
          className="flex flex-wrap items-center justify-between gap-2 rounded-2xl border px-4 py-2.5 text-xs"
          style={{
            borderColor: "var(--accent-border)",
            backgroundColor: "var(--accent-soft)",
            color: "var(--accent-text)",
          }}
        >
          <span>Runtime defaults saved. Reload the local daemon to apply immediately.</span>
          {isLocalDaemon ? (
            <button
              type="button"
              onClick={() => {
                setSavedNeedsRestart(false);
                onCloseModal();
                void restartLocalDaemon(false);
              }}
              className="inline-flex items-center gap-1.5 rounded-lg bg-[var(--accent)] px-3 py-1 font-medium text-[var(--accent-fg)] transition hover:bg-[var(--accent-hover)]"
            >
              <RefreshCw className="h-3.5 w-3.5" />
              Reload Daemon
            </button>
          ) : null}
        </div>
      ) : null}

      {/* Default Permission Mode */}
      <section className="space-y-2.5">
        <div className="text-xs font-semibold text-[var(--text-primary)]">
          Default Permission Mode
        </div>
        <div className="grid grid-cols-1 gap-2.5">
          {PERMISSION_OPTIONS.map((opt) => {
            const Icon = opt.icon;
            const active = permissionMode === opt.id;
            return (
              <button
                key={opt.id}
                type="button"
                onClick={() => setPermissionMode(opt.id)}
                className="flex items-start gap-3 rounded-2xl border p-3.5 text-left transition"
                style={{
                  borderColor: active
                    ? opt.caution
                      ? "var(--warning-border)"
                      : "var(--accent)"
                    : "var(--border-subtle)",
                  backgroundColor: active
                    ? opt.caution
                      ? "var(--warning-bg)"
                      : "var(--accent-soft)"
                    : "var(--bg-surface)",
                }}
              >
                <Icon
                  className="mt-0.5 h-4 w-4 shrink-0"
                  style={{
                    color: active
                      ? opt.caution
                        ? "var(--warning-text)"
                        : "var(--accent)"
                      : "var(--text-muted)",
                  }}
                />
                <div className="min-w-0">
                  <div className="text-xs font-semibold text-[var(--text-primary)]">
                    {opt.label}
                  </div>
                  <div className="mt-0.5 text-[11px] leading-relaxed text-[var(--text-secondary)]">
                    {opt.desc}
                  </div>
                </div>
              </button>
            );
          })}
        </div>
      </section>

      {/* OS Sandbox Mode */}
      <section className="space-y-2.5">
        <div className="text-xs font-semibold text-[var(--text-primary)]">OS Sandbox Mode</div>
        <div className="grid grid-cols-3 gap-2">
          {SANDBOX_OPTIONS.map((opt) => {
            const active = sandboxMode === opt.id;
            const isDanger = opt.id === "unrestricted";
            return (
              <button
                key={opt.id}
                type="button"
                onClick={() => setSandboxMode(opt.id)}
                className="rounded-2xl border p-3 text-left transition"
                style={{
                  borderColor: active
                    ? isDanger
                      ? "var(--warning-border)"
                      : "var(--accent)"
                    : "var(--border-subtle)",
                  backgroundColor: active
                    ? isDanger
                      ? "var(--warning-bg)"
                      : "var(--accent-soft)"
                    : "var(--bg-surface)",
                }}
              >
                <div className="text-xs font-semibold text-[var(--text-primary)]">{opt.label}</div>
                <div className="mt-1 text-[10.5px] leading-snug text-[var(--text-muted)]">
                  {opt.desc}
                </div>
              </button>
            );
          })}
        </div>
      </section>

      {/* Execution Limits */}
      <section className="grid grid-cols-1 gap-4 rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4 sm:grid-cols-2">
        <div>
          <label className="mb-1 block text-xs font-medium text-[var(--text-primary)]">
            Default Max Steps / Run
          </label>
          <p className="mb-2 text-[11px] text-[var(--text-muted)]">
            Maximum model + tool loop iterations per user turn.
          </p>
          <input
            type="number"
            min={1}
            value={maxSteps}
            onChange={(e) => setMaxSteps(e.target.value)}
            placeholder="32"
            className={inputClass}
          />
        </div>
        <div>
          <label className="mb-1 block text-xs font-medium text-[var(--text-primary)]">
            Daemon Idle Unload (seconds)
          </label>
          <p className="mb-2 text-[11px] text-[var(--text-muted)]">
            Unload inactive sessions from daemon memory after idle timeout.
          </p>
          <input
            type="number"
            min={1}
            value={idleUnload}
            onChange={(e) => setIdleUnload(e.target.value)}
            placeholder="600"
            className={inputClass}
          />
        </div>
      </section>

      {/* Sticky Save / Apply Bar */}
      {isDirty ? (
        <div
          className="sticky bottom-0 flex flex-wrap items-center justify-between gap-2 rounded-2xl border border-[var(--border-default)] bg-[var(--bg-surface)]/95 px-4 py-3 backdrop-blur-md"
          style={{ boxShadow: "var(--shadow-card)" }}
        >
          <div className="flex items-center gap-2 text-xs text-[var(--text-secondary)]">
            <span
              className="h-2 w-2 rounded-full"
              style={{ backgroundColor: "var(--warning-solid)" }}
            />
            <span>Unsaved changes</span>
          </div>
          <div className="flex items-center gap-2">
            <button
              type="button"
              disabled={saving}
              onClick={() => snapshot && hydrate(snapshot)}
              className="inline-flex items-center gap-1 rounded-xl border border-[var(--border-default)] px-3 py-1.5 text-xs font-medium text-[var(--text-secondary)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
            >
              <RotateCcw className="h-3.5 w-3.5" />
              Discard
            </button>
            <button
              type="button"
              disabled={saving}
              onClick={() => void persist(false)}
              className="inline-flex items-center gap-1.5 rounded-xl border border-[var(--border-default)] bg-[var(--bg-surface-subtle)] px-3 py-1.5 text-xs font-medium text-[var(--text-primary)] transition hover:bg-[var(--bg-surface-hover)] disabled:opacity-45"
            >
              <Save className="h-3.5 w-3.5" />
              Save
            </button>
            {isLocalDaemon ? (
              <button
                type="button"
                disabled={saving}
                onClick={() => void persist(true)}
                className="inline-flex items-center gap-1.5 rounded-xl bg-[var(--btn-primary-bg)] px-3.5 py-1.5 text-xs font-semibold text-[var(--btn-primary-text)] transition hover:bg-[var(--btn-primary-hover)] disabled:opacity-45"
              >
                <RefreshCw className="h-3.5 w-3.5" />
                {saving ? "Applying..." : "Save & Reload Daemon"}
              </button>
            ) : null}
          </div>
        </div>
      ) : null}
    </div>
  );
}
