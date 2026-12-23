import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Animated, StyleSheet, TouchableOpacity, View } from 'react-native';
import PagerView, {
  type PagerViewOnPageScrollEvent,
  type PagerViewOnPageSelectedEvent,
} from 'react-native-pager-view';
import { useIsFocused } from '@react-navigation/native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';

import { CameraControls, CameraPreview, useCameraController } from '../screens/CameraScreen';
import { ChatListScreen } from '../screens/ChatListScreen';
import { MainHeaderOverlay } from '../components/MainHeaderOverlay';
import { CameraIcon, ChatIcon } from '../components/icons';
import { useAppActive } from '../state/appState';
import { useTheme, useThemeSettings } from '../theme';
import { clamp } from '../utils/gesture';
import { CameraActiveContext } from './CameraActiveContext';
import type { RootStackScreenProps } from './types';

const CHATS_PAGE = 0;
const CAMERA_PAGE = 1;
type PageIndex = typeof CHATS_PAGE | typeof CAMERA_PAGE;

const TABS: readonly { index: PageIndex; name: 'Chats' | 'Camera' }[] = [
  { index: CHATS_PAGE, name: 'Chats' },
  { index: CAMERA_PAGE, name: 'Camera' },
];

interface BottomTabBarProps {
  activePage: PageIndex;
  scrollProgress: Animated.Value;
  onSelectPage: (index: PageIndex) => void;
}

/** Pinned above the pager; background and border interpolate continuously with horizontal swipe. */
function BottomTabBar({ activePage, scrollProgress, onSelectPage }: BottomTabBarProps) {
  const { colors } = useTheme();
  const { resolvedMode } = useThemeSettings();
  const insets = useSafeAreaInsets();
  const onCamera = activePage === CAMERA_PAGE;

  const backgroundColor = useMemo(
    () =>
      scrollProgress.interpolate({
        inputRange: [CHATS_PAGE, CAMERA_PAGE],
        outputRange: [colors.bg, 'rgba(0,0,0,0.58)'],
        extrapolate: 'clamp',
      }),
    [scrollProgress, colors.bg],
  );

  const borderTopColor = useMemo(
    () =>
      scrollProgress.interpolate({
        inputRange: [CHATS_PAGE, CAMERA_PAGE],
        outputRange: [colors.border, 'rgba(0,0,0,0)'],
        extrapolate: 'clamp',
      }),
    [scrollProgress, colors.border],
  );

  const activeTint = onCamera
    ? resolvedMode === 'dark'
      ? colors.accent
      : '#FFFFFF'
    : colors.accentText;
  const inactiveTint = onCamera ? 'rgba(255,255,255,0.65)' : colors.textDim;

  return (
    <Animated.View
      style={[
        styles.bar,
        {
          paddingBottom: insets.bottom + 10,
          backgroundColor,
          borderTopColor,
        },
      ]}
    >
      {TABS.map(tab => {
        const focused = activePage === tab.index;
        const tint = focused ? activeTint : inactiveTint;
        const Icon = tab.name === 'Camera' ? CameraIcon : ChatIcon;
        return (
          <TouchableOpacity
            key={tab.name}
            style={styles.tab}
            onPress={() => onSelectPage(tab.index)}
            accessibilityLabel={tab.name}
            accessibilityRole="tab"
            accessibilityState={{ selected: focused }}
          >
            <Icon size={27} color={tint} strokeWidth={focused ? 2.4 : 2} />
          </TouchableOpacity>
        );
      })}
    </Animated.View>
  );
}

/**
 * 3-layer Snapchat-style main navigation:
 * - Layer 0: Anchored live camera viewfinder underneath.
 * - Layer 1: Transparent PagerView with opaque Chats sheet (page 0) and Camera controls (page 1).
 * - Layer 2: Pinned MainHeaderOverlay and smoothly interpolated BottomTabBar.
 */
export function MainTabs({ route, navigation }: RootStackScreenProps<'MainTabs'>) {
  const { colors } = useTheme();
  const focused = useIsFocused();
  const appActive = useAppActive();
  const camera = useCameraController();

  const initialPage = useRef<PageIndex>(
    route.params?.screen === 'Chats' ? CHATS_PAGE : CAMERA_PAGE,
  ).current;
  const pagerRef = useRef<PagerView>(null);
  const scrollProgress = useRef(new Animated.Value(initialPage)).current;
  const [activePage, setActivePage] = useState<PageIndex>(initialPage);

  useEffect(() => {
    const target = route.params?.screen;
    if (target !== 'Chats' && target !== 'Camera') return;
    const targetPage: PageIndex = target === 'Chats' ? CHATS_PAGE : CAMERA_PAGE;
    pagerRef.current?.setPage(targetPage);
    navigation.setParams({ screen: undefined });
  }, [route.params, navigation]);

  const handlePageScroll = useCallback(
    (e: PagerViewOnPageScrollEvent) => {
      const { position, offset } = e.nativeEvent;
      scrollProgress.setValue(clamp(position + offset, CHATS_PAGE, CAMERA_PAGE));
    },
    [scrollProgress],
  );

  const handlePageSelected = useCallback(
    (e: PagerViewOnPageSelectedEvent) => {
      const next: PageIndex = e.nativeEvent.position === CHATS_PAGE ? CHATS_PAGE : CAMERA_PAGE;
      setActivePage(next);
      scrollProgress.setValue(next);
    },
    [scrollProgress],
  );

  const selectPage = useCallback((index: PageIndex) => {
    pagerRef.current?.setPage(index);
  }, []);

  return (
    <CameraActiveContext.Provider value={focused && appActive}>
      <View style={styles.root}>
        {/* Layer 0: Anchored live camera viewfinder */}
        <CameraPreview controller={camera} />

        {/* Layer 1: Horizontal pager sliding the Chats sheet over the viewfinder */}
        <PagerView
          ref={pagerRef}
          style={styles.pager}
          initialPage={initialPage}
          onPageScroll={handlePageScroll}
          onPageSelected={handlePageSelected}
        >
          <View
            key="chats"
            style={[
              styles.chatsPage,
              { backgroundColor: colors.bg, borderRightColor: colors.border },
            ]}
          >
            <ChatListScreen />
          </View>
          <View key="camera" style={styles.cameraPage}>
            <CameraControls controller={camera} />
          </View>
        </PagerView>

        {/* Layer 2: Pinned header and smoothly interpolated bottom tab bar */}
        <MainHeaderOverlay scrollProgress={scrollProgress} onCamera={activePage === CAMERA_PAGE} />
        <BottomTabBar
          activePage={activePage}
          scrollProgress={scrollProgress}
          onSelectPage={selectPage}
        />
      </View>
    </CameraActiveContext.Provider>
  );
}

const styles = StyleSheet.create({
  root: { flex: 1 },
  pager: { flex: 1, backgroundColor: 'transparent' },
  chatsPage: { flex: 1, borderRightWidth: StyleSheet.hairlineWidth },
  cameraPage: { flex: 1, backgroundColor: 'transparent' },
  bar: {
    position: 'absolute',
    left: 0,
    right: 0,
    bottom: 0,
    zIndex: 10,
    flexDirection: 'row',
    paddingTop: 10,
    borderTopWidth: StyleSheet.hairlineWidth,
  },
  tab: { flex: 1, alignItems: 'center' },
});
