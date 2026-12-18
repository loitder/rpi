import {
  CheckCircle2,
  FileText,
  KeyRound,
  Plus,
  RefreshCw,
  Server,
  Trash2,
  X,
} from "lucide-react";
import { useEffect, useState } from "react";
import type { ProfileKind } from "../protocol/types";
import { useDesktopStore } from "../store";

export function ConnectionModal() {
  const open = useDesktopStore((s) => s.connectionModalOpen);
  const setOpen = useDesktopStore((s) => s.setConnectionModalOpen);
  const connection = useDesktopStore((s) => s.connection);
  const profiles = useDesktopStore((s) => s.profiles);
  const daemonStatus = useDesktopStore((s) => s.daemonStatus);
  const prefs = useDesktopStore((s) => s.prefs);
  const transport = useDesktopStore((s) => s.transport);

  const connectProfile = useDesktopStore((s) => s.connectProfile);
  const refreshDaemonStatus = useDesktopStore((s) => s.refreshDaemonStatus);
  const restartLocalDaemon = useDesktopStore((s) => s.restartLocalDaemon);
  const upsertProfile = useDesktopStore((s) => s.upsertProfile);
  const deleteProfile = useDesktopStore((s) => s.deleteProfile);
  const updatePreferences = useDesktopStore((s) => s.updatePreferences);

  const [showLogs, setShowLogs] = useState(false);
  const [logsText, setLogsText] = useState("");
  const [adding, setAdding] = useState(false);
  const [newName, setNewName] = useState("");
  const [newKind, setNewKind] = useState<ProfileKind>("http");
  const [newEndpoint, setNewEndpoint] = useState("https://");
  const [newToken, setNewToken] = useState("");

  useEffect(() => {
    if (open) {
      void refreshDaemonStatus();
    }
  }, [open, refreshDaemonStatus]);

  if (!open) return null;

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

  return (
    <div
      onClick={() => setOpen(false)}
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 p-4 backdrop-blur-xs"
    >
      <div
        onClick={(e) => e.stopPropagation()}
        className="flex max-h-[85vh] w-full max-w-2xl flex-col overflow-hidden rounded-2xl border border-zinc-800 bg-zinc-950 shadow-2xl"
      >
        <div className="flex items-center justify-between border-b border-zinc-800 px-5 py-3.5">
          <div className="flex items-center gap-2 text-sm font-semibold text-zinc-100">
            <Server className="h-4 w-4 text-sky-400" />
            <span>Daemon &amp; Connection Profiles</span>
          </div>
          <button
            type="button"
            onClick={() => setOpen(false)}
            className="rounded-lg p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        <div className="flex-1 space-y-5 overflow-y-auto p-5 text-xs">
          {/* Local Daemon Panel */}
          <section className="rounded-xl border border-zinc-800 bg-zinc-900/50 p-4">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div>
                <div className="flex items-center gap-2 text-sm font-medium text-zinc-100">
                  <span
                    className={`h-2 w-2 rounded-full ${
                      daemonStatus?.running ? "bg-emerald-400" : "bg-zinc-600"
                    }`}
                  />
                  <span>Local Shared Daemon</span>
                  {daemonStatus?.version ? (
                    <span className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[10.5px] text-zinc-400">
                      v{daemonStatus.version} · {daemonStatus.protocolVersion}
                    </span>
                  ) : null}
                </div>
                <div className="mt-1 font-mono text-[11px] text-zinc-500">
                  {daemonStatus?.socket ? `unix://${daemonStatus.socket}` : "unix://$RPI_HOME/run/rpi.sock"}
                </div>
              </div>
              <div className="flex items-center gap-1.5">
                <button
                  type="button"
                  onClick={() => void loadLogs()}
                  className="inline-flex items-center gap-1 rounded-lg border border-zinc-700 bg-zinc-800 px-2.5 py-1.5 text-zinc-200 hover:bg-zinc-700"
                >
                  <FileText className="h-3.5 w-3.5" />
                  Logs
                </button>
                <button
                  type="button"
                  onClick={() => void restartLocalDaemon(false)}
                  className="inline-flex items-center gap-1 rounded-lg border border-zinc-700 bg-zinc-800 px-2.5 py-1.5 text-zinc-200 hover:bg-zinc-700"
                >
                  <RefreshCw className="h-3.5 w-3.5" />
                  Restart
                </button>
              </div>
            </div>

            {daemonStatus ? (
              <div className="mt-3 grid grid-cols-3 gap-2 font-mono text-[11px]">
                <div className="rounded-lg bg-zinc-950/80 p-2">
                  <div className="text-[10px] text-zinc-500">PID</div>
                  <div className="text-zinc-200">{daemonStatus.pid ?? "—"}</div>
                </div>
                <div className="rounded-lg bg-zinc-950/80 p-2">
                  <div className="text-[10px] text-zinc-500">Loaded Sessions</div>
                  <div className="text-zinc-200">{daemonStatus.loadedSessions}</div>
                </div>
                <div className="rounded-lg bg-zinc-950/80 p-2">
                  <div className="text-[10px] text-zinc-500">Active Runs</div>
                  <div className="text-zinc-200">{daemonStatus.activeRuns}</div>
                </div>
              </div>
            ) : null}

            <label className="mt-3 flex cursor-pointer items-center gap-2 text-[11.5px] text-zinc-400">
              <input
                type="checkbox"
                checked={prefs?.stopIdleDaemonOnExit ?? false}
                onChange={(e) =>
                  void updatePreferences({ stopIdleDaemonOnExit: e.target.checked })
                }
                className="rounded border-zinc-700 bg-zinc-950"
              />
              <span>Stop idle local daemon when quitting rpi Desktop (active runs are never killed)</span>
            </label>

            {showLogs ? (
              <div className="mt-3">
                <div className="mb-1 flex items-center justify-between text-[11px] text-zinc-400">
                  <span>$RPI_HOME/run/daemon.log</span>
                  <button
                    type="button"
                    onClick={() => setShowLogs(false)}
                    className="text-zinc-500 hover:text-zinc-200"
                  >
                    Hide
                  </button>
                </div>
                <pre className="max-h-44 overflow-auto rounded-lg border border-zinc-800 bg-zinc-950 p-2.5 font-mono text-[11px] whitespace-pre-wrap text-zinc-300">
                  {logsText}
                </pre>
              </div>
            ) : null}
          </section>

          {/* Profiles List */}
          <section>
            <div className="mb-2.5 flex items-center justify-between">
              <h4 className="text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
                Connection Profiles
              </h4>
              <button
                type="button"
                onClick={() => setAdding((v) => !v)}
                className="inline-flex items-center gap-1 rounded-lg border border-zinc-700 bg-zinc-900 px-2.5 py-1 text-zinc-200 hover:bg-zinc-800"
              >
                <Plus className="h-3.5 w-3.5 text-sky-400" />
                Add Profile
              </button>
            </div>

            <div className="space-y-2">
              {profiles.map((profile) => {
                const isActive = connection?.profileId === profile.id;
                return (
                  <div
                    key={profile.id}
                    className={`flex items-center justify-between gap-3 rounded-xl border px-3.5 py-2.5 ${
                      isActive
                        ? "border-sky-500/50 bg-sky-950/20"
                        : "border-zinc-800 bg-zinc-900/40"
                    }`}
                  >
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center gap-2">
                        <span className="font-medium text-zinc-100">{profile.name}</span>
                        <span className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400">
                          {profile.kind}
                        </span>
                        {profile.hasToken ? (
                          <span className="inline-flex items-center gap-1 rounded bg-emerald-500/15 px-1.5 py-0.5 text-[10px] text-emerald-300">
                            <KeyRound className="h-2.5 w-2.5" />
                            Keychain
                          </span>
                        ) : null}
                      </div>
                      <div className="mt-0.5 truncate font-mono text-[11px] text-zinc-500">
                        {profile.endpoint}
                      </div>
                    </div>

                    <div className="flex items-center gap-1.5">
                      {isActive ? (
                        <span className="inline-flex items-center gap-1 text-xs font-medium text-emerald-400">
                          <CheckCircle2 className="h-3.5 w-3.5" />
                          Active
                        </span>
                      ) : (
                        <button
                          type="button"
                          onClick={() => {
                            setOpen(false);
                            void connectProfile(profile.id);
                          }}
                          className="rounded-lg bg-zinc-100 px-3 py-1 font-semibold text-zinc-950 hover:bg-white"
                        >
                          Connect
                        </button>
                      )}
                      {profile.id !== "local" ? (
                        <button
                          type="button"
                          onClick={() => void deleteProfile(profile.id)}
                          className="rounded-lg p-1.5 text-zinc-500 hover:bg-zinc-800 hover:text-rose-400"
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
              <div className="mt-3 space-y-3 rounded-xl border border-zinc-800 bg-zinc-900/70 p-3.5">
                <div className="grid grid-cols-2 gap-2.5">
                  <div>
                    <label className="mb-1 block text-[11px] text-zinc-400">Profile Name</label>
                    <input
                      value={newName}
                      onChange={(e) => setNewName(e.target.value)}
                      placeholder="Devbox / Staging"
                      className="w-full rounded-lg border border-zinc-700 bg-zinc-950 px-2.5 py-1.5 text-zinc-100 focus:border-sky-500 focus:outline-none"
                    />
                  </div>
                  <div>
                    <label className="mb-1 block text-[11px] text-zinc-400">Transport</label>
                    <select
                      value={newKind}
                      onChange={(e) => {
                        const k = e.target.value as ProfileKind;
                        setNewKind(k);
                        setNewEndpoint(k === "unix" ? "unix:///tmp/rpi.sock" : "https://");
                      }}
                      className="w-full rounded-lg border border-zinc-700 bg-zinc-950 px-2.5 py-1.5 text-zinc-100 focus:border-sky-500 focus:outline-none"
                    >
                      <option value="http">Remote HTTP / HTTPS</option>
                      <option value="unix">Custom Unix Socket</option>
                    </select>
                  </div>
                </div>
                <div>
                  <label className="mb-1 block text-[11px] text-zinc-400">Endpoint URI</label>
                  <input
                    value={newEndpoint}
                    onChange={(e) => setNewEndpoint(e.target.value)}
                    placeholder="https://host:4096 or unix:///path/to/rpi.sock"
                    className="w-full rounded-lg border border-zinc-700 bg-zinc-950 px-2.5 py-1.5 font-mono text-zinc-100 focus:border-sky-500 focus:outline-none"
                  />
                </div>
                <div>
                  <label className="mb-1 block text-[11px] text-zinc-400">
                    Bearer Token (stored securely in OS Keychain)
                  </label>
                  <input
                    type="password"
                    value={newToken}
                    onChange={(e) => setNewToken(e.target.value)}
                    placeholder="Optional for loopback/unix; required for remote servers"
                    className="w-full rounded-lg border border-zinc-700 bg-zinc-950 px-2.5 py-1.5 font-mono text-zinc-100 focus:border-sky-500 focus:outline-none"
                  />
                </div>
                <div className="flex justify-end gap-2">
                  <button
                    type="button"
                    onClick={() => setAdding(false)}
                    className="rounded-lg border border-zinc-700 px-3 py-1.5 text-zinc-300 hover:bg-zinc-800"
                  >
                    Cancel
                  </button>
                  <button
                    type="button"
                    disabled={!newName.trim() || !newEndpoint.trim()}
                    onClick={() => void handleAddProfile()}
                    className="rounded-lg bg-sky-600 px-3 py-1.5 font-medium text-white hover:bg-sky-500 disabled:opacity-45"
                  >
                    Save Profile
                  </button>
                </div>
              </div>
            ) : null}
          </section>
        </div>
      </div>
    </div>
  );
}
