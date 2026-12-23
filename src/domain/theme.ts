/**
 * Pure semantic palette and theme derivation model (no React or React Native imports).
 */

export type Mode = 'light' | 'dark';

export type ThemeModePreference = 'system' | 'light' | 'dark';

export type PaletteName = 'Obscura' | 'Sunny' | 'Bubblegum' | 'Mint' | 'Grape' | 'Monochrome';

export interface ModeSeed {
  readonly bg: string;
  readonly text: string;
  /** Subtle tint mixed into `surface`, `surfaceMuted`, and `border`. */
  readonly tint: string;
  readonly accent: string;
  readonly onAccent: string;
  readonly accentText: string;
  readonly secondary: string;
}

export interface Palette {
  readonly name: PaletteName;
  /** Preview dot color in palette pickers, matching the palette's primary accent. */
  readonly swatch: string;
  readonly light: ModeSeed;
  readonly dark: ModeSeed;
}

export interface ThemeColors {
  readonly bg: string;
  readonly surface: string;
  /** Muted fills: pending avatars, disabled buttons, secondary borders. */
  readonly surfaceMuted: string;
  readonly accent: string;
  /** Accent-styled text readable on `bg` and `surface` in both light and dark modes. */
  readonly accentText: string;
  /** Text/icons on an accent background. */
  readonly onAccent: string;
  /** Secondary highlight color for future media/pix accents. */
  readonly secondary: string;
  readonly text: string;
  /** List previews, secondary labels. */
  readonly textSecondary: string;
  /** Hints, timestamps, captions, placeholders. */
  readonly textDim: string;
  /** Empty states, faint ids. */
  readonly textMuted: string;
  readonly border: string;
  // Semantic status/feedback — one value each, shared by toasts, dots, and states.
  readonly error: string;
  readonly success: string;
  readonly connected: string;
  readonly connecting: string;
  readonly disconnected: string;
}

export const DEFAULT_PALETTE: PaletteName = 'Obscura';
export const DEFAULT_MODE_PREFERENCE: ThemeModePreference = 'system';

export const PALETTES: readonly Palette[] = [
  {
    name: 'Obscura',
    swatch: '#FFFC00',
    dark: {
      bg: '#000000',
      text: '#FFFFFF',
      tint: '#FFFFFF',
      accent: '#FFFC00',
      onAccent: '#1A1400',
      accentText: '#FFFC00',
      secondary: '#FF4FA3',
    },
    light: {
      bg: '#FFFFFF',
      text: '#111111',
      tint: '#111111',
      accent: '#FFD21A',
      onAccent: '#1A1400',
      accentText: '#8A6100',
      secondary: '#DB2777',
    },
  },
  {
    name: 'Sunny',
    swatch: '#38BDF8',
    dark: {
      bg: '#0B1220',
      text: '#F0F6FC',
      tint: '#7DD3FC',
      accent: '#38BDF8',
      onAccent: '#082F49',
      accentText: '#38BDF8',
      secondary: '#FBBF24',
    },
    light: {
      bg: '#F4F9FD',
      text: '#0F172A',
      tint: '#0284C7',
      accent: '#0369A1',
      onAccent: '#FFFFFF',
      accentText: '#0369A1',
      secondary: '#D97706',
    },
  },
  {
    name: 'Bubblegum',
    swatch: '#F472B6',
    dark: {
      bg: '#170D19',
      text: '#FDF2F8',
      tint: '#F9A8D4',
      accent: '#F472B6',
      onAccent: '#3B0722',
      accentText: '#F472B6',
      secondary: '#A3E635',
    },
    light: {
      bg: '#FDF4F8',
      text: '#2A0E1E',
      tint: '#DB2777',
      accent: '#DB2777',
      onAccent: '#FFFFFF',
      accentText: '#BE185D',
      secondary: '#65A30D',
    },
  },
  {
    name: 'Mint',
    swatch: '#34D399',
    dark: {
      bg: '#0A1612',
      text: '#ECFDF5',
      tint: '#6EE7B7',
      accent: '#34D399',
      onAccent: '#022C22',
      accentText: '#34D399',
      secondary: '#FBBF24',
    },
    light: {
      bg: '#F2FBF7',
      text: '#06281E',
      tint: '#059669',
      accent: '#047857',
      onAccent: '#FFFFFF',
      accentText: '#047857',
      secondary: '#D97706',
    },
  },
  {
    name: 'Grape',
    swatch: '#A78BFA',
    dark: {
      bg: '#110E1C',
      text: '#F5F3FF',
      tint: '#C4B5FD',
      accent: '#A78BFA',
      onAccent: '#1E103C',
      accentText: '#A78BFA',
      secondary: '#F472B6',
    },
    light: {
      bg: '#F6F4FE',
      text: '#1E1136',
      tint: '#7C3AED',
      accent: '#7C3AED',
      onAccent: '#FFFFFF',
      accentText: '#6D28D9',
      secondary: '#DB2777',
    },
  },
  {
    name: 'Monochrome',
    swatch: '#FFFFFF',
    dark: {
      bg: '#000000',
      text: '#FFFFFF',
      tint: '#FFFFFF',
      accent: '#FFFFFF',
      onAccent: '#000000',
      accentText: '#FFFFFF',
      secondary: '#D4D4D8',
    },
    light: {
      bg: '#FFFFFF',
      text: '#000000',
      tint: '#000000',
      accent: '#000000',
      onAccent: '#FFFFFF',
      accentText: '#000000',
      secondary: '#52525B',
    },
  },
];

