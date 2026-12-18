import { useEffect } from "react";
import type {
  AccentPreset,
  DarkThemePreset,
  DesktopPreferences,
  FontSizePreset,
  LightThemePreset,
  ThemeMode,
} from "./protocol/types";

export type ResolvedThemeId = LightThemePreset | DarkThemePreset;

const THEME_CACHE_KEY = "rpi-desktop-theme-cache-v1";

interface CachedThemeState {
  themeMode: ThemeMode;
  lightTheme: LightThemePreset;
  darkTheme: DarkThemePreset;
  accent: AccentPreset;
  fontSize: FontSizePreset;
}

export function resolveActiveTheme(
  mode: ThemeMode,
  lightTheme: LightThemePreset,
  darkTheme: DarkThemePreset,
  systemPrefersDark: boolean
): { themeId: ResolvedThemeId; colorScheme: "light" | "dark" } {
  const isDark = mode === "dark" || (mode === "system" && systemPrefersDark);
  if (isDark) {
    return { themeId: darkTheme, colorScheme: "dark" };
  }
  return { themeId: lightTheme, colorScheme: "light" };
}

export function applyThemeToDocument(state: CachedThemeState): void {
  if (typeof window === "undefined" || typeof document === "undefined") return;
  const media = window.matchMedia?.("(prefers-color-scheme: dark)");
  const prefersDark = Boolean(media?.matches);
  const { themeId, colorScheme } = resolveActiveTheme(
    state.themeMode,
    state.lightTheme,
    state.darkTheme,
    prefersDark
  );

  const root = document.documentElement;
  root.dataset.theme = themeId;
  root.dataset.colorScheme = colorScheme;
  root.dataset.accent = state.accent;
  root.dataset.fontSize = state.fontSize;
  root.style.colorScheme = colorScheme;

  try {
    window.localStorage.setItem(THEME_CACHE_KEY, JSON.stringify(state));
  } catch {
    // Ignore restricted storage errors.
  }
}

export function applyInitialThemeFromCache(): void {
  if (typeof window === "undefined") return;
  let state: CachedThemeState = {
    themeMode: "system",
    lightTheme: "paper",
    darkTheme: "graphite",
    accent: "blue",
    fontSize: "default",
  };
  try {
    const raw = window.localStorage.getItem(THEME_CACHE_KEY);
    if (raw) {
      const parsed = JSON.parse(raw) as Partial<CachedThemeState>;
      state = {
        themeMode: parsed.themeMode ?? state.themeMode,
        lightTheme: parsed.lightTheme ?? state.lightTheme,
        darkTheme: parsed.darkTheme ?? state.darkTheme,
        accent: parsed.accent ?? state.accent,
        fontSize: parsed.fontSize ?? state.fontSize,
      };
    }
  } catch {
    // Fallback to defaults.
  }
  applyThemeToDocument(state);
}

export function useThemeSync(prefs: DesktopPreferences | null): void {
  const themeMode = prefs?.themeMode ?? "system";
  const lightTheme = prefs?.lightTheme ?? "paper";
  const darkTheme = prefs?.darkTheme ?? "graphite";
  const accent = prefs?.accent ?? "blue";
  const fontSize = prefs?.fontSize ?? "default";

  useEffect(() => {
    const state: CachedThemeState = { themeMode, lightTheme, darkTheme, accent, fontSize };
    applyThemeToDocument(state);

    if (themeMode !== "system" || typeof window === "undefined" || !window.matchMedia) {
      return;
    }
    const media = window.matchMedia("(prefers-color-scheme: dark)");
    const listener = () => applyThemeToDocument(state);
    media.addEventListener("change", listener);
    return () => media.removeEventListener("change", listener);
  }, [themeMode, lightTheme, darkTheme, accent, fontSize]);
}

export interface ThemeSwatchMeta {
  id: ResolvedThemeId;
  label: string;
  description: string;
  scheme: "light" | "dark";
  sidebar: string;
  canvas: string;
  surface: string;
  text: string;
  border: string;
}

export const LIGHT_THEME_PRESETS: ThemeSwatchMeta[] = [
  {
    id: "paper",
    label: "Warm Paper",
    description: "Soft editorial warm off-white, easy on the eyes",
    scheme: "light",
    sidebar: "#F2F0EB",
    canvas: "#FAF9F6",
    surface: "#FFFFFF",
    text: "#1C1917",
    border: "#E5E2D9",
  },
  {
    id: "clean",
    label: "Clean Light",
    description: "Crisp neutral studio light with clear contrast",
    scheme: "light",
    sidebar: "#F4F5F7",
    canvas: "#FFFFFF",
    surface: "#FFFFFF",
    text: "#111827",
    border: "#E5E7EB",
  },
];

export const DARK_THEME_PRESETS: ThemeSwatchMeta[] = [
  {
    id: "graphite",
    label: "Soft Graphite",
    description: "Low-glare charcoal gray, comfortable for long sessions",
    scheme: "dark",
    sidebar: "#181A1F",
    canvas: "#202329",
    surface: "#282C34",
    text: "#EAECEF",
    border: "#343944",
  },
  {
    id: "slate",
    label: "Dusk Slate",
    description: "Calm cool blue-slate dark palette",
    scheme: "dark",
    sidebar: "#151B24",
    canvas: "#1C2330",
    surface: "#232C3C",
    text: "#E6ECF5",
    border: "#323E53",
  },
];

export const ACCENT_PRESETS: Array<{ id: AccentPreset; label: string; swatch: string }> = [
  { id: "blue", label: "Blue", swatch: "#3B82F6" },
  { id: "indigo", label: "Indigo", swatch: "#6366F1" },
  { id: "emerald", label: "Emerald", swatch: "#10B981" },
  { id: "amber", label: "Amber", swatch: "#D97706" },
  { id: "rose", label: "Rose", swatch: "#E11D48" },
  { id: "neutral", label: "Graphite", swatch: "#64748B" },
];
