import React from 'react';
import { StyleSheet, TextInput, type TextInputProps } from 'react-native';
import { useTheme } from '../../theme';

export type InputProps = TextInputProps;

export function Input({ style, placeholderTextColor, editable, ...props }: InputProps) {
  const { colors, radius, spacing } = useTheme();
  const isDisabled = editable === false;

  return (
    <TextInput
      placeholderTextColor={placeholderTextColor ?? colors.textDim}
      editable={editable}
      style={[
        styles.base,
        {
          backgroundColor: colors.surface,
          borderRadius: radius.md,
          color: colors.text,
          borderColor: colors.border,
          marginBottom: spacing.md,
        },
        isDisabled && styles.disabled,
        style,
      ]}
      {...props}
    />
  );
}

const styles = StyleSheet.create({
  base: {
    paddingHorizontal: 14,
    paddingVertical: 13,
    fontSize: 16,
    borderWidth: 1,
  },
  disabled: {
    opacity: 0.5,
  },
});
