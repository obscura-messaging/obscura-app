import React, { type ReactNode } from 'react';
import { Platform } from 'react-native';
import { FullWindowOverlay } from 'react-native-screens';

/** Draws over every screen. iOS presents modal screens above the app's root view, so it needs an overlay of its own. */
export function AboveScreens({ children }: { children: ReactNode }) {
  if (Platform.OS !== 'ios') return children;
  return (
    // Otherwise VoiceOver could reach nothing beneath it.
    <FullWindowOverlay unstable_accessibilityContainerViewIsModal={false}>
      {children}
    </FullWindowOverlay>
  );
}
