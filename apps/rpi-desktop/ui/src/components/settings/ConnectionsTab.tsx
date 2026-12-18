import { CheckCircle2, FileText, KeyRound, Plus, RefreshCw, Trash2 } from "lucide-react";
import { useEffect, useState } from "react";
import type { ProfileKind } from "../../protocol/types";
import { useDesktopStore } from "../../store";

export function ConnectionsTab({ onCloseModal }: { onCloseModal: () => void }) {
  const connection = useDesktopStore((s) => s.connection);
  const profiles = useDesktopStore((s) => s.profiles);
  const daemonStatus = useDesktopStore((s) => s.daemonStatus);
  const transport = useDesktopStore((s) => s.transport);

  const connectProfile = useDesktopStore((s) => s.connectProfile);
  const refreshDaemonStatus = useDesktopStore((s) => s.refreshDaemonStatus);
  const restartLocalDaemon = useDesktopStore((s) => s.restartLocalDaemon);
  const upsertProfile = useDesktopStore((s) => s.upsertProfile);
  const deleteProfile = useDesktopStore((s) => s.deleteProfile);

  const [showLogs, setShowLogs] = useState(false);
  const [logsText, setLogsText] = useState("");
  const [adding, setAdding] = useState(false);
  const [newName, setNewName] = useState("");
  const [newKind, setNewKind] = useState<ProfileKind>("http");
  const [newEndpoint, setNewEndpoint] = useState("https://");
  const [newToken, setNewToken] = useState("");

  useEffect(() => {
    void refreshDaemonStatus();
  }, [refreshDaemonStatus]);

  const loadLogs = async () => {
    setShowLogs(true);
    try {
      const content = await transport.readDaemonLogs(150);
      setLogsText(content || "(daemon.log is empty)");
    } catch {
      setLogsText("Unable to read daemon log.");
    }
  };

  const handleAddProfile = async () => {
    const slug =
      newName
        .trim()
        .toLowerCase()
        .replace(/[^a-z0-9]+/g, "-")
        .replace(/^-|-$/g, "") || `profile-${Date.now()}`;
    try {
      await upsertProfile({
        id: slug,
        name: newName.trim(),
        kind: newKind,
        endpoint: newEndpoint.trim(),
        token: newToken.trim() ? newToken.trim() : null,
      });
      setAdding(false);
      setNewName("");
      setNewEndpoint("https://");
      setNewToken("");
    } catch {
      // Error surfaced via toast.
    }
  };

  const inputClass =
    "w-full rounded-lg border border-[var(--border-default)] bg-[var(--bg-input)] px-2.5 py-1.5 text-xs text-[var(--text-primary)] placeholder-[var(--text-muted)] focus:border-[var(--accent)] focus:outline-none";

  return (
    <div className="space-y-5 text-xs">
      <div>
        <h3 className="text-sm font-semibold text-[var(--text-primary)]">
          Daemon &amp; Connections
        </h3>
        <p className="mt-0.5 text-xs text-[var(--text-secondary)]">
          Inspect the shared local <code className="font-mono text-[11px]">rpi serve</code> daemon
          or connect to remote control-plane endpoints.
        </p>
      </div>

      {/* Local Daemon Panel */}
      <section className="rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div>
            <div className="flex items-center gap-2 text-xs font-semibold text-[var(--text-primary)]">
              <span
                className="h-2 w-2 rounded-full"
                style={{
                  backgroundColor: daemonStatus?.running
                    ? "var(--success-solid)"
                    : "var(--text-muted)",
                }}
              />
              <span>Local Shared Daemon</span>
              {daemonStatus?.version ? (
                <span className="rounded-md bg-[var(--bg-surface-subtle)] px-1.5 py-0.5 font-mono text-[10.5px] font-normal text-[var(--text-secondary)]">
                  v{daemonStatus.version} · {daemonStatus.protocolVersion}
                </span>
              ) : null}
            </div>
            <div className="mt-1 font-mono text-[11px] text-[var(--text-muted)]">
              {daemonStatus?.socket
                ? `unix://${daemonStatus.socket}`
                : "unix://$RPI_HOME/run/rpi.sock"}
            </div>
          </div>
          <div className="flex items-center gap-1.5">
            <button
              type="button"
              onClick={() => void loadLogs()}
              className="inline-flex items-center gap-1 rounded-lg border border-[var(--border-default)] bg-[var(--bg-surface-subtle)] px-2.5 py-1.5 font-medium text-[var(--text-primary)] transition hover:bg-[var(--bg-surface-hover)]"
            >
              <FileText className="h-3.5 w-3.5 text-[var(--text-muted)]" />
              Logs
            </button>
            <button
              type="button"
              onClick={() => void restartLocalDaemon(false)}
              className="inline-flex items-center gap-1 rounded-lg border border-[var(--border-default)] bg-[var(--bg-surface-subtle)] px-2.5 py-1.5 font-medium text-[var(--text-primary)] transition hover:bg-[var(--bg-surface-hover)]"
            >
              <RefreshCw className="h-3.5 w-3.5 text-[var(--text-muted)]" />
              Restart
            </button>
          </div>
        </div>

        {daemonStatus ? (
          <div className="mt-3.5 grid grid-cols-3 gap-2 font-mono text-[11px]">
            <div className="rounded-xl bg-[var(--bg-surface-subtle)] p-2.5">
              <div className="text-[10px] text-[var(--text-muted)]">PID</div>
              <div className="mt-0.5 text-[var(--text-primary)]">{daemonStatus.pid ?? "—"}</div>
            </div>
            <div className="rounded-xl bg-[var(--bg-surface-subtle)] p-2.5">
              <div className="text-[10px] text-[var(--text-muted)]">Loaded Sessions</div>
              <div className="mt-0.5 text-[var(--text-primary)]">{daemonStatus.loadedSessions}</div>
            </div>
            <div className="rounded-xl bg-[var(--bg-surface-subtle)] p-2.5">
              <div className="text-[10px] text-[var(--text-muted)]">Active Runs</div>
              <div className="mt-0.5 text-[var(--text-primary)]">{daemonStatus.activeRuns}</div>
            </div>
          </div>
        ) : null}

        {showLogs ? (
          <div className="mt-3.5">
            <div className="mb-1 flex items-center justify-between text-[11px] text-[var(--text-muted)]">
              <span className="font-mono">$RPI_HOME/run/daemon.log</span>
              <button
                type="button"
                onClick={() => setShowLogs(false)}
                className="text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
              >
                Hide
              </button>
            </div>
            <pre className="max-h-48 overflow-auto rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-code)] p-3 font-mono text-[11px] whitespace-pre-wrap text-[var(--text-secondary)]">
              {logsText}
            </pre>
          </div>
        ) : null}
      </section>

      {/* Connection Profiles */}
      <section className="space-y-3">
        <div className="flex items-center justify-between">
          <h4 className="text-xs font-semibold text-[var(--text-primary)]">Connection Profiles</h4>
          <button
            type="button"
            onClick={() => setAdding((v) => !v)}
            className="inline-flex items-center gap-1 rounded-lg border border-[var(--border-default)] bg-[var(--bg-surface)] px-2.5 py-1 font-medium text-[var(--text-primary)] transition hover:bg-[var(--bg-surface-hover)]"
          >
            <Plus className="h-3.5 w-3.5 text-[var(--accent)]" />
            Add Profile
          </button>
        </div>

        <div className="space-y-2">
          {profiles.map((profile) => {
            const isActive = connection?.profileId === profile.id;
            return (
              <div
                key={profile.id}
                className="flex items-center justify-between gap-3 rounded-2xl border px-4 py-3 transition"
                style={{
                  borderColor: isActive ? "var(--accent-border)" : "var(--border-subtle)",
                  backgroundColor: isActive ? "var(--accent-soft)" : "var(--bg-surface)",
                }}
              >
                <div className="min-w-0 flex-1">
                  <div className="flex items-center gap-2">
                    <span className="font-semibold text-[var(--text-primary)]">{profile.name}</span>
                    <span className="rounded-md bg-[var(--bg-surface-subtle)] px-1.5 py-0.5 font-mono text-[10px] text-[var(--text-secondary)]">
                      {profile.kind}
                    </span>
                    {profile.hasToken ? (
                      <span
                        className="inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 text-[10px] font-medium"
                        style={{
                          backgroundColor: "var(--success-bg)",
                          color: "var(--success-text)",
                        }}
                      >
                        <KeyRound className="h-2.5 w-2.5" />
                        Keychain
                      </span>
                    ) : null}
                  </div>
                  <div className="mt-0.5 truncate font-mono text-[11px] text-[var(--text-muted)]">
                    {profile.endpoint}
                  </div>
                </div>

                <div className="flex items-center gap-1.5">
                  {isActive ? (
                    <span
                      className="inline-flex items-center gap-1 text-xs font-medium"
                      style={{ color: "var(--success-text)" }}
                    >
                      <CheckCircle2 className="h-3.5 w-3.5" />
                      Active
                    </span>
                  ) : (
                    <button
                      type="button"
                      onClick={() => {
                        onCloseModal();
                        void connectProfile(profile.id);
                      }}
                      className="rounded-lg bg-[var(--btn-primary-bg)] px-3 py-1 font-semibold text-[var(--btn-primary-text)] transition hover:bg-[var(--btn-primary-hover)]"
                    >
                      Connect
                    </button>
                  )}
                  {profile.id !== "local" ? (
                    <button
                      type="button"
                      onClick={() => void deleteProfile(profile.id)}
                      className="rounded-lg p-1.5 text-[var(--text-muted)] transition hover:bg-[var(--danger-bg)] hover:text-[var(--danger-text)]"
                    >
                      <Trash2 className="h-3.5 w-3.5" />
                    </button>
                  ) : null}
                </div>
              </div>
            );
          })}
        </div>

        {adding ? (
          <div className="space-y-3 rounded-2xl border border-[var(--border-default)] bg-[var(--bg-surface)] p-4">
            <div className="grid grid-cols-2 gap-2.5">
              <div>
                <label className="mb-1 block text-[11px] font-medium text-[var(--text-secondary)]">
                  Profile Name
                </label>
                <input
                  value={newName}
                  onChange={(e) => setNewName(e.target.value)}
                  placeholder="Devbox / Staging"
                  className={inputClass}
                />
              </div>
              <div>
                <label className="mb-1 block text-[11px] font-medium text-[var(--text-secondary)]">
                  Transport
                </label>
                <select
                  value={newKind}
                  onChange={(e) => {
                    const k = e.target.value as ProfileKind;
                    setNewKind(k);
                    setNewEndpoint(k === "unix" ? "unix:///tmp/rpi.sock" : "https://");
                  }}
                  className={inputClass}
                >
                  <option value="http">Remote HTTP / HTTPS</option>
                  <option value="unix">Custom Unix Socket</option>
                </select>
              </div>
            </div>
            <div>
              <label className="mb-1 block text-[11px] font-medium text-[var(--text-secondary)]">
                Endpoint URI
              </label>
              <input
                value={newEndpoint}
                onChange={(e) => setNewEndpoint(e.target.value)}
                placeholder="https://host:4096 or unix:///path/to/rpi.sock"
                className={`${inputClass} font-mono`}
              />
            </div>
            <div>
              <label className="mb-1 block text-[11px] font-medium text-[var(--text-secondary)]">
                Bearer Token (stored securely in OS Keychain)
              </label>
              <input
                type="password"
                value={newToken}
                onChange={(e) => setNewToken(e.target.value)}
                placeholder="Optional for loopback/unix; required for remote servers"
                className={`${inputClass} font-mono`}
              />
            </div>
            <div className="flex justify-end gap-2">
              <button
                type="button"
                onClick={() => setAdding(false)}
                className="rounded-lg border border-[var(--border-default)] px-3 py-1.5 text-[var(--text-secondary)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
              >
                Cancel
              </button>
              <button
                type="button"
                disabled={!newName.trim() || !newEndpoint.trim()}
                onClick={() => void handleAddProfile()}
                className="rounded-lg bg-[var(--accent)] px-3 py-1.5 font-medium text-[var(--accent-fg)] transition hover:bg-[var(--accent-hover)] disabled:opacity-45"
              >
                Save Profile
              </button>
            </div>
          </div>
        ) : null}
      </section>
    </div>
  );
}
