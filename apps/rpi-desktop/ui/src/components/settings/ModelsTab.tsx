import {
  AlertCircle,
  Check,
  ChevronDown,
  ChevronUp,
  DownloadCloud,
  Eye,
  EyeOff,
  Loader2,
  Plus,
  RefreshCw,
  RotateCcw,
  Save,
  Search,
  Star,
  Trash2,
  X,
} from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import type { HostSettingsView, ProviderApi, ReasoningEffort } from "../../protocol/types";
import { parseIpcError } from "../../protocol/types";
import { useDesktopStore } from "../../store";

interface EditableProvider {
  id: string;
  originalName: string | null;
  name: string;
  api: ProviderApi;
  baseUrl: string;
  models: string[];
  maxTokens: string;
  contextWindow: string;
  imageInput: boolean;
  hasStoredKey: boolean;
  apiKeyDisplay: string;
  apiKeyInput: string;
  apiKeyDirty: boolean;
}

interface ProviderTemplate {
  label: string;
  subtitle: string;
  name: string;
  api: ProviderApi;
  baseUrl: string;
  models: string[];
  maxTokens: string;
  contextWindow: string;
  imageInput: boolean;
  apiKeyPlaceholder: string;
}

const PROVIDER_TEMPLATES: ProviderTemplate[] = [
  {
    label: "Local Proxy / Gateway",
    subtitle: "LiteLLM, Copilot Proxy, Ollama, vLLM",
    name: "local",
    api: "openai-chat",
    baseUrl: "http://127.0.0.1:4000/v1",
    models: [],
    maxTokens: "8192",
    contextWindow: "200000",
    imageInput: false,
    apiKeyPlaceholder: "",
  },
  {
    label: "Anthropic",
    subtitle: "Claude Sonnet / Opus via Messages API",
    name: "anthropic",
    api: "anthropic-messages",
    baseUrl: "https://api.anthropic.com",
    models: ["claude-sonnet-4-5", "claude-opus-4-1"],
    maxTokens: "8192",
    contextWindow: "200000",
    imageInput: true,
    apiKeyPlaceholder: "${ANTHROPIC_API_KEY}",
  },
  {
    label: "OpenAI",
    subtitle: "GPT-4.1 / o4-mini via Chat Completions",
    name: "openai",
    api: "openai-chat",
    baseUrl: "https://api.openai.com/v1",
    models: ["gpt-4.1", "o4-mini"],
    maxTokens: "16384",
    contextWindow: "128000",
    imageInput: true,
    apiKeyPlaceholder: "${OPENAI_API_KEY}",
  },
  {
    label: "DeepSeek",
    subtitle: "DeepSeek Chat & Reasoner",
    name: "deepseek",
    api: "openai-chat",
    baseUrl: "https://api.deepseek.com/v1",
    models: ["deepseek-chat", "deepseek-reasoner"],
    maxTokens: "8192",
    contextWindow: "65536",
    imageInput: false,
    apiKeyPlaceholder: "${DEEPSEEK_API_KEY}",
  },
  {
    label: "OpenRouter",
    subtitle: "Multi-vendor gateway",
    name: "openrouter",
    api: "openai-chat",
    baseUrl: "https://openrouter.ai/api/v1",
    models: ["anthropic/claude-sonnet-4.5"],
    maxTokens: "8192",
    contextWindow: "",
    imageInput: true,
    apiKeyPlaceholder: "${OPENROUTER_API_KEY}",
  },
];

let nextProviderUid = 1;

function isEnvPlaceholder(raw: string): boolean {
  const t = raw.trim();
  return t.startsWith("${") && t.endsWith("}") && t.length > 3;
}

function suggestedEnvVar(name: string, api: ProviderApi): string {
  const lower = name.toLowerCase();
  if (lower.includes("anthropic") || lower.includes("claude")) return "${ANTHROPIC_API_KEY}";
  if (lower.includes("openai")) return "${OPENAI_API_KEY}";
  if (lower.includes("deepseek")) return "${DEEPSEEK_API_KEY}";
  if (lower.includes("openrouter")) return "${OPENROUTER_API_KEY}";
  if (lower.includes("local")) return "";
  return api === "anthropic-messages" ? "${ANTHROPIC_API_KEY}" : "${OPENAI_API_KEY}";
}

function toEditableProviders(view: HostSettingsView): EditableProvider[] {
  return view.providers.map((p) => ({
    id: `prov-${nextProviderUid++}`,
    originalName: p.name,
    name: p.name,
    api: p.api,
    baseUrl: p.baseUrl,
    models: [...p.models],
    maxTokens: p.maxTokens ? String(p.maxTokens) : "",
    contextWindow: p.contextWindow ? String(p.contextWindow) : "",
    imageInput: p.imageInput,
    hasStoredKey: p.hasApiKey,
    apiKeyDisplay: p.apiKeyDisplay,
    apiKeyInput: p.apiKeyDisplay === "[configured]" ? "" : p.apiKeyDisplay,
    apiKeyDirty: false,
  }));
}

