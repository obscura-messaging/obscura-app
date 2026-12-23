import {
  createContext,
  createElement,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from 'react';
import {
  StyleSheet,
  useColorScheme,
  type ImageStyle,
  type TextStyle,
  type ViewStyle,
} from 'react-native';
import {
  DEFAULT_MODE_PREFERENCE,
  DEFAULT_PALETTE,
  mixHex,
  resolveMode,
  resolveTheme,
  type Mode,
  type PaletteName,
  type ResolvedTheme,
  type ThemeModePreference,
} from '../domain/theme';
import { loadThemePreferences, saveThemeMode, saveThemePalette } from '../state/preferences';

export interface ThemeColors {
  readonly bg: string;
  readonly surface: string;
  /** Muted fills: pending avatars, disabled buttons, secondary borders. */
  readonly surfaceMuted: string;
  readonly accent: string;
  /** Accent-styled text readable on `bg` and `surface` in both light and dark modes. */
  readonly accentText: string;
  /** Text/icons on an accent (yellow) background. */
  readonly onAccent: string;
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

export interface ThemeSpacing {
  readonly xs: number;
  readonly sm: number;
  readonly md: number;
  readonly lg: number;
  readonly xl: number;
  readonly xxl: number;
}

export interface ThemeRadius {
  readonly sm: number;
  readonly md: number;
  readonly lg: number;
  readonly pill: number;
}

export interface ThemeTypography {
  readonly title: TextStyle;
  readonly heading: TextStyle;
  readonly body: TextStyle;
  readonly label: TextStyle;
  readonly caption: TextStyle;
  readonly section: TextStyle;
}

export interface Theme {
  readonly colors: ThemeColors;
  readonly spacing: ThemeSpacing;
  readonly radius: ThemeRadius;
  readonly typography: ThemeTypography;
}

const baseSpacing: ThemeSpacing = {
  xs: 4,
  sm: 8,
  md: 12,
  lg: 16,
  xl: 24,
  xxl: 32,
};

const baseRadius: ThemeRadius = {
  sm: 10,
  md: 12,
  lg: 20,
  pill: 999,
};

const baseTypography: ThemeTypography = {
  title: { fontSize: 22, fontWeight: '700' },
  heading: { fontSize: 18, fontWeight: '700' },
  body: { fontSize: 16, fontWeight: '400' },
  label: { fontSize: 14, fontWeight: '600' },
  caption: { fontSize: 13, fontWeight: '400' },
  section: {
    fontSize: 12,
    fontWeight: '700',
    textTransform: 'uppercase',
    letterSpacing: 0.6,
  },
};

export function colorsFromResolved(resolved: ResolvedTheme): ThemeColors {
  const dark = resolved.mode === 'dark';
  return {
    bg: resolved.paper,
    surface: mixHex(resolved.ink, dark ? 8 : 5, resolved.paper),
    surfaceMuted: mixHex(resolved.ink, dark ? 16 : 12, resolved.paper),
    accent: resolved.yellow,
    accentText: dark ? resolved.yellow : resolved.ink,
    onAccent: resolved.sunInk,
    text: resolved.ink,
    textSecondary: resolved.inkSoft,
    textDim: resolved.muted,
    textMuted: mixHex(resolved.ink, 34, resolved.paper),
    border: mixHex(resolved.ink, dark ? 14 : 12, resolved.paper),
    error: dark ? '#ef4444' : '#dc2626',
    success: dark ? '#22c55e' : '#16a34a',
    connected: dark ? '#22c55e' : '#16a34a',
    connecting: dark ? '#fbbf24' : '#d97706',
    disconnected: dark ? '#ef4444' : '#dc2626',
  };
}

export function themeFromResolved(resolved: ResolvedTheme): Theme {
  return {
    colors: colorsFromResolved(resolved),
    spacing: baseSpacing,
    radius: baseRadius,
    typography: baseTypography,
  };
}

export const darkTheme: Theme = themeFromResolved(resolveTheme(DEFAULT_PALETTE, 'dark'));

export const colors = darkTheme.colors;
export const spacing = darkTheme.spacing;
export const radius = darkTheme.radius;
export const typography = darkTheme.typography;

export interface ThemeSettings {
  readonly palette: PaletteName;
  readonly modePreference: ThemeModePreference;
  readonly resolvedMode: Mode;
  readonly setPalette: (palette: PaletteName) => void;
  readonly setModePreference: (mode: ThemeModePreference) => void;
}

const defaultSettings: ThemeSettings = {
  palette: DEFAULT_PALETTE,
  modePreference: DEFAULT_MODE_PREFERENCE,
  resolvedMode: 'dark',
  setPalette: () => {},
  setModePreference: () => {},
};

const ThemeContext = createContext<Theme>(darkTheme);
const ThemeSettingsContext = createContext<ThemeSettings>(defaultSettings);

export interface ThemeProviderProps {
  theme?: Theme;
  children: ReactNode;
}

export function ThemeProvider({ theme, children }: ThemeProviderProps) {
  const systemScheme = useColorScheme();
  const [palette, setPaletteState] = useState<PaletteName>(DEFAULT_PALETTE);
  const [modePreference, setModePreferenceState] =
    useState<ThemeModePreference>(DEFAULT_MODE_PREFERENCE);
  const userMutatedRef = useRef(false);

  useEffect(() => {
    let cancelled = false;
    loadThemePreferences().then(prefs => {
      if (cancelled || userMutatedRef.current) return;
      setPaletteState(prefs.palette);
      setModePreferenceState(prefs.modePreference);
    });
    return () => {
      cancelled = true;
    };
  }, []);

  const setPalette = useCallback((next: PaletteName) => {
    userMutatedRef.current = true;
    setPaletteState(next);
    saveThemePalette(next);
  }, []);

  const setModePreference = useCallback((next: ThemeModePreference) => {
    userMutatedRef.current = true;
    setModePreferenceState(next);
    saveThemeMode(next);
  }, []);

  const resolvedMode = resolveMode(modePreference, systemScheme);

  const activeTheme = useMemo(
    () => theme ?? themeFromResolved(resolveTheme(palette, resolvedMode)),
    [theme, palette, resolvedMode],
  );

  const settings = useMemo<ThemeSettings>(
    () => ({ palette, modePreference, resolvedMode, setPalette, setModePreference }),
    [palette, modePreference, resolvedMode, setPalette, setModePreference],
  );

  return createElement(
    ThemeSettingsContext.Provider,
    { value: settings },
    createElement(ThemeContext.Provider, { value: activeTheme }, children),
  );
}

export function useTheme(): Theme {
  return useContext(ThemeContext);
}

export function useThemeSettings(): ThemeSettings {
  return useContext(ThemeSettingsContext);
}

type NamedStyles<T> = { readonly [P in keyof T]: ViewStyle | TextStyle | ImageStyle };

export function useThemedStyles<T extends NamedStyles<T>>(
  factory: (theme: Theme) => T,
): Readonly<T> {
  const theme = useTheme();
  return useMemo(() => StyleSheet.create(factory(theme)), [factory, theme]);
}
