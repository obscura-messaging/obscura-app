import { createContext, createElement, useContext, useMemo, type ReactNode } from 'react';
import { StyleSheet, type ImageStyle, type TextStyle, type ViewStyle } from 'react-native';

export interface ThemeColors {
  readonly bg: string;
  readonly surface: string;
  /** Muted fills: pending avatars, disabled buttons, secondary borders. */
  readonly surfaceMuted: string;
  readonly accent: string;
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

export const darkTheme: Theme = {
  colors: {
    bg: '#000',
    surface: '#1a1a1a',
    surfaceMuted: '#333',
    accent: '#FFFC00',
    onAccent: '#000',
    text: '#fff',
    textSecondary: '#999',
    textDim: '#666',
    textMuted: '#444',
    border: '#222',
    error: '#ef4444',
    success: '#22c55e',
    connected: '#22c55e',
    connecting: '#fbbf24',
    disconnected: '#ef4444',
  },
  spacing: {
    xs: 4,
    sm: 8,
    md: 12,
    lg: 16,
    xl: 24,
    xxl: 32,
  },
  radius: {
    sm: 10,
    md: 12,
    lg: 20,
    pill: 999,
  },
  typography: {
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
  },
};

export const colors = darkTheme.colors;
export const spacing = darkTheme.spacing;
export const radius = darkTheme.radius;
export const typography = darkTheme.typography;

const ThemeContext = createContext<Theme>(darkTheme);

export interface ThemeProviderProps {
  theme?: Theme;
  children: ReactNode;
}

export function ThemeProvider({ theme = darkTheme, children }: ThemeProviderProps) {
  return createElement(ThemeContext.Provider, { value: theme }, children);
}

export function useTheme(): Theme {
  return useContext(ThemeContext);
}

type NamedStyles<T> = { readonly [P in keyof T]: ViewStyle | TextStyle | ImageStyle };

export function useThemedStyles<T extends NamedStyles<T>>(
  factory: (theme: Theme) => T,
): Readonly<T> {
  const theme = useTheme();
  return useMemo(() => StyleSheet.create(factory(theme)), [factory, theme]);
}
