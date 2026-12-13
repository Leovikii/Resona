export function parseNumberPreference(value: string | null, fallback: number): number {
  if (value === null || value.trim() === "") return fallback;
  const parsed = Number(value);
  return Number.isFinite(parsed) ? parsed : fallback;
}

export function normalizeSteppedPreference(
  value: number,
  min: number,
  max: number,
  step: number,
  fallback: number,
): number {
  if (!Number.isFinite(value) || step <= 0) return fallback;
  const clamped = Math.min(max, Math.max(min, value));
  return Math.min(max, Math.max(min, min + Math.round((clamped - min) / step) * step));
}

export interface DesktopLyricsPreferences {
  enabled: boolean;
  fontSize: number;
  color: string;
  textOpacity: number;
  backgroundOpacity: number;
}

export const lyricsColors = {
  violet: "#cba6f7",
  pink: "#f5c2e7",
  yellow: "#f9e2af",
  blue: "#89b4fa",
  white: "#ffffff",
} as const;

export const lyricsFontSizes = [20, 25, 30, 35, 40, 45, 50, 55, 60];
export const lyricsTextOpacities = [20, 40, 60, 80, 100];
export const lyricsBackgroundOpacities = [0, ...lyricsTextOpacities];

export const defaultDesktopLyricsPreferences: DesktopLyricsPreferences = {
  enabled: false,
  fontSize: 40,
  color: lyricsColors.violet,
  textOpacity: 100,
  backgroundOpacity: 20,
};

export function normalizeDesktopLyricsPreferences(value: DesktopLyricsPreferences): DesktopLyricsPreferences {
  const defaults = defaultDesktopLyricsPreferences;
  const color = value.color.toLowerCase();
  return {
    enabled: Boolean(value.enabled),
    fontSize: normalizeSteppedPreference(value.fontSize, 20, 60, 5, defaults.fontSize),
    color: Object.values(lyricsColors).find((preset) => preset === color) ?? defaults.color,
    textOpacity: normalizeSteppedPreference(value.textOpacity, 20, 100, 20, defaults.textOpacity),
    backgroundOpacity: normalizeSteppedPreference(value.backgroundOpacity, 0, 100, 20, defaults.backgroundOpacity),
  };
}