const PALETTE_NAMES = new Set<string>(PALETTES.map(p => p.name));
const MODE_PREFERENCES = new Set<string>(['system', 'light', 'dark']);

export function isPaletteName(value: unknown): value is PaletteName {
  return typeof value === 'string' && PALETTE_NAMES.has(value);
}

export function isThemeModePreference(value: unknown): value is ThemeModePreference {
  return typeof value === 'string' && MODE_PREFERENCES.has(value);
}

export function resolveMode(
  pref: ThemeModePreference,
  systemScheme: Mode | null | undefined,
): Mode {
  if (pref === 'light' || pref === 'dark') {
    return pref;
  }
  return systemScheme === 'light' ? 'light' : 'dark';
}

const channels = (hex: string): [number, number, number] => {
  const m = /^#([0-9a-f]{6})$/i.exec(hex);
  if (!m) {
    throw new Error(`domain/theme: expected #RRGGBB, got ${hex}`);
  }
  const h = m[1];
  return [parseInt(h.slice(0, 2), 16), parseInt(h.slice(2, 4), 16), parseInt(h.slice(4, 6), 16)];
};

const toHex = (c: number) => Math.round(c).toString(16).padStart(2, '0').toUpperCase();

/** CSS `color-mix(in srgb, a percentA%, b)`. */
export function mixHex(a: string, percentA: number, b: string): string {
  const w = percentA / 100;
  const ca = channels(a);
  const cb = channels(b);
  return `#${ca.map((v, i) => toHex(v * w + cb[i] * (1 - w))).join('')}`;
}

/** CSS `color-mix(in srgb, color percent%, transparent)` as `#RRGGBBAA`. */
export function withAlpha(color: string, percent: number): string {
  channels(color);
  return `${color.toUpperCase()}${toHex((percent / 100) * 255)}`;
}

export function resolveTheme(paletteName: PaletteName, mode: Mode): ThemeColors {
  const p = PALETTES.find(x => x.name === paletteName);
  if (!p) {
    throw new Error(`domain/theme: unknown palette ${paletteName}`);
  }
  const dark = mode === 'dark';
  const seed = p[mode];
  return {
    bg: seed.bg,
    surface: mixHex(seed.tint, dark ? 8 : 6, seed.bg),
    surfaceMuted: mixHex(seed.tint, dark ? 15 : 12, seed.bg),
    accent: seed.accent,
    accentText: seed.accentText,
    onAccent: seed.onAccent,
    secondary: seed.secondary,
    text: seed.text,
    textSecondary: mixHex(seed.text, 78, seed.bg),
    textDim: mixHex(seed.text, 55, seed.bg),
    textMuted: mixHex(seed.text, 38, seed.bg),
    border: mixHex(seed.tint, dark ? 16 : 15, seed.bg),
    error: dark ? '#EF4444' : '#DC2626',
    success: dark ? '#22C55E' : '#16A34A',
    connected: dark ? '#22C55E' : '#16A34A',
    connecting: dark ? '#FBBF24' : '#D97706',
    disconnected: dark ? '#EF4444' : '#DC2626',
  };
}
