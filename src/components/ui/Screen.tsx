import React, { type ReactNode } from 'react';
import {
  KeyboardAvoidingView,
  Platform,
  ScrollView,
  StyleSheet,
  View,
  type StyleProp,
  type ViewStyle,
} from 'react-native';
import { SafeAreaView, useSafeAreaInsets, type Edge } from 'react-native-safe-area-context';
import { useTheme } from '../../theme';

export interface ScreenProps {
  children?: ReactNode;
  scroll?: boolean;
  keyboard?: boolean;
  padded?: boolean;
  safeArea?: boolean;
  edges?: readonly Edge[];
  keyboardVerticalOffset?: number;
  style?: StyleProp<ViewStyle>;
  contentContainerStyle?: StyleProp<ViewStyle>;
}

export function Screen({
  children,
  scroll = false,
  keyboard = false,
  padded = false,
  safeArea = false,
  edges,
  keyboardVerticalOffset,
  style,
  contentContainerStyle,
}: ScreenProps) {
  const { colors, spacing } = useTheme();
  const insets = useSafeAreaInsets();
  const bottomInsetStyle = !safeArea ? { paddingBottom: insets.bottom + 24 } : undefined;
  const padStyle = padded ? { padding: spacing.lg } : undefined;

  let body: ReactNode = children;

  if (scroll) {
    body = (
      <ScrollView
        style={styles.flex}
        contentContainerStyle={[padStyle, bottomInsetStyle, contentContainerStyle]}
        keyboardShouldPersistTaps="handled"
      >
        {children}
      </ScrollView>
    );
  }

  if (keyboard) {
    body = (
      <KeyboardAvoidingView
        style={styles.flex}
        behavior={Platform.OS === 'ios' ? 'padding' : 'height'}
        keyboardVerticalOffset={keyboardVerticalOffset}
      >
        {body}
      </KeyboardAvoidingView>
    );
  }

  const rootStyle: StyleProp<ViewStyle> = [
    styles.flex,
    { backgroundColor: colors.bg },
    !scroll && padStyle,
    !scroll && bottomInsetStyle,
    style,
  ];

  if (safeArea) {
    return (
      <SafeAreaView style={rootStyle} edges={edges}>
        {body}
      </SafeAreaView>
    );
  }

  return <View style={rootStyle}>{body}</View>;
}

const styles = StyleSheet.create({
  flex: { flex: 1 },
});
