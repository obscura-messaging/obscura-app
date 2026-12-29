import React, { useEffect } from 'react';
import { createNativeStackNavigator } from '@react-navigation/native-stack';
import { View, StyleSheet } from 'react-native';
import { useNavigation } from '@react-navigation/native';
import type {
  NativeStackNavigationOptions,
  NativeStackNavigationProp,
} from '@react-navigation/native-stack';

import { subscribeToLaunchScreen } from '../state/host';
import { useSessionStatus } from '../state/store';
import { useTheme, useThemedStyles, type Theme, type ThemeColors } from '../theme';
import { MainTabs } from './MainTabs';

import { AuthScreen } from '../screens/AuthScreen';
import { ChatScreen } from '../screens/ChatScreen';
import { MediaPreviewScreen } from '../screens/MediaPreviewScreen';
import { FriendScreen } from '../screens/FriendScreen';
import { SafetyNumberScreen } from '../screens/SafetyNumberScreen';
import { RecipientPickerScreen } from '../screens/RecipientPickerScreen';
import { MediaViewerScreen } from '../screens/MediaViewerScreen';
import { ProfileScreen } from '../screens/ProfileScreen';
import { AddFriendScreen } from '../screens/AddFriendScreen';
import { ScanFriendScreen } from '../screens/ScanFriendScreen';
import { DevicesScreen } from '../screens/DevicesScreen';
import { ScanLinkScreen } from '../screens/ScanLinkScreen';

import type { RootStackParamList } from './types';

const RootStack = createNativeStackNavigator<RootStackParamList>();

function SplashScreen() {
  const styles = useThemedStyles(createStyles);
  return <View style={styles.splash} />;
}

function headerOptions(title: string, colors: ThemeColors): NativeStackNavigationOptions {
  return {
    headerShown: true,
    headerStyle: { backgroundColor: colors.bg },
    headerTintColor: colors.accentText,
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
            name="Friend"
            component={FriendScreen}
            options={headerOptions('Friend', colors)}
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
            options={{ presentation: 'modal', gestureEnabled: true }}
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

const createStyles = ({ colors }: Theme) =>
  StyleSheet.create({
    splash: { flex: 1, backgroundColor: colors.bg },
  });
