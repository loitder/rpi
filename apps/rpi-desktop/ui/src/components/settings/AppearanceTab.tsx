import { Check, Monitor, Moon, Sun } from "lucide-react";
import type {
  AccentPreset,
  ContentWidthPreset,
  DarkThemePreset,
  FontSizePreset,
  LightThemePreset,
  ThemeMode,
} from "../../protocol/types";
import { useDesktopStore } from "../../store";
import {
  ACCENT_PRESETS,
  DARK_THEME_PRESETS,
  LIGHT_THEME_PRESETS,
  type ThemeSwatchMeta,
} from "../../theme";

function ThemePreviewCard({
  preset,
  selected,
  onSelect,
}: {
  preset: ThemeSwatchMeta;
  selected: boolean;
  onSelect: () => void;
}) {
  return (
    <button
      type="button"
      onClick={onSelect}
      className="group flex flex-col overflow-hidden rounded-2xl border text-left transition"
      style={{
        borderColor: selected ? "var(--accent)" : "var(--border-default)",
        backgroundColor: "var(--bg-surface)",
        boxShadow: selected ? "0 0 0 2px var(--accent-soft)" : "var(--shadow-xs)",
      }}
    >
      {/* Mini Workbench Preview */}
      <div
        className="flex h-20 w-full overflow-hidden border-b"
        style={{ borderColor: preset.border, backgroundColor: preset.canvas }}
      >
        <div
          className="flex w-12 shrink-0 flex-col gap-1.5 border-r p-2"
          style={{ backgroundColor: preset.sidebar, borderColor: preset.border }}
        >
          <div
            className="h-2 w-6 rounded-full opacity-75"
            style={{ backgroundColor: preset.text }}
          />
          <div
            className="h-1.5 w-8 rounded-full opacity-25"
            style={{ backgroundColor: preset.text }}
          />
          <div
            className="h-1.5 w-7 rounded-full opacity-20"
            style={{ backgroundColor: preset.text }}
          />
        </div>
        <div className="flex flex-1 flex-col justify-between p-2.5">
          <div className="space-y-1.5">
            <div
              className="ml-auto h-2.5 w-16 rounded-md opacity-15"
              style={{ backgroundColor: preset.text }}
            />
            <div
              className="h-1.5 w-24 rounded-full opacity-55"
              style={{ backgroundColor: preset.text }}
            />
            <div
              className="h-1.5 w-16 rounded-full opacity-30"
              style={{ backgroundColor: preset.text }}
            />
          </div>
          <div
            className="h-4 w-full rounded-md border"
            style={{ backgroundColor: preset.surface, borderColor: preset.border }}
          />
        </div>
      </div>

      {/* Caption */}
      <div className="flex items-center justify-between gap-2 px-3 py-2.5">
        <div className="min-w-0">
          <div className="text-xs font-semibold text-[var(--text-primary)]">{preset.label}</div>
          <div className="truncate text-[11px] text-[var(--text-muted)]">{preset.description}</div>
        </div>
        {selected ? (
          <span className="flex h-5 w-5 shrink-0 items-center justify-center rounded-full bg-[var(--accent)] text-[var(--accent-fg)]">
            <Check className="h-3 w-3" />
          </span>
        ) : null}
      </div>
    </button>
  );
}

