import React, { useEffect } from 'react';
import { createNativeStackNavigator } from '@react-navigation/native-stack';
import {
  createMaterialTopTabNavigator,
  type MaterialTopTabBarProps,
} from '@react-navigation/material-top-tabs';
import { View, TouchableOpacity, StyleSheet } from 'react-native';
import { useNavigation, useIsFocused } from '@react-navigation/native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import type {
  NativeStackNavigationOptions,
  NativeStackNavigationProp,
} from '@react-navigation/native-stack';

import { useSessionStatus, subscribeToLaunchScreen } from '../state/store';
import { useAppActive } from '../state/appState';
import { useTheme, useThemedStyles, type Theme, type ThemeColors } from '../theme';
import { CameraActiveContext } from './CameraActiveContext';

import { AuthScreen } from '../screens/AuthScreen';
import { CameraScreen } from '../screens/CameraScreen';
import { ChatListScreen } from '../screens/ChatListScreen';
import { ChatScreen } from '../screens/ChatScreen';
import { MediaPreviewScreen } from '../screens/MediaPreviewScreen';
import { SafetyNumberScreen } from '../screens/SafetyNumberScreen';
import { RecipientPickerScreen } from '../screens/RecipientPickerScreen';
import { MediaViewerScreen } from '../screens/MediaViewerScreen';
import { ProfileScreen } from '../screens/ProfileScreen';
import { AddFriendScreen } from '../screens/AddFriendScreen';
import { ScanFriendScreen } from '../screens/ScanFriendScreen';
import { DevicesScreen } from '../screens/DevicesScreen';
import { ScanLinkScreen } from '../screens/ScanLinkScreen';
import { CameraIcon, ChatIcon } from '../components/icons';

import type { RootStackParamList, MainTabParamList } from './types';

const RootStack = createNativeStackNavigator<RootStackParamList>();
const MainTab = createMaterialTopTabNavigator<MainTabParamList>();

/** Floats over the pager so the camera preview runs underneath it. */
function BottomTabBar({ state, navigation }: MaterialTopTabBarProps) {
  const { colors } = useTheme();
  const insets = useSafeAreaInsets();
  const onCamera = state.routes[state.index]?.name === 'Camera';
  const barDynamic = {
    paddingBottom: insets.bottom + 10,
    backgroundColor: onCamera ? 'rgba(0,0,0,0.58)' : colors.bg,
    borderTopColor: onCamera ? 'transparent' : colors.border,
  };
  return (
    <View style={[tabStyles.bar, barDynamic]}>
      {state.routes.map((route, i) => {
        const focused = state.index === i;
        const onPress = () => {
          const event = navigation.emit({
            type: 'tabPress',
            target: route.key,
            canPreventDefault: true,
          });
          if (!focused && !event.defaultPrevented) navigation.navigate(route.name);
        };
        const tint = focused ? colors.accent : colors.textDim;
        const Icon = route.name === 'Camera' ? CameraIcon : ChatIcon;
        return (
          <TouchableOpacity
            key={route.key}
            style={tabStyles.tab}
            onPress={onPress}
            accessibilityLabel={route.name}
          >
            <Icon size={27} color={tint} strokeWidth={focused ? 2.4 : 2} />
          </TouchableOpacity>
        );
      })}
    </View>
  );
}

function MainTabs() {
  const focused = useIsFocused();
  const appActive = useAppActive();

  return (
    <CameraActiveContext.Provider value={focused && appActive}>
      <MainTab.Navigator
        initialRouteName="Camera"
        tabBarPosition="bottom"
        tabBar={BottomTabBar}
        // Both stay mounted so the camera preview is live as it slides in.
        screenOptions={{ lazy: false, swipeEnabled: true }}
      >
        <MainTab.Screen name="Chats" component={ChatListScreen} />
        <MainTab.Screen name="Camera" component={CameraScreen} />
      </MainTab.Navigator>
    </CameraActiveContext.Provider>
  );
}

function SplashScreen() {
  const styles = useThemedStyles(createStyles);
  return <View style={styles.splash} />;
}

function headerOptions(title: string, colors: ThemeColors): NativeStackNavigationOptions {
  return {
    headerShown: true,
    headerStyle: { backgroundColor: colors.bg },
    headerTintColor: colors.accent,
    headerTitleStyle: { color: colors.text, fontWeight: '700' },
    gestureEnabled: true,
    fullScreenGestureEnabled: true,
    title,
  };
}

export function RootNavigator() {
  const { colors } = useTheme();
  const status = useSessionStatus();
  const signedIn = status === 'signedIn';
  const nav = useNavigation<NativeStackNavigationProp<RootStackParamList>>();

  // Notification taps: pulled once on cold start, and as an event while running.
  useEffect(() => {
    if (!signedIn) return;
    return subscribeToLaunchScreen(screen => {
      if (screen === 'chat') nav.navigate('MainTabs', { screen: 'Chats' });
    });
  }, [signedIn, nav]);

  return (
    <RootStack.Navigator
      screenOptions={{ headerShown: false, headerBackButtonDisplayMode: 'minimal' }}
    >
      {status === 'booting' ? (
        // Avoids flashing the auth screen at a signed-in user.
        <RootStack.Screen name="Splash" component={SplashScreen} />
      ) : !signedIn ? (
        <RootStack.Screen name="Auth" component={AuthScreen} />
      ) : (
        <>
          <RootStack.Screen name="MainTabs" component={MainTabs} />
          <RootStack.Screen
            name="Chat"
            component={ChatScreen}
            options={({ route }) => headerOptions(route.params.username, colors)}
          />
          <RootStack.Screen
            name="SafetyNumber"
            component={SafetyNumberScreen}
            options={headerOptions('Safety number', colors)}
          />
          <RootStack.Screen
            name="MediaPreview"
            component={MediaPreviewScreen}
            // No animation, so the captured frame seems to freeze in place.
            options={{ presentation: 'fullScreenModal', animation: 'none' }}
          />
          <RootStack.Screen
            name="RecipientPicker"
            component={RecipientPickerScreen}
            options={{ presentation: 'fullScreenModal' }}
          />
          <RootStack.Screen
            name="MediaViewer"
            component={MediaViewerScreen}
            options={{ presentation: 'fullScreenModal', animation: 'fade' }}
          />
          <RootStack.Screen
            name="Profile"
            component={ProfileScreen}
            options={headerOptions('Profile', colors)}
          />
          <RootStack.Screen
            name="AddFriend"
            component={AddFriendScreen}
            options={headerOptions('Add friend', colors)}
          />
          <RootStack.Screen
            name="ScanFriend"
            component={ScanFriendScreen}
            options={{ presentation: 'fullScreenModal', animation: 'slide_from_bottom' }}
          />
          <RootStack.Screen
            name="Devices"
            component={DevicesScreen}
            options={headerOptions('Devices', colors)}
          />
          <RootStack.Screen
            name="ScanLink"
            component={ScanLinkScreen}
            options={{ presentation: 'fullScreenModal', animation: 'slide_from_bottom' }}
          />
        </>
      )}
    </RootStack.Navigator>
  );
}

const tabStyles = StyleSheet.create({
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

const createStyles = ({ colors }: Theme) =>
  StyleSheet.create({
    splash: { flex: 1, backgroundColor: colors.bg },
  });
