import React, { useMemo } from 'react';
import { Animated, StyleSheet, TouchableOpacity } from 'react-native';
import { useNavigation } from '@react-navigation/native';
import type { NativeStackNavigationProp } from '@react-navigation/native-stack';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useSignedIn } from '../state/store';
import type { RootStackParamList } from '../navigation/types';
import { AddFriendIcon } from './icons';
import { Avatar } from './Avatar';
import { useTheme, useThemeSettings } from '../theme';

export const MAIN_HEADER_CONTENT_HEIGHT = 56;

interface MainHeaderOverlayProps {
  /** 0 = Chats, 1 = Camera. */
  scrollProgress: Animated.Value;
  onCamera: boolean;
}

export function MainHeaderOverlay({ scrollProgress, onCamera }: MainHeaderOverlayProps) {
  const { colors } = useTheme();
  const { resolvedMode } = useThemeSettings();
  const { me } = useSignedIn();
  const nav = useNavigation<NativeStackNavigationProp<RootStackParamList>>();
  const insets = useSafeAreaInsets();

  const backgroundColor = useMemo(
    () =>
      scrollProgress.interpolate({
        inputRange: [0, 1],
        outputRange: [colors.bg, 'rgba(0,0,0,0.32)'],
        extrapolate: 'clamp',
      }),
    [scrollProgress, colors.bg],
  );

  const titleColor = useMemo(
    () =>
      scrollProgress.interpolate({
        inputRange: [0, 1],
        outputRange: [colors.text, '#FFFFFF'],
        extrapolate: 'clamp',
      }),
    [scrollProgress, colors.text],
  );

  const addFriendColor = onCamera
    ? resolvedMode === 'dark'
      ? colors.accent
      : '#FFFFFF'
    : colors.accentText;

  return (
    <Animated.View
      pointerEvents="box-none"
      style={[
        s.host,
        {
          backgroundColor,
          height: insets.top + MAIN_HEADER_CONTENT_HEIGHT,
          paddingTop: insets.top,
        },
      ]}
    >
      <TouchableOpacity
        onPress={() => nav.navigate('Profile')}
        style={s.action}
        accessibilityLabel="Profile"
      >
        <Avatar name={me.username} size={32} />
      </TouchableOpacity>
      <Animated.Text style={[s.title, { color: titleColor }]} pointerEvents="none">
        obscura
      </Animated.Text>
      <TouchableOpacity
        onPress={() => nav.navigate('AddFriend')}
        style={s.action}
        accessibilityLabel="Add friend"
      >
        <AddFriendIcon size={24} color={addFriendColor} />
      </TouchableOpacity>
    </Animated.View>
  );
}

const s = StyleSheet.create({
  host: {
    position: 'absolute',
    top: 0,
    left: 0,
    right: 0,
    zIndex: 20,
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'space-between',
  },
  action: {
    width: 72,
    height: MAIN_HEADER_CONTENT_HEIGHT,
    alignItems: 'center',
    justifyContent: 'center',
  },
  title: { fontSize: 24, fontWeight: '700' },
});
