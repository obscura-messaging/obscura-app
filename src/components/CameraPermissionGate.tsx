import React, { type ReactNode, useCallback, useEffect, useState } from 'react';
import { AppState, Linking, StyleSheet, Text, View } from 'react-native';
import {
  Camera,
  type CameraPermissionStatus,
  useCameraPermission,
} from 'react-native-vision-camera';
import { canPromptFor } from '../state/permissions';
import { useThemedStyles, type Theme } from '../theme';
import { Button } from './ui';

interface CameraPermissionGateProps {
  children: ReactNode;
  message: string;
  onPermissionChange?: (granted: boolean) => void;
}

export function CameraPermissionGate({
  children,
  message,
  onPermissionChange,
}: CameraPermissionGateProps) {
  const s = useThemedStyles(createStyles);
  const { hasPermission, requestPermission } = useCameraPermission();
  const [status, setStatus] = useState<CameraPermissionStatus | null>(null);

  const refresh = useCallback(async () => {
    setStatus(await Camera.getCameraPermissionStatus());
  }, []);

  useEffect(() => {
    refresh();
    const subscription = AppState.addEventListener('change', next => {
      if (next === 'active') refresh();
    });
    return () => subscription.remove();
  }, [refresh]);

  const request = useCallback(async () => {
    await requestPermission();
    await refresh();
  }, [refresh, requestPermission]);

  const granted = hasPermission || status === 'granted';

  useEffect(() => {
    onPermissionChange?.(granted);
  }, [granted, onPermissionChange]);

  if (granted) return children;

  const canRequest = status !== null && canPromptFor(status);
  return (
    <View style={s.container}>
      <Text style={s.message}>{message}</Text>
      <Button
        label={status === null ? 'Checking access…' : canRequest ? 'Grant access' : 'Open settings'}
        onPress={canRequest ? request : () => Linking.openSettings()}
        disabled={status === null}
        style={s.button}
      />
      {!canRequest && status !== null && (
        <Text style={s.hint}>Enable camera access in Settings.</Text>
      )}
    </View>
  );
}

const createStyles = ({ colors }: Theme) =>
  StyleSheet.create({
    container: {
      flex: 1,
      backgroundColor: colors.bg,
      justifyContent: 'center',
      alignItems: 'center',
      padding: 32,
    },
    message: {
      color: colors.text,
      fontSize: 18,
      fontWeight: '600',
      marginBottom: 16,
      textAlign: 'center',
    },
    button: {
      paddingHorizontal: 24,
      paddingVertical: 12,
    },
    hint: { color: '#aaa', fontSize: 14, marginTop: 12, textAlign: 'center' },
  });
