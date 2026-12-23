import React from 'react';
import {
  StyleSheet,
  Text,
  TouchableOpacity,
  View,
  type StyleProp,
  type ViewStyle,
} from 'react-native';
import { useTheme } from '../../theme';

export interface PillOption<T extends string | number> {
  readonly label: string;
  readonly value: T;
}

export type PillSelectorVariant = 'pills' | 'segmented';

export interface PillSelectorProps<T extends string | number> {
  options: readonly PillOption<T>[];
  value: T;
  onChange: (value: T) => void;
  variant?: PillSelectorVariant;
  style?: StyleProp<ViewStyle>;
}

export function PillSelector<T extends string | number>({
  options,
  value,
  onChange,
  variant = 'pills',
  style,
}: PillSelectorProps<T>) {
  const { colors, spacing, radius } = useTheme();
  const isSegmented = variant === 'segmented';

  const containerStyle: ViewStyle = isSegmented
    ? {
        borderRadius: radius.lg,
        overflow: 'hidden',
        backgroundColor: 'rgba(0,0,0,0.5)',
      }
    : {
        justifyContent: 'center',
        gap: spacing.sm,
      };

  return (
    <View style={[styles.row, containerStyle, style]}>
      {options.map(opt => {
        const active = opt.value === value;
        const itemStyle: ViewStyle = isSegmented
          ? {
              paddingHorizontal: 14,
              height: 40,
              backgroundColor: active ? colors.accent : 'transparent',
            }
          : {
              paddingHorizontal: spacing.lg,
              paddingVertical: spacing.sm,
              borderRadius: 16,
              backgroundColor: active ? colors.accent : colors.surface,
              borderWidth: 1,
              borderColor: active ? colors.accent : colors.border,
            };

        return (
          <TouchableOpacity
            key={String(opt.value)}
            style={[styles.item, itemStyle]}
            onPress={() => onChange(opt.value)}
            accessibilityRole="button"
            accessibilityState={{ selected: active }}
          >
            <Text
              style={[
                isSegmented ? styles.segText : styles.pillText,
                { color: active ? colors.onAccent : isSegmented ? '#FFFFFF' : colors.text },
              ]}
            >
              {opt.label}
            </Text>
          </TouchableOpacity>
        );
      })}
    </View>
  );
}

const styles = StyleSheet.create({
  row: {
    flexDirection: 'row',
  },
  item: {
    justifyContent: 'center',
    alignItems: 'center',
  },
  pillText: {
    fontSize: 13,
    fontWeight: '600',
  },
  segText: {
    fontSize: 13,
    fontWeight: '700',
  },
});