export function AppearanceTab() {
  const prefs = useDesktopStore((s) => s.prefs);
  const updatePreferences = useDesktopStore((s) => s.updatePreferences);

  const themeMode: ThemeMode = prefs?.themeMode ?? "system";
  const lightTheme: LightThemePreset = prefs?.lightTheme ?? "paper";
  const darkTheme: DarkThemePreset = prefs?.darkTheme ?? "graphite";
  const accent: AccentPreset = prefs?.accent ?? "blue";
  const fontSize: FontSizePreset = prefs?.fontSize ?? "default";
  const contentWidth: ContentWidthPreset = prefs?.contentWidth ?? "standard";

  const modeOptions: Array<{ id: ThemeMode; label: string; icon: typeof Sun }> = [
    { id: "system", label: "System", icon: Monitor },
    { id: "light", label: "Light", icon: Sun },
    { id: "dark", label: "Dark", icon: Moon },
  ];

  const fontSizeOptions: Array<{ id: FontSizePreset; label: string; sample: string }> = [
    { id: "compact", label: "Compact", sample: "13.5px" },
    { id: "default", label: "Default", sample: "15px" },
    { id: "comfortable", label: "Comfortable", sample: "16px" },
  ];

  const widthOptions: Array<{ id: ContentWidthPreset; label: string; desc: string }> = [
    { id: "standard", label: "Standard", desc: "Focused 768px reading column" },
    { id: "wide", label: "Wide", desc: "Expanded 1024px column for wide diffs & tables" },
  ];

  return (
    <div className="space-y-6">
      <div>
        <h3 className="text-sm font-semibold text-[var(--text-primary)]">Appearance</h3>
        <p className="mt-0.5 text-xs text-[var(--text-secondary)]">
          Choose a low-glare palette, accent color, and typography scale. Saved locally to{" "}
          <code className="font-mono text-[11px]">desktop.json</code>.
        </p>
      </div>

      {/* Color Mode */}
      <section className="space-y-2.5">
        <div className="text-xs font-semibold text-[var(--text-primary)]">Color Mode</div>
        <div className="grid grid-cols-3 gap-2 rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)] p-1">
          {modeOptions.map((opt) => {
            const Icon = opt.icon;
            const active = themeMode === opt.id;
            return (
              <button
                key={opt.id}
                type="button"
                onClick={() => void updatePreferences({ themeMode: opt.id })}
                className={`inline-flex items-center justify-center gap-1.5 rounded-xl px-3 py-2 text-xs font-medium transition ${
                  active
                    ? "border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-[var(--text-primary)]"
                    : "text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
                }`}
                style={active ? { boxShadow: "var(--shadow-xs)" } : undefined}
              >
                <Icon className="h-3.5 w-3.5" />
                {opt.label}
              </button>
            );
          })}
        </div>
      </section>

      {/* Light Palettes */}
      <section className="space-y-2.5">
        <div className="flex items-center justify-between">
          <span className="text-xs font-semibold text-[var(--text-primary)]">Light Palette</span>
          <span className="text-[11px] text-[var(--text-muted)]">
            Used in Light mode &amp; daytime System mode
          </span>
        </div>
        <div className="grid grid-cols-2 gap-3">
          {LIGHT_THEME_PRESETS.map((preset) => (
            <ThemePreviewCard
              key={preset.id}
              preset={preset}
              selected={lightTheme === preset.id}
              onSelect={() => {
                const patch: { lightTheme: LightThemePreset; themeMode?: ThemeMode } = {
                  lightTheme: preset.id as LightThemePreset,
                };
                if (themeMode === "dark") {
                  patch.themeMode = "light";
                }
                void updatePreferences(patch);
              }}
            />
          ))}
        </div>
      </section>

      {/* Dark Palettes */}
      <section className="space-y-2.5">
        <div className="flex items-center justify-between">
          <span className="text-xs font-semibold text-[var(--text-primary)]">Dark Palette</span>
          <span className="text-[11px] text-[var(--text-muted)]">
            Soft charcoal &amp; slate — zero harsh pure black
          </span>
        </div>
        <div className="grid grid-cols-2 gap-3">
          {DARK_THEME_PRESETS.map((preset) => (
            <ThemePreviewCard
              key={preset.id}
              preset={preset}
              selected={darkTheme === preset.id}
              onSelect={() => {
                const patch: { darkTheme: DarkThemePreset; themeMode?: ThemeMode } = {
                  darkTheme: preset.id as DarkThemePreset,
                };
                if (themeMode === "light") {
                  patch.themeMode = "dark";
                }
                void updatePreferences(patch);
              }}
            />
          ))}
        </div>
      </section>

      {/* Accent Color */}
      <section className="space-y-2.5">
        <div className="text-xs font-semibold text-[var(--text-primary)]">Accent Color</div>
        <div className="flex flex-wrap gap-2">
          {ACCENT_PRESETS.map((item) => {
            const active = accent === item.id;
            return (
              <button
                key={item.id}
                type="button"
                onClick={() => void updatePreferences({ accent: item.id })}
                className="inline-flex items-center gap-2 rounded-xl border px-3 py-1.5 text-xs font-medium transition"
                style={{
                  borderColor: active ? "var(--accent)" : "var(--border-subtle)",
                  backgroundColor: active ? "var(--accent-soft)" : "var(--bg-surface)",
                  color: active ? "var(--accent-text)" : "var(--text-secondary)",
                }}
              >
                <span
                  className="h-3 w-3 rounded-full"
                  style={{ backgroundColor: item.swatch }}
                />
                {item.label}
              </button>
            );
          })}
        </div>
      </section>

      {/* Typography & Reading Width */}
      <section className="grid grid-cols-1 gap-4 sm:grid-cols-2">
        <div className="space-y-2">
          <div className="text-xs font-semibold text-[var(--text-primary)]">Text Size</div>
          <div className="grid grid-cols-3 gap-1.5 rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)] p-1">
            {fontSizeOptions.map((opt) => {
              const active = fontSize === opt.id;
              return (
                <button
                  key={opt.id}
                  type="button"
                  onClick={() => void updatePreferences({ fontSize: opt.id })}
                  className={`flex flex-col items-center rounded-xl px-2 py-1.5 text-xs transition ${
                    active
                      ? "border border-[var(--border-subtle)] bg-[var(--bg-surface)] font-semibold text-[var(--text-primary)]"
                      : "text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
                  }`}
                  style={active ? { boxShadow: "var(--shadow-xs)" } : undefined}
                >
                  <span>{opt.label}</span>
                  <span className="font-mono text-[10px] text-[var(--text-muted)]">
                    {opt.sample}
                  </span>
                </button>
              );
            })}
          </div>
        </div>

        <div className="space-y-2">
          <div className="text-xs font-semibold text-[var(--text-primary)]">Conversation Width</div>
          <div className="grid grid-cols-2 gap-1.5 rounded-2xl border border-[var(--border-subtle)] bg-[var(--bg-surface-subtle)] p-1">
            {widthOptions.map((opt) => {
              const active = contentWidth === opt.id;
              return (
                <button
                  key={opt.id}
                  type="button"
                  title={opt.desc}
                  onClick={() => void updatePreferences({ contentWidth: opt.id })}
                  className={`flex flex-col items-center rounded-xl px-2 py-1.5 text-xs transition ${
                    active
                      ? "border border-[var(--border-subtle)] bg-[var(--bg-surface)] font-semibold text-[var(--text-primary)]"
                      : "text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
                  }`}
                  style={active ? { boxShadow: "var(--shadow-xs)" } : undefined}
                >
                  <span>{opt.label}</span>
                  <span className="font-mono text-[10px] text-[var(--text-muted)]">
                    {opt.id === "wide" ? "1024px" : "768px"}
                  </span>
                </button>
              );
            })}
          </div>
        </div>
      </section>
    </div>
  );
}
