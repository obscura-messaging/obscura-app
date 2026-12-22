import React from 'react';
import { StyleSheet, Text, type StyleProp, type TextStyle } from 'react-native';
import { useTheme } from '../../theme';

export interface SectionHeaderProps {
  title: string;
  style?: StyleProp<TextStyle>;
}

export function SectionHeader({ title, style }: SectionHeaderProps) {
  const { colors, spacing, typography } = useTheme();
  const themedStyle = { color: colors.textDim, marginBottom: spacing.sm };

  return <Text style={[typography.section, styles.base, themedStyle, style]}>{title}</Text>;
}

const styles = StyleSheet.create({
  base: { marginTop: 20 },
});
