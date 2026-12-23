import React from 'react';
import {
  ActivityIndicator,
  StyleSheet,
  Text,
  TouchableOpacity,
  type StyleProp,
  type TextStyle,
  type ViewStyle,
} from 'react-native';
import { useTheme } from '../../theme';

export type ButtonVariant = 'primary' | 'secondary' | 'danger' | 'ghost';
export type ButtonSize = 'md' | 'sm';

export interface ButtonProps {
  label: string;
  variant?: ButtonVariant;
  size?: ButtonSize;
  disabled?: boolean;
  loading?: boolean;
  onPress?: () => void;
  style?: StyleProp<ViewStyle>;
  textStyle?: StyleProp<TextStyle>;
  accessibilityLabel?: string;
}

export function Button({
  label,
  variant = 'primary',
  size = 'md',
  disabled = false,
  loading = false,
  onPress,
  style,
  textStyle,
  accessibilityLabel,
}: ButtonProps) {
  const { colors, radius } = useTheme();
  const isDisabled = disabled || loading;

  const containerVariant: ViewStyle =
    variant === 'primary'
      ? { backgroundColor: colors.accent }
      : variant === 'secondary'
        ? { backgroundColor: colors.surface, borderWidth: 1, borderColor: colors.border }
        : variant === 'danger'
          ? { borderWidth: 1, borderColor: colors.error }
          : { backgroundColor: 'transparent' };

  const textColor =
    variant === 'primary'
      ? colors.onAccent
      : variant === 'danger'
        ? colors.error
        : variant === 'ghost'
          ? colors.accentText
          : colors.text;

  const fontWeight: TextStyle['fontWeight'] =
    variant === 'primary' || variant === 'danger' ? '700' : '600';

  const sizeStyle: ViewStyle =
    size === 'sm'
      ? { borderRadius: radius.sm, paddingVertical: 8, paddingHorizontal: 14 }
      : { borderRadius: radius.md, paddingVertical: 14, paddingHorizontal: 20 };

  const textSize: TextStyle = { fontSize: size === 'sm' ? 13 : 16 };

  return (
    <TouchableOpacity
      style={[styles.base, sizeStyle, containerVariant, isDisabled && styles.disabled, style]}
      onPress={onPress}
      disabled={isDisabled}
      accessibilityRole="button"
      accessibilityLabel={accessibilityLabel ?? label}
    >
      {loading ? (
        <ActivityIndicator size="small" color={textColor} />
      ) : (
        <Text style={[{ color: textColor, fontWeight }, textSize, textStyle]}>{label}</Text>
      )}
    </TouchableOpacity>
  );
}

const styles = StyleSheet.create({
  base: {
    alignItems: 'center',
    justifyContent: 'center',
  },
  disabled: {
    opacity: 0.5,
  },
});