export function ModelsTab({ onCloseModal }: { onCloseModal: () => void }) {
  const transport = useDesktopStore((s) => s.transport);
  const connection = useDesktopStore((s) => s.connection);
  const restartLocalDaemon = useDesktopStore((s) => s.restartLocalDaemon);
  const showToast = useDesktopStore((s) => s.showToast);

  const [snapshot, setSnapshot] = useState<HostSettingsView | null>(null);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [savedNeedsRestart, setSavedNeedsRestart] = useState(false);

  const [defaultModel, setDefaultModel] = useState("");
  const [reasoning, setReasoning] = useState<ReasoningEffort | "">("");
  const [providers, setProviders] = useState<EditableProvider[]>([]);
  const [selectedId, setSelectedId] = useState<string | null>(null);

  const [addMenuOpen, setAddMenuOpen] = useState(false);
  const [newModelDraft, setNewModelDraft] = useState("");
  const [revealKey, setRevealKey] = useState(false);
  const [showAdvanced, setShowAdvanced] = useState(false);
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);

  // Remote `/models` discovery state (scoped to currently selected provider).
  const [fetchingModels, setFetchingModels] = useState(false);
  const [fetchError, setFetchError] = useState<string | null>(null);
  const [discoveredModels, setDiscoveredModels] = useState<string[] | null>(null);
  const [discoverFilter, setDiscoverFilter] = useState("");

  const hydrate = (view: HostSettingsView, keepSelectedName?: string) => {
    setSnapshot(view);
    setDefaultModel(view.model ?? "");
    setReasoning(view.reasoning ?? "");
    const editable = toEditableProviders(view);
    setProviders(editable);
    setSelectedId((prev) => {
      if (keepSelectedName) {
        const byName = editable.find((p) => p.name === keepSelectedName);
        if (byName) return byName.id;
      }
      if (prev && editable.some((p) => p.id === prev)) return prev;
      return editable[0]?.id ?? null;
    });
  };

  useEffect(() => {
    setLoading(true);
    void transport
      .getHostSettings()
      .then((v) => hydrate(v))
      .catch((err) => showToast("error", parseIpcError(err).message))
      .finally(() => setLoading(false));
  }, [transport, showToast]);

  // Reset per-provider transient UI state when switching provider tabs.
  useEffect(() => {
    setNewModelDraft("");
    setRevealKey(false);
    setConfirmDeleteId(null);
    setDiscoveredModels(null);
    setFetchError(null);
    setDiscoverFilter("");
  }, [selectedId]);

  const selectedProvider = useMemo(
    () => providers.find((p) => p.id === selectedId) ?? providers[0] ?? null,
    [providers, selectedId]
  );

  // Flatten all configured `<provider>/<model>` choices grouped by provider.
  const modelGroups = useMemo(() => {
    return providers
      .filter((p) => p.name.trim().length > 0 && p.models.length > 0)
      .map((p) => ({
        providerName: p.name.trim(),
        api: p.api,
        options: p.models.map((m) => ({
          fullId: `${p.name.trim()}/${m}`,
          modelId: m,
        })),
      }));
  }, [providers]);

  const allConfiguredFullIds = useMemo(
    () => new Set(modelGroups.flatMap((g) => g.options.map((o) => o.fullId))),
    [modelGroups]
  );

  // Detect unsaved changes relative to loaded `snapshot`.
  const isDirty = useMemo(() => {
    if (!snapshot) return false;
    if ((defaultModel.trim() || "") !== (snapshot.model ?? "")) return true;
    if ((reasoning || "") !== (snapshot.reasoning ?? "")) return true;
    if (providers.length !== snapshot.providers.length) return true;
    for (let i = 0; i < providers.length; i++) {
      const a = providers[i];
      const b = snapshot.providers[i];
      if (!b) return true;
      if (
        a.name.trim() !== b.name ||
        a.api !== b.api ||
        a.baseUrl.trim() !== b.baseUrl ||
        a.imageInput !== b.imageInput ||
        (a.maxTokens.trim() ? Number(a.maxTokens) : null) !== (b.maxTokens ?? null) ||
        (a.contextWindow.trim() ? Number(a.contextWindow) : null) !== (b.contextWindow ?? null) ||
        a.apiKeyDirty ||
        a.models.length !== b.models.length ||
        a.models.some((m, idx) => m !== b.models[idx])
      ) {
        return true;
      }
    }
    return false;
  }, [snapshot, defaultModel, reasoning, providers]);

  const updateSelected = (patch: Partial<EditableProvider>) => {
    if (!selectedProvider) return;
    const targetId = selectedProvider.id;
    setProviders((prev) => prev.map((p) => (p.id === targetId ? { ...p, ...patch } : p)));
  };

  const handleRenameProvider = (nextName: string) => {
    if (!selectedProvider) return;
    const oldPrefix = `${selectedProvider.name.trim()}/`;
    const newTrimmed = nextName.trim();
    updateSelected({ name: nextName });
    // Keep defaultModel in sync when renaming its owning provider.
    if (oldPrefix !== "/" && newTrimmed && defaultModel.startsWith(oldPrefix)) {
      setDefaultModel(`${newTrimmed}/${defaultModel.slice(oldPrefix.length)}`);
    }
  };

  const handleAddProvider = (tpl?: ProviderTemplate) => {
    setAddMenuOpen(false);
    const existingNames = new Set(providers.map((p) => p.name.trim()));
    const baseName = tpl?.name ?? "custom";
    let candidate = baseName;
    let suffix = 2;
    while (existingNames.has(candidate)) {
      candidate = `${baseName}-${suffix++}`;
    }

    const created: EditableProvider = {
      id: `prov-${nextProviderUid++}`,
      originalName: null,
      name: candidate,
      api: tpl?.api ?? "openai-chat",
      baseUrl: tpl?.baseUrl ?? "https://api.example.com/v1",
      models: tpl ? [...tpl.models] : [],
      maxTokens: tpl?.maxTokens ?? "8192",
      contextWindow: tpl?.contextWindow ?? "",
      imageInput: tpl?.imageInput ?? false,
      hasStoredKey: false,
      apiKeyDisplay: "",
      apiKeyInput: tpl?.apiKeyPlaceholder ?? "",
      apiKeyDirty: Boolean(tpl?.apiKeyPlaceholder),
    };
    setProviders((prev) => [...prev, created]);
    setSelectedId(created.id);
    if (!defaultModel && created.models.length > 0) {
      setDefaultModel(`${created.name}/${created.models[0]}`);
    }
  };

  const handleDeleteProvider = (id: string) => {
    const remaining = providers.filter((p) => p.id !== id);
    setProviders(remaining);
    setConfirmDeleteId(null);
    if (selectedId === id) {
      setSelectedId(remaining[0]?.id ?? null);
    }
  };

  const handleAddModelsFromDraft = () => {
    if (!selectedProvider) return;
    const tokens = newModelDraft
      .split(/[\n,]+/)
      .map((s) => s.trim())
      .filter(Boolean);
    if (tokens.length === 0) return;

    const existing = new Set(selectedProvider.models);
    const merged = [...selectedProvider.models];
    for (const t of tokens) {
      if (!existing.has(t)) {
        existing.add(t);
        merged.push(t);
      }
    }
    updateSelected({ models: merged });
    setNewModelDraft("");
    if (!defaultModel && selectedProvider.name.trim() && merged.length > 0) {
      setDefaultModel(`${selectedProvider.name.trim()}/${merged[0]}`);
    }
  };

  const handleToggleModel = (modelId: string) => {
    if (!selectedProvider) return;
    const exists = selectedProvider.models.includes(modelId);
    const nextModels = exists
      ? selectedProvider.models.filter((m) => m !== modelId)
      : [...selectedProvider.models, modelId];
    updateSelected({ models: nextModels });
  };

  const handleFetchModels = async () => {
    if (!selectedProvider) return;
    setFetchingModels(true);
    setFetchError(null);
    try {
      const models = await transport.fetchProviderModels({
        providerName: selectedProvider.originalName ?? selectedProvider.name.trim(),
        api: selectedProvider.api,
        baseUrl: selectedProvider.baseUrl.trim(),
        apiKeyOverride: selectedProvider.apiKeyDirty ? selectedProvider.apiKeyInput : null,
      });
      setDiscoveredModels(models);
      setDiscoverFilter("");
    } catch (err) {
      setFetchError(parseIpcError(err).message);
      setDiscoveredModels(null);
    } finally {
      setFetchingModels(false);
    }
  };

  const persist = async (andRestart: boolean) => {
    if (!snapshot) return;
    setSaving(true);
    try {
      const activeName = selectedProvider?.name.trim();
      const updated = await transport.updateHostSettings({
        model: defaultModel.trim() || null,
        reasoning: reasoning || null,
        permissionMode: snapshot.permissionMode,
        sandboxMode: snapshot.sandboxMode,
        idleUnloadSeconds: snapshot.idleUnloadSeconds ?? null,
        maxSteps: snapshot.maxSteps ?? null,
        providers: providers.map((p) => ({
          name: p.name.trim(),
          api: p.api,
          baseUrl: p.baseUrl.trim(),
          models: p.models,
          maxTokens: p.maxTokens.trim() ? Number(p.maxTokens) : null,
          contextWindow: p.contextWindow.trim() ? Number(p.contextWindow) : null,
          imageInput: p.imageInput,
          apiKeyOverride: p.apiKeyDirty ? p.apiKeyInput : null,
        })),
      });
      hydrate(updated, activeName);
      if (andRestart) {
        setSavedNeedsRestart(false);
        onCloseModal();
        await restartLocalDaemon(false);
      } else {
        setSavedNeedsRestart(true);
        showToast("info", "Saved models to $RPI_HOME/config.toml");
      }
    } catch (err) {
      showToast("error", parseIpcError(err).message);
    } finally {
      setSaving(false);
    }
  };

  const filteredDiscovered = useMemo(() => {
    if (!discoveredModels) return [];
    const q = discoverFilter.trim().toLowerCase();
    if (!q) return discoveredModels;
    return discoveredModels.filter((m) => m.toLowerCase().includes(q));
  }, [discoveredModels, discoverFilter]);

  const isLocalDaemon = !connection || connection.kind === "local_daemon";

  if (loading) {
    return <div className="py-16 text-center text-xs text-[var(--text-muted)]">Loading models...</div>;
  }

  const inputClass =
    "w-full rounded-xl border border-[var(--border-default)] bg-[var(--bg-input)] px-3 py-2 text-xs text-[var(--text-primary)] placeholder-[var(--text-muted)] transition focus:border-[var(--accent)] focus:outline-none";

  const keyStatus = selectedProvider
    ? selectedProvider.apiKeyDirty
      ? selectedProvider.apiKeyInput.trim() === ""
        ? { label: "Will clear key", tone: "muted" as const }
        : isEnvPlaceholder(selectedProvider.apiKeyInput)
        ? { label: "Env variable", tone: "accent" as const }
        : { label: "Literal key (unsaved)", tone: "warning" as const }
      : selectedProvider.hasStoredKey
      ? isEnvPlaceholder(selectedProvider.apiKeyDisplay)
        ? { label: "Env variable", tone: "accent" as const }
        : { label: "Stored in config.toml", tone: "success" as const }
      : { label: "Not set (optional for local)", tone: "muted" as const }
    : null;

  return (
    <div className="space-y-5 text-xs">
      {/* Header */}
      <div className="flex flex-wrap items-start justify-between gap-2">
        <div>
          <h3 className="text-sm font-semibold text-[var(--text-primary)]">Models &amp; Providers</h3>
          <p className="mt-0.5 text-xs text-[var(--text-secondary)]">
            Configure upstream providers, fetch available models, and choose your default model.
          </p>
        </div>
        {snapshot?.configPath ? (
          <span className="rounded-lg bg-[var(--bg-surface-subtle)] px-2 py-1 font-mono text-[10.5px] text-[var(--text-muted)]">
            {snapshot.configPath}
          </span>
        ) : null}
      </div>

      {/* Post-save Restart Banner */}
      {savedNeedsRestart && !isDirty ? (
        <div
          className="flex flex-wrap items-center justify-between gap-2 rounded-2xl border px-4 py-2.5 text-xs"
          style={{
            borderColor: "var(--accent-border)",
            backgroundColor: "var(--accent-soft)",
            color: "var(--accent-text)",
          }}
        >
          <span>Saved to config.toml. Reload the local daemon to use updated models immediately.</span>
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

      {/* 1. Active Default Model Card (Full Width — Zero Truncation) */}
      <section className="space-y-3 rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4">
        <div>
          <div className="mb-1.5 flex items-center justify-between">
            <label className="text-xs font-semibold text-[var(--text-primary)]">
              Default Model
            </label>
            {defaultModel && !allConfiguredFullIds.has(defaultModel) ? (
              <span
                className="rounded-md px-1.5 py-0.5 text-[10.5px] font-medium"
                style={{
                  backgroundColor: "var(--warning-bg)",
                  color: "var(--warning-text)",
                }}
              >
                Custom / not listed below
              </span>
            ) : null}
          </div>

          <select
            value={defaultModel}
            onChange={(e) => setDefaultModel(e.target.value)}
            className={`${inputClass} font-mono`}
          >
            <option value="">— Select default model —</option>
            {defaultModel && !allConfiguredFullIds.has(defaultModel) ? (
              <option value={defaultModel}>{defaultModel} (custom)</option>
            ) : null}
            {modelGroups.map((group) => (
              <optgroup key={group.providerName} label={`${group.providerName} (${group.api})`}>
                {group.options.map((opt) => (
                  <option key={opt.fullId} value={opt.fullId}>
                    {opt.fullId}
                  </option>
                ))}
              </optgroup>
            ))}
          </select>
        </div>

        {/* Reasoning Effort Segmented Control */}
        <div className="flex flex-wrap items-center justify-between gap-2 pt-1">
          <div>
            <div className="text-xs font-medium text-[var(--text-primary)]">
              Default Reasoning Effort
            </div>
            <div className="text-[11px] text-[var(--text-muted)]">
              Applied to models that support extended thinking / reasoning.
            </div>
          </div>
          <div className="inline-flex rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)] p-0.5">
            {(
              [
                { id: "", label: "Auto" },
                { id: "low", label: "Low" },
                { id: "medium", label: "Medium" },
                { id: "high", label: "High" },
              ] as Array<{ id: ReasoningEffort | ""; label: string }>
            ).map((opt) => {
              const active = reasoning === opt.id;
              return (
                <button
                  key={opt.label}
                  type="button"
                  onClick={() => setReasoning(opt.id)}
                  className={`rounded-lg px-2.5 py-1 text-[11.5px] font-medium transition ${
                    active
                      ? "bg-[var(--bg-surface)] text-[var(--text-primary)]"
                      : "text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
                  }`}
                  style={active ? { boxShadow: "var(--shadow-xs)" } : undefined}
                >
                  {opt.label}
                </button>
              );
            })}
          </div>
        </div>
      </section>

      {/* 2. Provider Selector Strip + Focused Editor */}
      <section className="space-y-3">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex flex-wrap items-center gap-1.5">
            {providers.map((prov) => {
              const active = selectedProvider?.id === prov.id;
              const ownsDefault =
                prov.name.trim().length > 0 && defaultModel.startsWith(`${prov.name.trim()}/`);
              return (
                <button
                  key={prov.id}
                  type="button"
                  onClick={() => setSelectedId(prov.id)}
                  className={`inline-flex items-center gap-1.5 rounded-xl border px-3 py-1.5 text-xs font-medium transition ${
                    active
                      ? "border-[var(--accent)] bg-[var(--accent-soft)] text-[var(--accent-text)]"
                      : "border-[var(--border-subtle)] bg-[var(--bg-surface)] text-[var(--text-secondary)] hover:border-[var(--border-default)] hover:text-[var(--text-primary)]"
                  }`}
                >
                  {ownsDefault ? (
                    <Star className="h-3 w-3 shrink-0 fill-current text-[var(--accent)]" />
                  ) : null}
                  <span className="font-mono">{prov.name || "(unnamed)"}</span>
                  <span className="rounded-full bg-[var(--bg-surface-subtle)] px-1.5 py-0.2 font-mono text-[10px] text-[var(--text-muted)]">
                    {prov.models.length}
                  </span>
                </button>
              );
            })}
          </div>

          {/* Add Provider Dropdown */}
          <div className="relative">
            <button
              type="button"
              onClick={() => setAddMenuOpen((v) => !v)}
              className="inline-flex items-center gap-1.5 rounded-xl border border-[var(--border-default)] bg-[var(--bg-surface)] px-3 py-1.5 text-xs font-medium text-[var(--text-primary)] transition hover:bg-[var(--bg-surface-hover)]"
            >
              <Plus className="h-3.5 w-3.5 text-[var(--accent)]" />
              Add Provider
              <ChevronDown className="h-3 w-3 text-[var(--text-muted)]" />
            </button>

            {addMenuOpen ? (
              <>
                <div
                  className="fixed inset-0 z-20"
                  onClick={() => setAddMenuOpen(false)}
                />
                <div
                  className="absolute right-0 z-30 mt-1.5 w-64 overflow-hidden rounded-2xl border border-[var(--border-default)] bg-[var(--bg-surface)] p-1.5"
                  style={{ boxShadow: "var(--shadow-modal)" }}
                >
                  {PROVIDER_TEMPLATES.map((tpl) => (
                    <button
                      key={tpl.label}
                      type="button"
                      onClick={() => handleAddProvider(tpl)}
                      className="flex w-full flex-col rounded-xl px-3 py-2 text-left transition hover:bg-[var(--bg-surface-hover)]"
                    >
                      <span className="text-xs font-medium text-[var(--text-primary)]">
                        {tpl.label}
                      </span>
                      <span className="text-[10.5px] text-[var(--text-muted)]">{tpl.subtitle}</span>
                    </button>
                  ))}
                  <div className="my-1 border-t border-[var(--border-subtle)]" />
                  <button
                    type="button"
                    onClick={() => handleAddProvider()}
                    className="flex w-full items-center gap-2 rounded-xl px-3 py-2 text-left text-xs font-medium text-[var(--text-secondary)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
                  >
                    <Plus className="h-3.5 w-3.5" />
                    Blank Custom Provider
                  </button>
                </div>
              </>
            ) : null}
          </div>
        </div>

        {/* Selected Provider Card */}
        {!selectedProvider ? (
          <div className="rounded-2xl border border-dashed border-[var(--border-default)] bg-[var(--bg-surface)]/50 p-8 text-center">
            <p className="text-xs font-medium text-[var(--text-primary)]">
              No model providers configured yet
            </p>
            <p className="mt-1 text-[11px] text-[var(--text-muted)]">
              Add a local gateway or cloud API provider to register models.
            </p>
            <button
              type="button"
              onClick={() => setAddMenuOpen(true)}
              className="mt-3 inline-flex items-center gap-1.5 rounded-xl bg-[var(--btn-primary-bg)] px-3.5 py-1.5 text-xs font-semibold text-[var(--btn-primary-text)] hover:bg-[var(--btn-primary-hover)]"
            >
              <Plus className="h-3.5 w-3.5" />
              Add Your First Provider
            </button>
          </div>
        ) : (
          <div className="space-y-4 rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4">
            {/* Provider Name + Protocol Segmented Control + Delete */}
            <div className="flex flex-wrap items-end gap-3">
              <div className="min-w-[140px] flex-1">
                <label className="mb-1 block text-[11px] font-medium text-[var(--text-secondary)]">
                  Provider ID
                </label>
                <input
                  value={selectedProvider.name}
                  onChange={(e) => handleRenameProvider(e.target.value)}
                  placeholder="local"
                  className={`${inputClass} font-mono`}
                />
              </div>

              <div>
                <label className="mb-1 block text-[11px] font-medium text-[var(--text-secondary)]">
                  Wire Protocol
                </label>
                <div className="inline-flex rounded-xl border border-[var(--border-default)] bg-[var(--bg-surface-subtle)] p-0.5">
                  <button
                    type="button"
                    onClick={() => updateSelected({ api: "openai-chat" })}
                    className={`rounded-lg px-2.5 py-1.5 text-[11.5px] font-medium transition ${
                      selectedProvider.api === "openai-chat"
                        ? "bg-[var(--bg-surface)] text-[var(--text-primary)]"
                        : "text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
                    }`}
                    style={
                      selectedProvider.api === "openai-chat"
                        ? { boxShadow: "var(--shadow-xs)" }
                        : undefined
                    }
                  >
                    OpenAI Chat
                  </button>
                  <button
                    type="button"
                    onClick={() => updateSelected({ api: "anthropic-messages" })}
                    className={`rounded-lg px-2.5 py-1.5 text-[11.5px] font-medium transition ${
                      selectedProvider.api === "anthropic-messages"
                        ? "bg-[var(--bg-surface)] text-[var(--text-primary)]"
                        : "text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
                    }`}
                    style={
                      selectedProvider.api === "anthropic-messages"
                        ? { boxShadow: "var(--shadow-xs)" }
                        : undefined
                    }
                  >
                    Anthropic Messages
                  </button>
                </div>
              </div>

              <div className="pb-0.5">
                {confirmDeleteId === selectedProvider.id ? (
                  <div className="flex items-center gap-1">
                    <button
                      type="button"
                      onClick={() => handleDeleteProvider(selectedProvider.id)}
                      className="rounded-lg px-2.5 py-1.5 text-[11px] font-semibold text-white transition hover:brightness-110"
                      style={{ backgroundColor: "var(--danger-solid)" }}
                    >
                      Confirm Delete
                    </button>
                    <button
                      type="button"
                      onClick={() => setConfirmDeleteId(null)}
                      className="rounded-lg border border-[var(--border-default)] px-2 py-1.5 text-[11px] text-[var(--text-secondary)] hover:bg-[var(--bg-surface-hover)]"
                    >
                      Cancel
                    </button>
                  </div>
                ) : (
                  <button
                    type="button"
                    onClick={() => setConfirmDeleteId(selectedProvider.id)}
                    title="Delete this provider"
                    className="rounded-xl border border-transparent p-2 text-[var(--text-muted)] transition hover:border-[var(--danger-border)] hover:bg-[var(--danger-bg)] hover:text-[var(--danger-text)]"
                  >
                    <Trash2 className="h-4 w-4" />
                  </button>
                )}
              </div>
            </div>

            {/* Base URL (Full Width) */}
            <div>
              <label className="mb-1 block text-[11px] font-medium text-[var(--text-secondary)]">
                Base URL
              </label>
              <input
                value={selectedProvider.baseUrl}
                onChange={(e) => updateSelected({ baseUrl: e.target.value })}
                placeholder={
                  selectedProvider.api === "anthropic-messages"
                    ? "https://api.anthropic.com or http://127.0.0.1:3425/v1"
                    : "https://api.openai.com/v1 or http://127.0.0.1:4000/v1"
                }
                className={`${inputClass} font-mono`}
              />
            </div>

            {/* Smart API Key Field */}
            <div>
              <div className="mb-1 flex items-center justify-between gap-2">
                <label className="text-[11px] font-medium text-[var(--text-secondary)]">
                  API Key
                </label>
                {keyStatus ? (
                  <span
                    className="rounded-md px-1.5 py-0.5 text-[10.5px] font-medium"
                    style={
                      keyStatus.tone === "success"
                        ? {
                            backgroundColor: "var(--success-bg)",
                            color: "var(--success-text)",
                          }
                        : keyStatus.tone === "accent"
                        ? {
                            backgroundColor: "var(--accent-soft)",
                            color: "var(--accent-text)",
                          }
                        : keyStatus.tone === "warning"
                        ? {
                            backgroundColor: "var(--warning-bg)",
                            color: "var(--warning-text)",
                          }
                        : {
                            backgroundColor: "var(--bg-surface-subtle)",
                            color: "var(--text-muted)",
                          }
                    }
                  >
                    {keyStatus.label}
                  </span>
                ) : null}
              </div>

              <div className="flex items-center gap-1.5">
                <div className="relative flex-1">
                  <input
                    type={
                      revealKey || isEnvPlaceholder(selectedProvider.apiKeyInput)
                        ? "text"
                        : "password"
                    }
                    value={selectedProvider.apiKeyInput}
                    onChange={(e) =>
                      updateSelected({
                        apiKeyInput: e.target.value,
                        apiKeyDirty: true,
                      })
                    }
                    placeholder={
                      !selectedProvider.apiKeyDirty &&
                      selectedProvider.apiKeyDisplay === "[configured]"
                        ? "Stored securely in config.toml — type to replace"
                        : suggestedEnvVar(selectedProvider.name, selectedProvider.api) ||
                          "Optional for local proxies, or enter key / ${ENV_VAR}"
                    }
                    className={`${inputClass} pr-9 font-mono`}
                  />
                  {selectedProvider.apiKeyInput && !isEnvPlaceholder(selectedProvider.apiKeyInput) ? (
                    <button
                      type="button"
                      onClick={() => setRevealKey((v) => !v)}
                      title={revealKey ? "Hide key" : "Show key"}
                      className="absolute top-1/2 right-2 -translate-y-1/2 rounded-md p-1 text-[var(--text-muted)] hover:text-[var(--text-primary)]"
                    >
                      {revealKey ? <EyeOff className="h-3.5 w-3.5" /> : <Eye className="h-3.5 w-3.5" />}
                    </button>
                  ) : null}
                </div>

                {!selectedProvider.apiKeyInput &&
                suggestedEnvVar(selectedProvider.name, selectedProvider.api) ? (
                  <button
                    type="button"
                    onClick={() =>
                      updateSelected({
                        apiKeyInput: suggestedEnvVar(selectedProvider.name, selectedProvider.api),
                        apiKeyDirty: true,
                      })
                    }
                    className="shrink-0 rounded-xl border border-[var(--border-default)] bg-[var(--bg-surface-subtle)] px-2.5 py-2 font-mono text-[11px] text-[var(--text-secondary)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
                  >
                    Use Env Var
                  </button>
                ) : null}

                {(selectedProvider.hasStoredKey || selectedProvider.apiKeyInput) ? (
                  <button
                    type="button"
                    onClick={() =>
                      updateSelected({
                        apiKeyInput: "",
                        apiKeyDirty: true,
                      })
                    }
                    className="shrink-0 rounded-xl border border-[var(--border-default)] px-2.5 py-2 text-[11px] text-[var(--text-secondary)] transition hover:bg-[var(--bg-surface-hover)] hover:text-[var(--text-primary)]"
                  >
                    Clear
                  </button>
                ) : null}
              </div>
            </div>

            {/* Models Manager (Structured List + Fetch Models Discovery) */}
            <div className="space-y-2.5 border-t border-[var(--border-subtle)] pt-4">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div>
                  <span className="text-xs font-semibold text-[var(--text-primary)]">
                    Models ({selectedProvider.models.length})
                  </span>
                  <span className="ml-2 text-[11px] text-[var(--text-muted)]">
                    Click star to set default
                  </span>
                </div>
                <button
                  type="button"
                  disabled={fetchingModels || !selectedProvider.baseUrl.trim()}
                  onClick={() => void handleFetchModels()}
                  className="inline-flex items-center gap-1.5 rounded-xl border border-[var(--border-default)] bg-[var(--bg-surface-subtle)] px-2.5 py-1.5 text-[11.5px] font-medium text-[var(--text-primary)] transition hover:bg-[var(--bg-surface-hover)] disabled:opacity-45"
                >
                  {fetchingModels ? (
                    <Loader2 className="h-3.5 w-3.5 animate-spin text-[var(--accent)]" />
                  ) : (
                    <DownloadCloud className="h-3.5 w-3.5 text-[var(--accent)]" />
                  )}
                  {fetchingModels ? "Fetching..." : "Fetch Models"}
                </button>
              </div>

              {/* Fetch Error */}
              {fetchError ? (
                <div
                  className="flex items-start justify-between gap-2 rounded-xl border px-3 py-2 text-[11px]"
                  style={{
                    borderColor: "var(--danger-border)",
                    backgroundColor: "var(--danger-bg)",
                    color: "var(--danger-text)",
                  }}
                >
                  <div className="flex items-start gap-2">
                    <AlertCircle className="mt-0.5 h-3.5 w-3.5 shrink-0" />
                    <span className="break-all">{fetchError}</span>
                  </div>
                  <button
                    type="button"
                    onClick={() => setFetchError(null)}
                    className="rounded p-0.5 opacity-70 hover:opacity-100"
                  >
                    <X className="h-3.5 w-3.5" />
                  </button>
                </div>
              ) : null}

              {/* Discovered Models Picker Panel */}
              {discoveredModels !== null ? (
                <div className="overflow-hidden rounded-xl border border-[var(--accent-border)] bg-[var(--bg-surface-subtle)]">
                  <div className="flex items-center gap-2 border-b border-[var(--border-subtle)] bg-[var(--bg-surface)] px-3 py-2">
                    <Search className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
                    <input
                      autoFocus
                      value={discoverFilter}
                      onChange={(e) => setDiscoverFilter(e.target.value)}
                      placeholder={`Filter ${discoveredModels.length} discovered models...`}
                      className="flex-1 bg-transparent text-xs text-[var(--text-primary)] placeholder-[var(--text-muted)] focus:outline-none"
                    />
                    <button
                      type="button"
                      onClick={() => setDiscoveredModels(null)}
                      className="rounded-md px-2 py-0.5 text-[11px] font-medium text-[var(--accent-text)] hover:bg-[var(--accent-soft)]"
                    >
                      Done
                    </button>
                  </div>
                  <div className="max-h-48 divide-y divide-[var(--border-subtle)] overflow-y-auto">
                    {filteredDiscovered.length === 0 ? (
                      <div className="py-5 text-center text-[11px] text-[var(--text-muted)]">
                        No matching models found.
                      </div>
                    ) : (
                      filteredDiscovered.map((mid) => {
                        const checked = selectedProvider.models.includes(mid);
                        return (
                          <button
                            key={mid}
                            type="button"
                            onClick={() => handleToggleModel(mid)}
                            className="flex w-full items-center gap-2.5 px-3 py-2 text-left transition hover:bg-[var(--bg-surface-hover)]"
                          >
                            <span
                              className="flex h-4 w-4 shrink-0 items-center justify-center rounded border transition"
                              style={
                                checked
                                  ? {
                                      borderColor: "var(--accent)",
                                      backgroundColor: "var(--accent)",
                                      color: "var(--accent-fg)",
                                    }
                                  : {
                                      borderColor: "var(--border-strong)",
                                      backgroundColor: "var(--bg-input)",
                                    }
                              }
                            >
                              {checked ? <Check className="h-3 w-3" /> : null}
                            </span>
                            <span className="min-w-0 flex-1 break-all font-mono text-[11.5px] text-[var(--text-primary)]">
                              {mid}
                            </span>
                          </button>
                        );
                      })
                    )}
                  </div>
                </div>
              ) : null}

              {/* Configured Models List (Full Width — Readable Long Names) */}
              {selectedProvider.models.length === 0 ? (
                <div className="rounded-xl border border-dashed border-[var(--border-default)] px-3 py-4 text-center text-[11.5px] text-[var(--text-muted)]">
                  No models added yet. Click <strong>Fetch Models</strong> or type a model ID below.
                </div>
              ) : (
                <div className="divide-y divide-[var(--border-subtle)] overflow-hidden rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)]/60">
                  {selectedProvider.models.map((mid) => {
                    const fullId = `${selectedProvider.name.trim()}/${mid}`;
                    const isDefault = defaultModel === fullId;
                    return (
                      <div
                        key={mid}
                        className="group flex items-center gap-2.5 px-3 py-2 transition hover:bg-[var(--bg-surface-hover)]/70"
                      >
                        <button
                          type="button"
                          onClick={() => setDefaultModel(fullId)}
                          title={isDefault ? "Current default model" : "Set as default model"}
                          className={`inline-flex shrink-0 items-center gap-1 rounded-lg px-2 py-1 text-[10.5px] font-medium transition ${
                            isDefault
                              ? "bg-[var(--accent-soft)] text-[var(--accent-text)]"
                              : "text-[var(--text-muted)] opacity-60 hover:bg-[var(--bg-surface)] hover:text-[var(--text-primary)] group-hover:opacity-100"
                          }`}
                        >
                          <Star
                            className={`h-3 w-3 ${isDefault ? "fill-current" : ""}`}
                          />
                          {isDefault ? "Default" : "Set default"}
                        </button>

                        <span className="min-w-0 flex-1 break-all font-mono text-xs text-[var(--text-primary)]">
                          {mid}
                        </span>

                        <button
                          type="button"
                          onClick={() => handleToggleModel(mid)}
                          title="Remove model"
                          className="rounded-md p-1 text-[var(--text-muted)] opacity-60 transition hover:bg-[var(--danger-bg)] hover:text-[var(--danger-text)] group-hover:opacity-100"
                        >
                          <X className="h-3.5 w-3.5" />
                        </button>
                      </div>
                    );
                  })}
                </div>
              )}

              {/* Quick Add Model Input */}
              <div className="flex items-center gap-2">
                <input
                  value={newModelDraft}
                  onChange={(e) => setNewModelDraft(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      e.preventDefault();
                      handleAddModelsFromDraft();
                    }
                  }}
                  placeholder="Add model ID (press Enter; supports comma-separated paste)..."
                  className={`${inputClass} flex-1 font-mono`}
                />
                <button
                  type="button"
                  disabled={!newModelDraft.trim()}
                  onClick={handleAddModelsFromDraft}
                  className="inline-flex shrink-0 items-center gap-1 rounded-xl border border-[var(--border-default)] bg-[var(--bg-surface-subtle)] px-3 py-2 text-xs font-medium text-[var(--text-primary)] transition hover:bg-[var(--bg-surface-hover)] disabled:opacity-40"
                >
                  <Plus className="h-3.5 w-3.5" />
                  Add
                </button>
              </div>
            </div>

            {/* Collapsible Capabilities & Token Limits */}
            <div className="border-t border-[var(--border-subtle)] pt-3">
              <button
                type="button"
                onClick={() => setShowAdvanced((v) => !v)}
                className="flex w-full items-center justify-between text-[11.5px] font-medium text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
              >
                <span>
                  Advanced Options (Vision: {selectedProvider.imageInput ? "On" : "Off"} · Max
                  Tokens: {selectedProvider.maxTokens || "8192"}
                  {selectedProvider.contextWindow
                    ? ` · Context: ${Number(selectedProvider.contextWindow).toLocaleString()}`
                    : ""}
                  )
                </span>
                {showAdvanced ? (
                  <ChevronUp className="h-3.5 w-3.5 text-[var(--text-muted)]" />
                ) : (
                  <ChevronDown className="h-3.5 w-3.5 text-[var(--text-muted)]" />
                )}
              </button>

              {showAdvanced ? (
                <div className="mt-3 grid grid-cols-1 gap-3 sm:grid-cols-3">
                  <div>
                    <label className="mb-1 block text-[11px] text-[var(--text-secondary)]">
                      Max Output Tokens
                    </label>
                    <input
                      type="number"
                      min={1}
                      value={selectedProvider.maxTokens}
                      onChange={(e) => updateSelected({ maxTokens: e.target.value })}
                      placeholder="8192"
                      className={`${inputClass} font-mono`}
                    />
                  </div>
                  <div>
                    <label className="mb-1 block text-[11px] text-[var(--text-secondary)]">
                      Context Window
                    </label>
                    <input
                      type="number"
                      min={1}
                      value={selectedProvider.contextWindow}
                      onChange={(e) => updateSelected({ contextWindow: e.target.value })}
                      placeholder="200000"
                      className={`${inputClass} font-mono`}
                    />
                  </div>
                  <div className="flex items-end pb-1.5">
                    <label className="flex cursor-pointer items-center gap-2 text-xs text-[var(--text-primary)]">
                      <input
                        type="checkbox"
                        checked={selectedProvider.imageInput}
                        onChange={(e) => updateSelected({ imageInput: e.target.checked })}
                      />
                      <span>Supports image input</span>
                    </label>
                  </div>
                </div>
              ) : null}
            </div>
          </div>
        )}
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
              onClick={() => snapshot && hydrate(snapshot, selectedProvider?.name)}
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
