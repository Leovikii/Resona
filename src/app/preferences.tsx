import { createContext, useContext, useEffect, useMemo, useState } from "react";
import type { PropsWithChildren } from "react";
import {
  createTheme,
  localStorageColorSchemeManager,
  MantineProvider,
  Modal,
  Tooltip,
  useMantineColorScheme,
} from "@mantine/core";
import "@mantine/core/styles.css";

import i18n, { loadSystemLanguages, resolveLocale } from "../shared/i18n";
import type { LocalePreference } from "../shared/i18n";
import type { CompressionPreset } from "../shared/model/compression";
import { syncCurrentWindowTheme } from "../shared/bridge/windowAppearance";
import {
  defaultDesktopLyricsPreferences,
  type DesktopLyricsPreferences,
  normalizeDesktopLyricsPreferences,
  parseNumberPreference,
} from "./preferenceValue";

interface PreferencesContextValue {
  locale: LocalePreference;
  setLocale: (value: LocalePreference) => void;
  desktopLyrics: DesktopLyricsPreferences;
  setDesktopLyrics: (value: Partial<DesktopLyricsPreferences>) => void;
  compression: CompressionPreferences;
  setCompression: (value: Partial<CompressionPreferences>) => void;
}

export interface CompressionPreferences {
  preset: CompressionPreset;
  deleteSource: boolean;
}

const defaultCompressionPreferences: CompressionPreferences = {
  preset: "balanced",
  deleteSource: true,
};

const PreferencesContext = createContext<PreferencesContextValue | null>(null);
const colorSchemeManager = localStorageColorSchemeManager({ key: "resona-color-scheme" });

const theme = createTheme({
  activeClassName: "resona-active",
  primaryColor: "violet",
  primaryShade: { light: 7, dark: 5 },
  colors: {
    violet: ["#f6efff", "#eadbff", "#e4cdff", "#ddc0ff", "#d5b3fb", "#cba6f7", "#a576ec", "#8839ef", "#7029d1", "#5b21b6"],
    green: ["#e8f8e3", "#d5f6cf", "#c6f3be", "#bbedb2", "#aeeaae", "#a6e3a1", "#40a02b", "#287523", "#22631d", "#194e17"],
    yellow: ["#fff8e8", "#fff3d9", "#fff0cc", "#ffebc0", "#fce6b6", "#f9e2af", "#df8e1d", "#925809", "#794708", "#603605"],
    dark: ["#cdd6f4", "#bac2de", "#a6adc8", "#9399b2", "#6c7086", "#45475a", "#313244", "#1e1e2e", "#181825", "#11111b"],
    gray: ["#e6e9ef", "#dce0e8", "#ccd0da", "#bcc0cc", "#acb0be", "#9ca0b0", "#7c7f93", "#6c6f85", "#5c5f77", "#4c4f69"],
  },
  autoContrast: true,
  luminanceThreshold: 0.3,
  defaultRadius: "sm",
  fontFamily: "system-ui, sans-serif",
  fontFamilyMonospace: "ui-monospace, monospace",
  headings: { fontFamily: "system-ui, sans-serif" },
  components: {
    Tooltip: Tooltip.extend({
      defaultProps: {
        openDelay: 400,
        closeDelay: 80,
        events: { hover: true, focus: true, touch: false },
        multiline: true,
        radius: "sm",
        classNames: { tooltip: "resona-tooltip" },
      },
    }),
    Modal: Modal.extend({
      defaultProps: {
        transitionProps: { duration: 180, transition: "pop" },
      },
    }),
  },
});

