import React from 'react';
import { NavigationContainer } from '@react-navigation/native';
import { SafeAreaProvider } from 'react-native-safe-area-context';
import { StatusBar } from 'react-native';

import { ObscuraBootstrap } from './src/state/session';
import { RootNavigator } from './src/navigation/RootNavigator';
import { AboveScreens } from './src/components/AboveScreens';
import { ToastHost } from './src/components/Toast';
import { ConnectionBanner } from './src/components/ConnectionBanner';
import { ThemeProvider, useTheme, useThemeSettings } from './src/theme';

function AppShell() {
  const theme = useTheme();
  const { resolvedMode } = useThemeSettings();

  return (
    <SafeAreaProvider>
      <ObscuraBootstrap />
      <NavigationContainer
        theme={{
          dark: resolvedMode === 'dark',
          colors: {
            primary: theme.colors.accent,
            background: theme.colors.bg,
            card: theme.colors.bg,
            text: theme.colors.text,
            border: theme.colors.border,
            notification: theme.colors.accent,
          },
          fonts: {
            regular: { fontFamily: 'System', fontWeight: '400' },
            medium: { fontFamily: 'System', fontWeight: '500' },
            bold: { fontFamily: 'System', fontWeight: '700' },
            heavy: { fontFamily: 'System', fontWeight: '900' },
          },
        }}
      >
        <StatusBar barStyle={resolvedMode === 'light' ? 'dark-content' : 'light-content'} />
        <RootNavigator />
      </NavigationContainer>
      <AboveScreens>
        <ConnectionBanner />
        <ToastHost />
      </AboveScreens>
    </SafeAreaProvider>
  );
}

export default function App() {
  return (
    <ThemeProvider>
      <AppShell />
    </ThemeProvider>
  );
}
