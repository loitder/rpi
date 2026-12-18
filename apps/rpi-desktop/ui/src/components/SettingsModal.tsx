import { Plus, RefreshCw, Save, Settings, Trash2, X } from "lucide-react";
import { useEffect, useState } from "react";
import type {
  HostSettingsView,
  ProviderApi,
  ReasoningEffort,
} from "../protocol/types";
import { parseIpcError } from "../protocol/types";
import { useDesktopStore } from "../store";

interface EditableProvider {
  name: string;
  api: ProviderApi;
  baseUrl: string;
  modelsText: string;
  maxTokens: string;
  contextWindow: string;
  imageInput: boolean;
  apiKeyInput: string;
  apiKeyDirty: boolean;
  apiKeyDisplay: string;
}

export function SettingsModal() {
  const open = useDesktopStore((s) => s.settingsModalOpen);
  const setOpen = useDesktopStore((s) => s.setSettingsModalOpen);
  const transport = useDesktopStore((s) => s.transport);
  const restartLocalDaemon = useDesktopStore((s) => s.restartLocalDaemon);
  const showToast = useDesktopStore((s) => s.showToast);

  const [loading, setLoading] = useState(false);
  const [saving, setSaving] = useState(false);
  const [savedNeedsRestart, setSavedNeedsRestart] = useState(false);
  const [configPath, setConfigPath] = useState("");
  const [model, setModel] = useState("");
  const [reasoning, setReasoning] = useState<ReasoningEffort | "">("");
  const [permissionMode, setPermissionMode] = useState<"read_only" | "auto" | "full_access">(
    "auto"
  );
  const [sandboxMode, setSandboxMode] = useState<"read-only" | "workspace-write" | "unrestricted">(
    "workspace-write"
  );
  const [idleUnload, setIdleUnload] = useState("600");
  const [maxSteps, setMaxSteps] = useState("");
  const [providers, setProviders] = useState<EditableProvider[]>([]);

  const hydrate = (view: HostSettingsView) => {
    setConfigPath(view.configPath);
    setModel(view.model ?? "");
    setReasoning(view.reasoning ?? "");
    setPermissionMode(view.permissionMode);
    setSandboxMode(view.sandboxMode);
    setIdleUnload(view.idleUnloadSeconds ? String(view.idleUnloadSeconds) : "");
    setMaxSteps(view.maxSteps ? String(view.maxSteps) : "");
    setProviders(
      view.providers.map((p) => ({
        name: p.name,
        api: p.api,
        baseUrl: p.baseUrl,
        modelsText: p.models.join(", "),
        maxTokens: p.maxTokens ? String(p.maxTokens) : "",
        contextWindow: p.contextWindow ? String(p.contextWindow) : "",
        imageInput: p.imageInput,
        apiKeyInput: p.apiKeyDisplay,
        apiKeyDirty: false,
        apiKeyDisplay: p.apiKeyDisplay,
      }))
    );
  };

  useEffect(() => {
    if (!open) return;
    setSavedNeedsRestart(false);
    setLoading(true);
    void transport
      .getHostSettings()
      .then(hydrate)
      .catch((err) => showToast("error", parseIpcError(err).message))
      .finally(() => setLoading(false));
  }, [open, transport, showToast]);

  if (!open) return null;

  const handleSave = async () => {
    setSaving(true);
    try {
      const updated = await transport.updateHostSettings({
        model: model.trim() || null,
        reasoning: reasoning || null,
        permissionMode,
        sandboxMode,
        idleUnloadSeconds: idleUnload.trim() ? Number(idleUnload) : null,
        maxSteps: maxSteps.trim() ? Number(maxSteps) : null,
        providers: providers.map((p) => ({
          name: p.name.trim(),
          api: p.api,
          baseUrl: p.baseUrl.trim(),
          models: p.modelsText
            .split(",")
            .map((m) => m.trim())
            .filter(Boolean),
          maxTokens: p.maxTokens.trim() ? Number(p.maxTokens) : null,
          contextWindow: p.contextWindow.trim() ? Number(p.contextWindow) : null,
          imageInput: p.imageInput,
          apiKeyOverride: p.apiKeyDirty ? p.apiKeyInput : null,
        })),
      });
      hydrate(updated);
      setSavedNeedsRestart(true);
      showToast("info", "Saved $RPI_HOME/config.toml");
    } catch (err) {
      showToast("error", parseIpcError(err).message);
    } finally {
      setSaving(false);
    }
  };

  const addProvider = () => {
    setProviders((prev) => [
      ...prev,
      {
        name: "anthropic",
        api: "anthropic-messages",
        baseUrl: "https://api.anthropic.com",
        modelsText: "claude-sonnet-4-5",
        maxTokens: "8192",
        contextWindow: "",
        imageInput: true,
        apiKeyInput: "${ANTHROPIC_API_KEY}",
        apiKeyDirty: true,
        apiKeyDisplay: "",
      },
    ]);
  };

  const updateProvider = (index: number, patch: Partial<EditableProvider>) => {
    setProviders((prev) => prev.map((p, i) => (i === index ? { ...p, ...patch } : p)));
  };

  return (
    <div
      onClick={() => setOpen(false)}
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 p-4 backdrop-blur-xs"
    >
      <div
        onClick={(e) => e.stopPropagation()}
        className="flex max-h-[88vh] w-full max-w-3xl flex-col overflow-hidden rounded-2xl border border-zinc-800 bg-zinc-950 shadow-2xl"
      >
        <div className="flex items-center justify-between border-b border-zinc-800 px-5 py-3.5">
          <div>
            <div className="flex items-center gap-2 text-sm font-semibold text-zinc-100">
              <Settings className="h-4 w-4 text-sky-400" />
              <span>Host Configuration</span>
            </div>
            <div className="mt-0.5 font-mono text-[11px] text-zinc-500">{configPath}</div>
          </div>
          <button
            type="button"
            onClick={() => setOpen(false)}
            className="rounded-lg p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        {savedNeedsRestart ? (
          <div className="flex items-center justify-between border-b border-sky-500/30 bg-sky-950/35 px-5 py-2.5 text-xs text-sky-100">
            <span>Configuration saved. Restart the local daemon for changes to take effect.</span>
            <button
              type="button"
              onClick={() => {
                setSavedNeedsRestart(false);
                setOpen(false);
                void restartLocalDaemon(false);
              }}
              className="inline-flex items-center gap-1.5 rounded-lg bg-sky-600 px-3 py-1 font-medium text-white hover:bg-sky-500"
            >
              <RefreshCw className="h-3.5 w-3.5" />
              Restart Local Daemon
            </button>
          </div>
        ) : null}

        <div className="flex-1 space-y-5 overflow-y-auto p-5 text-xs">
          {loading ? (
            <div className="py-12 text-center text-zinc-500">Loading config.toml...</div>
          ) : (
            <>
              {/* Defaults & Permissions */}
              <section className="grid grid-cols-2 gap-3 rounded-xl border border-zinc-800 bg-zinc-900/40 p-4">
                <div>
                  <label className="mb-1 block text-[11px] text-zinc-400">
                    Default Model (`provider/model`)
                  </label>
                  <input
                    value={model}
                    onChange={(e) => setModel(e.target.value)}
                    placeholder="anthropic/claude-sonnet-4-5"
                    className="w-full rounded-lg border border-zinc-700 bg-zinc-950 px-2.5 py-1.5 font-mono text-zinc-100 focus:border-sky-500 focus:outline-none"
                  />
                </div>
                <div>
                  <label className="mb-1 block text-[11px] text-zinc-400">Default Reasoning</label>
                  <select
                    value={reasoning}
                    onChange={(e) => setReasoning(e.target.value as ReasoningEffort | "")}
                    className="w-full rounded-lg border border-zinc-700 bg-zinc-950 px-2.5 py-1.5 text-zinc-100 focus:border-sky-500 focus:outline-none"
                  >
                    <option value="">Provider default</option>
                    <option value="low">low</option>
                    <option value="medium">medium</option>
                    <option value="high">high</option>
                  </select>
                </div>
                <div>
                  <label className="mb-1 block text-[11px] text-zinc-400">
                    Default Permission Mode
                  </label>
                  <select
                    value={permissionMode}
                    onChange={(e) =>
                      setPermissionMode(e.target.value as "read_only" | "auto" | "full_access")
                    }
                    className="w-full rounded-lg border border-zinc-700 bg-zinc-950 px-2.5 py-1.5 text-zinc-100 focus:border-sky-500 focus:outline-none"
                  >
                    <option value="read_only">read_only</option>
                    <option value="auto">auto (recommended)</option>
                    <option value="full_access">full_access</option>
                  </select>
                </div>
                <div>
                  <label className="mb-1 block text-[11px] text-zinc-400">OS Sandbox Mode</label>
                  <select
                    value={sandboxMode}
                    onChange={(e) =>
                      setSandboxMode(
                        e.target.value as "read-only" | "workspace-write" | "unrestricted"
                      )
                    }
                    className="w-full rounded-lg border border-zinc-700 bg-zinc-950 px-2.5 py-1.5 text-zinc-100 focus:border-sky-500 focus:outline-none"
                  >
                    <option value="read-only">read-only</option>
                    <option value="workspace-write">workspace-write</option>
                    <option value="unrestricted">unrestricted</option>
                  </select>
                </div>
                <div>
                  <label className="mb-1 block text-[11px] text-zinc-400">
                    Daemon Idle Unload (seconds)
                  </label>
                  <input
                    type="number"
                    min={1}
                    value={idleUnload}
                    onChange={(e) => setIdleUnload(e.target.value)}
                    placeholder="600"
                    className="w-full rounded-lg border border-zinc-700 bg-zinc-950 px-2.5 py-1.5 font-mono text-zinc-100 focus:border-sky-500 focus:outline-none"
                  />
                </div>
                <div>
                  <label className="mb-1 block text-[11px] text-zinc-400">
                    Default Max Steps / Run
                  </label>
                  <input
                    type="number"
                    min={1}
                    value={maxSteps}
                    onChange={(e) => setMaxSteps(e.target.value)}
                    placeholder="32"
                    className="w-full rounded-lg border border-zinc-700 bg-zinc-950 px-2.5 py-1.5 font-mono text-zinc-100 focus:border-sky-500 focus:outline-none"
                  />
                </div>
              </section>

              {/* Providers */}
              <section>
                <div className="mb-2.5 flex items-center justify-between">
                  <div>
                    <h4 className="text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
                      Model Providers
                    </h4>
                    <p className="text-[11px] text-zinc-500">
                      Use <code className="font-mono text-zinc-300">{"${ENV_VAR}"}</code>{" "}
                      placeholders for API keys; existing literal keys stay redacted on disk.
                    </p>
                  </div>
                  <button
                    type="button"
                    onClick={addProvider}
                    className="inline-flex items-center gap-1 rounded-lg border border-zinc-700 bg-zinc-900 px-2.5 py-1 text-zinc-200 hover:bg-zinc-800"
                  >
                    <Plus className="h-3.5 w-3.5 text-sky-400" />
                    Add Provider
                  </button>
                </div>

                <div className="space-y-3">
                  {providers.map((prov, idx) => (
                    <div
                      key={idx}
                      className="space-y-2.5 rounded-xl border border-zinc-800 bg-zinc-900/50 p-3.5"
                    >
                      <div className="grid grid-cols-3 gap-2">
                        <div>
                          <label className="mb-1 block text-[10.5px] text-zinc-500">Name</label>
                          <input
                            value={prov.name}
                            onChange={(e) => updateProvider(idx, { name: e.target.value })}
                            className="w-full rounded-lg border border-zinc-700 bg-zinc-950 px-2 py-1 font-mono text-zinc-100 focus:border-sky-500 focus:outline-none"
                          />
                        </div>
                        <div>
                          <label className="mb-1 block text-[10.5px] text-zinc-500">API</label>
                          <select
                            value={prov.api}
                            onChange={(e) =>
                              updateProvider(idx, { api: e.target.value as ProviderApi })
                            }
                            className="w-full rounded-lg border border-zinc-700 bg-zinc-950 px-2 py-1 text-zinc-100 focus:border-sky-500 focus:outline-none"
                          >
                            <option value="anthropic-messages">anthropic-messages</option>
                            <option value="openai-chat">openai-chat</option>
                          </select>
                        </div>
                        <div className="flex items-end justify-between gap-2">
                          <label className="flex items-center gap-1.5 pb-1 text-[11px] text-zinc-300">
                            <input
                              type="checkbox"
                              checked={prov.imageInput}
                              onChange={(e) =>
                                updateProvider(idx, { imageInput: e.target.checked })
                              }
                            />
                            Image input
                          </label>
                          <button
                            type="button"
                            onClick={() =>
                              setProviders((prev) => prev.filter((_, i) => i !== idx))
                            }
                            className="rounded p-1 text-zinc-500 hover:bg-zinc-800 hover:text-rose-400"
                          >
                            <Trash2 className="h-3.5 w-3.5" />
                          </button>
                        </div>
                      </div>

                      <div className="grid grid-cols-2 gap-2">
                        <div>
                          <label className="mb-1 block text-[10.5px] text-zinc-500">Base URL</label>
                          <input
                            value={prov.baseUrl}
                            onChange={(e) => updateProvider(idx, { baseUrl: e.target.value })}
                            className="w-full rounded-lg border border-zinc-700 bg-zinc-950 px-2 py-1 font-mono text-zinc-100 focus:border-sky-500 focus:outline-none"
                          />
                        </div>
                        <div>
                          <label className="mb-1 block text-[10.5px] text-zinc-500">
                            API Key / {"${ENV_VAR}"}
                          </label>
                          <input
                            value={prov.apiKeyInput}
                            onChange={(e) =>
                              updateProvider(idx, {
                                apiKeyInput: e.target.value,
                                apiKeyDirty: true,
                              })
                            }
                            placeholder="${ANTHROPIC_API_KEY}"
                            className="w-full rounded-lg border border-zinc-700 bg-zinc-950 px-2 py-1 font-mono text-zinc-100 focus:border-sky-500 focus:outline-none"
                          />
                        </div>
                      </div>

                      <div className="grid grid-cols-3 gap-2">
                        <div className="col-span-2">
                          <label className="mb-1 block text-[10.5px] text-zinc-500">
                            Models (comma-separated)
                          </label>
                          <input
                            value={prov.modelsText}
                            onChange={(e) => updateProvider(idx, { modelsText: e.target.value })}
                            className="w-full rounded-lg border border-zinc-700 bg-zinc-950 px-2 py-1 font-mono text-zinc-100 focus:border-sky-500 focus:outline-none"
                          />
                        </div>
                        <div>
                          <label className="mb-1 block text-[10.5px] text-zinc-500">
                            Max Tokens
                          </label>
                          <input
                            type="number"
                            value={prov.maxTokens}
                            onChange={(e) => updateProvider(idx, { maxTokens: e.target.value })}
                            placeholder="8192"
                            className="w-full rounded-lg border border-zinc-700 bg-zinc-950 px-2 py-1 font-mono text-zinc-100 focus:border-sky-500 focus:outline-none"
                          />
                        </div>
                      </div>
                    </div>
                  ))}
                </div>
              </section>
            </>
          )}
        </div>

        <div className="flex items-center justify-end gap-2 border-t border-zinc-800 px-5 py-3">
          <button
            type="button"
            onClick={() => setOpen(false)}
            className="rounded-lg border border-zinc-700 px-3.5 py-1.5 text-xs text-zinc-300 hover:bg-zinc-800"
          >
            Close
          </button>
          <button
            type="button"
            disabled={saving || loading}
            onClick={() => void handleSave()}
            className="inline-flex items-center gap-1.5 rounded-lg bg-zinc-100 px-4 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-white disabled:opacity-45"
          >
            <Save className="h-3.5 w-3.5" />
            {saving ? "Saving..." : "Save config.toml"}
          </button>
        </div>
      </div>
    </div>
  );
}
