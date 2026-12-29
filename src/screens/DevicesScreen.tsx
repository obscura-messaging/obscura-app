import React, { useCallback, useEffect, useState } from 'react';
import { View, Text, StyleSheet } from 'react-native';
import { useIsFocused, useNavigation } from '@react-navigation/native';
import type { NativeStackNavigationProp } from '@react-navigation/native-stack';
import { toast } from '../components/Toast';
import { confirm, confirmAndApproveLink } from '../components/confirm';
import { Button, Card, Input, Screen, SectionHeader } from '../components/ui';
import { deviceLabel } from '../domain/devices';
import { reportError } from '../utils/log';
import { loadDevices, unlinkDevice, type DeviceInfo } from '../state/devices';
import { useSignedIn } from '../state/store';
import type { RootStackParamList } from '../navigation/types';
import { useThemedStyles, type Theme } from '../theme';

export function DevicesScreen() {
  const dv = useThemedStyles(createStyles);
  const nav = useNavigation<NativeStackNavigationProp<RootStackParamList>>();
  const focused = useIsFocused();
  const { role } = useSignedIn();
  const [devices, setDevices] = useState<DeviceInfo[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [codeInput, setCodeInput] = useState('');

  const refresh = useCallback(() => {
    loadDevices()
      .then(list => {
        setDevices(list);
        setLoadError(null);
      })
      .catch(e => setLoadError(reportError('devices.load', e)));
  }, []);

  useEffect(() => {
    if (focused) refresh();
  }, [focused, refresh]);

  const linkPasted = async () => {
    if (await confirmAndApproveLink(codeInput)) {
      setCodeInput('');
      refresh();
    }
  };

  const unlink = async (device: DeviceInfo) => {
    const confirmed = device.isThisDevice
      ? await confirm(
          'Unlink this device?',
          'This phone is signed out and everything Obscura stored on it is erased.',
          'Unlink',
          true,
        )
      : await confirm(
          `Unlink “${deviceLabel(device)}”?`,
          'It is signed out of your account.',
          'Unlink',
          true,
        );
    if (!confirmed) return;
    try {
      await unlinkDevice(device);
      if (!device.isThisDevice) refresh();
    } catch (e) {
      toast.error(reportError('devices.unlink', e));
    }
  };

  const thisDevice = devices?.find(d => d.isThisDevice);

  return (
    <Screen scroll padded>
      <SectionHeader title="your devices" />
      {loadError !== null && <Text style={dv.error}>{loadError}</Text>}
      {devices === null && loadError === null && <Text style={dv.hint}>Loading…</Text>}
      {devices?.map(device => (
        <Card key={device.deviceId} style={dv.row}>
          <View style={dv.info}>
            <Text style={dv.name}>{deviceLabel(device)}</Text>
            <View style={dv.badges}>
              {device.isPrimary && <Text style={[dv.badge, dv.primaryBadge]}>Primary</Text>}
              {device.isThisDevice && <Text style={dv.badge}>This device</Text>}
            </View>
          </View>
          {role === 'primary' && !device.isThisDevice && (
            <Button label="Unlink" variant="danger" size="sm" onPress={() => unlink(device)} />
          )}
        </Card>
      ))}

      {role === 'primary' && (
        <>
          <SectionHeader title="link a device" />
          <Text style={dv.hint}>
            On the new device, log in to this account, then scan the code it shows.
          </Text>
          <Button
            label="Scan link code"
            onPress={() => nav.navigate('ScanLink')}
            style={dv.scanBtn}
          />
          <View style={dv.enterRow}>
            <Input
              style={dv.input}
              placeholder="Or paste the code"
              value={codeInput}
              onChangeText={setCodeInput}
              autoCapitalize="none"
              autoCorrect={false}
            />
            <Button label="Link" variant="secondary" onPress={linkPasted} />
          </View>
        </>
      )}

      {role === 'linked' && (
        <>
          <Text style={dv.hint}>Devices are linked and unlinked from your primary device.</Text>
          {thisDevice && (
            <Button
              label="Unlink this device"
              variant="danger"
              onPress={() => unlink(thisDevice)}
              style={dv.dangerMargin}
            />
          )}
        </>
      )}
    </Screen>
  );
}

const createStyles = ({ colors }: Theme) =>
  StyleSheet.create({
    hint: { color: colors.textDim, fontSize: 14, marginBottom: 12 },
    error: { color: colors.error, fontSize: 14, marginBottom: 12 },
    row: { flexDirection: 'row', alignItems: 'center', marginBottom: 8 },
    info: { flex: 1 },
    name: { color: colors.text, fontSize: 16, fontWeight: '600' },
    badges: { flexDirection: 'row', gap: 6, marginTop: 4 },
    badge: { color: colors.textSecondary, fontSize: 12, fontWeight: '700' },
    primaryBadge: { color: colors.accent },
    scanBtn: { marginBottom: 12 },
    enterRow: { flexDirection: 'row', gap: 8 },
    input: { flex: 1, marginBottom: 0 },
    dangerMargin: { marginTop: 12 },
  });