export function AppProvider({ children }: PropsWithChildren) {
  const [locale, setLocaleState] = useState<LocalePreference>(() =>
    readPreference("resona-locale", ["system", "zh-CN", "en"] as const, "system"),
  );
  const [desktopLyrics, setDesktopLyricsState] = useState<DesktopLyricsPreferences>(() =>
    readDesktopLyricsPreferences(),
  );
  const [compression, setCompressionState] = useState<CompressionPreferences>(() =>
    readCompressionPreferences(),
  );

  useEffect(() => {
    let disposed = false;
    const applyLocale = () => {
      const resolved = resolveLocale(locale);
      void i18n.changeLanguage(resolved);
      document.documentElement.lang = resolved;
    };
    applyLocale();
    if (locale !== "system") return;
    const onLanguageChange = () => {
      void loadSystemLanguages().then(() => { if (!disposed) applyLocale(); });
    };
    window.addEventListener("languagechange", onLanguageChange);
    return () => {
      disposed = true;
      window.removeEventListener("languagechange", onLanguageChange);
    };
  }, [locale]);

  useEffect(() => {
    const onStorage = (event: StorageEvent) => {
      if (event.key === "resona-locale") setLocaleState(readPreference("resona-locale", ["system", "zh-CN", "en"] as const, "system"));
      if (event.key?.startsWith("resona-desktop-lyrics-")) {
        setDesktopLyricsState(readDesktopLyricsPreferences());
      }
      if (event.key?.startsWith("resona-compression-")) {
        setCompressionState(readCompressionPreferences());
      }
    };
    window.addEventListener("storage", onStorage);
    return () => window.removeEventListener("storage", onStorage);
  }, []);

  const value = useMemo<PreferencesContextValue>(
    () => ({
      locale,
      setLocale: (next) => {
        writePreference("resona-locale", next);
        setLocaleState(next);
      },
      desktopLyrics,
      setDesktopLyrics: (next) => {
        const value = normalizeDesktopLyricsPreferences({ ...desktopLyrics, ...next });
        writePreference("resona-desktop-lyrics-font-size", String(value.fontSize));
        writePreference("resona-desktop-lyrics-enabled", String(value.enabled));
        writePreference("resona-desktop-lyrics-color", value.color);
        writePreference("resona-desktop-lyrics-text-opacity", String(value.textOpacity));
        writePreference("resona-desktop-lyrics-background-opacity", String(value.backgroundOpacity));
        setDesktopLyricsState(value);
      },
      compression,
      setCompression: (next) => {
        const value = { ...compression, ...next };
        writePreference("resona-compression-preset", value.preset);
        writePreference("resona-compression-delete-source", String(value.deleteSource));
        setCompressionState(value);
      },
    }),
    [compression, desktopLyrics, locale],
  );

  return (
    <MantineProvider
      colorSchemeManager={colorSchemeManager}
      defaultColorScheme="auto"
      theme={theme}
    >
      <WindowAppearanceSync />
      <PreferencesContext.Provider value={value}>{children}</PreferencesContext.Provider>
    </MantineProvider>
  );
}

function WindowAppearanceSync() {
  const { colorScheme } = useMantineColorScheme();

  useEffect(() => {
    void syncCurrentWindowTheme(colorScheme);
  }, [colorScheme]);

  return null;
}

export function usePreferences() {
  const value = useContext(PreferencesContext);
  if (!value) throw new Error("usePreferences must be used inside AppProvider");
  return value;
}

function readPreference<T extends string>(key: string, allowed: readonly T[], fallback: T): T {
  try {
    const value = localStorage.getItem(key);
    return value && allowed.includes(value as T) ? (value as T) : fallback;
  } catch (error) {
    console.warn(`Unable to read UI preference ${key}`, error);
    return fallback;
  }
}

function writePreference(key: string, value: string) {
  try {
    localStorage.setItem(key, value);
  } catch (error) {
    console.warn(`Unable to persist UI preference ${key}`, error);
  }
}

function readDesktopLyricsPreferences(): DesktopLyricsPreferences {
  return normalizeDesktopLyricsPreferences({
    enabled: readBooleanPreference("resona-desktop-lyrics-enabled", defaultDesktopLyricsPreferences.enabled),
    fontSize: readNumberPreference(
      "resona-desktop-lyrics-font-size",
      defaultDesktopLyricsPreferences.fontSize,
    ),
    color: readColorPreference(
      "resona-desktop-lyrics-color",
      defaultDesktopLyricsPreferences.color,
    ),
    textOpacity: readNumberPreference(
      "resona-desktop-lyrics-text-opacity",
      defaultDesktopLyricsPreferences.textOpacity,
    ),
    backgroundOpacity: readNumberPreference(
      "resona-desktop-lyrics-background-opacity",
      defaultDesktopLyricsPreferences.backgroundOpacity,
    ),
  });
}

function readCompressionPreferences(): CompressionPreferences {
  return {
    preset: readPreference(
      "resona-compression-preset",
      ["fast", "balanced", "smallest"] as const,
      defaultCompressionPreferences.preset,
    ),
    deleteSource: readBooleanPreference(
      "resona-compression-delete-source",
      defaultCompressionPreferences.deleteSource,
    ),
  };
}

function readBooleanPreference(key: string, fallback: boolean) {
  try {
    const value = localStorage.getItem(key);
    return value === null ? fallback : value === "true";
  } catch (error) {
    console.warn(`Unable to read UI preference ${key}`, error);
    return fallback;
  }
}

function readNumberPreference(key: string, fallback: number) {
  try {
    return parseNumberPreference(localStorage.getItem(key), fallback);
  } catch (error) {
    console.warn(`Unable to read UI preference ${key}`, error);
    return fallback;
  }
}

function readColorPreference(key: string, fallback: string) {
  try {
    return localStorage.getItem(key) ?? fallback;
  } catch (error) {
    console.warn(`Unable to read UI preference ${key}`, error);
    return fallback;
  }
}
