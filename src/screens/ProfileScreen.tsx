import React, { useState, useEffect, useRef } from 'react';
import { View, Text, Platform, StyleSheet, TouchableOpacity } from 'react-native';
import { useNavigation } from '@react-navigation/native';
import type { NativeStackNavigationProp } from '@react-navigation/native-stack';
import { logError, reportError } from '../utils/log';
import { toast } from '../components/Toast';
import { confirm } from '../components/confirm';
import {
  Button,
  Card,
  Input,
  PillSelector,
  Screen,
  SectionHeader,
  type PillOption,
} from '../components/ui';
import type { RootStackParamList } from '../navigation/types';
import type { ConnectionState } from '../domain/session';
import { saveOwnProfile } from '../state/friends';
import { loadDebugLog } from '../state/host';
import { logout } from '../state/session';
import { useSignedIn, useConnState, useIdentity, useProfiles } from '../state/store';
import { friendProfileEntries } from '../domain/friends';
import { PALETTES, type ThemeModePreference } from '../domain/theme';
import {
  useTheme,
  useThemeSettings,
  useThemedStyles,
  type Theme,
  type ThemeColors,
} from '../theme';

const MODE_OPTIONS: readonly PillOption<ThemeModePreference>[] = [
  { label: 'System', value: 'system' },
  { label: 'Light', value: 'light' },
  { label: 'Dark', value: 'dark' },
];

function connectionStatus(
  state: ConnectionState,
  colors: ThemeColors,
): { color: string; label: string } {
  switch (state) {
    case 'connected':
      return { color: colors.connected, label: 'Connected' };
    case 'connecting':
      return { color: colors.connecting, label: 'Connecting…' };
    case 'reconnecting':
      return { color: colors.connecting, label: 'Reconnecting…' };
    case 'disconnected':
      return { color: colors.disconnected, label: 'Disconnected' };
  }
}

const DEBUG_LOG_POLL_MS = 2000;

export function ProfileScreen() {
  const { colors } = useTheme();
  const { palette, modePreference, setPalette, setModePreference } = useThemeSettings();
  const pf = useThemedStyles(createStyles);
  const nav = useNavigation<NativeStackNavigationProp<RootStackParamList>>();
  const {
    me: { userId: myUserId, username: myUsername },
  } = useSignedIn();
  const connState = useConnState();
  const identity = useIdentity();
  const profiles = useProfiles();
  const ownProfile = profiles.find(p => p.userId === myUserId);
  const [displayName, setDisplayName] = useState(myUsername);
  const [bio, setBio] = useState('');
  const [saving, setSaving] = useState(false);
  const [debugLog, setDebugLog] = useState<string[]>([]);
  const [showLog, setShowLog] = useState(false);

  // Fill the form from the saved profile once it loads, unless the user has started typing.
  const hydrated = useRef(false);
  const edited = useRef(false);
  useEffect(() => {
    if (hydrated.current || edited.current) return;
    if (ownProfile) {
      setDisplayName(ownProfile.displayName || myUsername);
      setBio(ownProfile.bio ?? '');
      hydrated.current = true;
    } else {
      setDisplayName(myUsername);
    }
  }, [ownProfile, myUsername]);

  const onChangeDisplayName = (t: string) => {
    edited.current = true;
    setDisplayName(t);
  };
  const onChangeBio = (t: string) => {
    edited.current = true;
    setBio(t);
  };

  useEffect(() => {
    if (!showLog) return;
    const refresh = () =>
      loadDebugLog()
        .then(setDebugLog)
        .catch(e => logError('debugLog.fetch', e));
    refresh();
    const interval = setInterval(refresh, DEBUG_LOG_POLL_MS);
    return () => clearInterval(interval);
  }, [showLog]);

  const savedDisplayName = ownProfile?.displayName || myUsername;
  const savedBio = ownProfile?.bio ?? '';
  const hasChanges = displayName !== savedDisplayName || bio !== savedBio;

  const save = async () => {
    if (saving || !hasChanges) return;
    setSaving(true);
    try {
      await saveOwnProfile(displayName, bio);
      toast.success('Profile updated');
    } catch (e) {
      toast.error(reportError('profile.save', e));
    } finally {
      setSaving(false);
    }
  };

  const confirmLogout = async () => {
    if (
      await confirm(
        'Log out?',
        'You’ll need your username and password to sign back in.',
        'Log out',
        true,
      )
    ) {
      await logout();
    }
  };

  // The heading is the friend-graph name; `displayName` is content its owner chose.
  const friendProfiles = friendProfileEntries(profiles, identity);

  const conn = connectionStatus(connState, colors);

  return (
    <Screen scroll keyboard padded>
      <SectionHeader title="edit profile" />
      <Text style={pf.fieldLabel}>Display name</Text>
      <Input placeholder="Display name" value={displayName} onChangeText={onChangeDisplayName} />
      <Text style={pf.fieldLabel}>Bio</Text>
      <Input placeholder="Bio" value={bio} onChangeText={onChangeBio} />
      <Button label={saving ? 'Saving…' : 'Save'} onPress={save} disabled={saving || !hasChanges} />

      {friendProfiles.length > 0 && (
        <>
          <SectionHeader title="friend profiles" />
          {friendProfiles.map(({ entry, name }) => (
            <Card key={entry.userId} style={pf.profileCard}>
              <Text style={pf.profileAuthor}>{name}</Text>
              {entry.displayName ? (
                <Text style={pf.profileContent}>{entry.displayName}</Text>
              ) : null}
              {entry.bio ? <Text style={pf.profileContent}>{entry.bio}</Text> : null}
            </Card>
          ))}
        </>
      )}

      <SectionHeader title="status" />
      <View style={pf.statusRow}>
        <Text style={[pf.statusDot, { color: conn.color }]}>●</Text>
        <Text style={pf.statusText}>{conn.label}</Text>
      </View>

      <SectionHeader title="appearance" />
      <PillSelector
        options={MODE_OPTIONS}
        value={modePreference}
        onChange={setModePreference}
        style={pf.modeSelector}
      />
      <View style={pf.paletteGrid}>
        {PALETTES.map(p => {
          const active = p.name === palette;
          return (
            <TouchableOpacity
              key={p.name}
              style={[pf.paletteChip, active && pf.paletteChipActive]}
              onPress={() => setPalette(p.name)}
              accessibilityRole="button"
              accessibilityState={{ selected: active }}
            >
              <View style={[pf.paletteSwatch, { backgroundColor: p.swatch }]} />
              <Text style={[pf.paletteName, active && pf.paletteNameActive]}>{p.name}</Text>
            </TouchableOpacity>
          );
        })}
      </View>

      <SectionHeader title="account" />
      <Text style={pf.settingsLabel}>{myUsername}</Text>

      <Button
        label="Devices"
        variant="secondary"
        onPress={() => nav.navigate('Devices')}
        textStyle={pf.codeBtnText}
      />

      <Button
        label={showLog ? 'Hide debug log' : 'Show debug log'}
        variant="ghost"
        onPress={() => setShowLog(!showLog)}
        style={pf.debugToggle}
      />

      {showLog && debugLog.length > 0 && (
        <View style={pf.logBox}>
          {debugLog.map((line, i) => (
            <Text key={i} style={pf.logLine}>
              {line}
            </Text>
          ))}
        </View>
      )}

      <Button label="Log out" variant="danger" onPress={confirmLogout} style={pf.logoutBtn} />
    </Screen>
  );
}

const createStyles = ({ colors }: Theme) =>
  StyleSheet.create({
    profileCard: { marginBottom: 8 },
    profileAuthor: { color: colors.accentText, fontSize: 13, fontWeight: '700', marginBottom: 4 },
    profileContent: { color: colors.text, fontSize: 16 },
    statusRow: {
      flexDirection: 'row',
      alignItems: 'center',
      gap: 8,
      marginTop: 4,
      marginBottom: 12,
    },
    statusDot: { fontSize: 14 },
    statusText: { color: colors.text, fontSize: 15, fontWeight: '600' },
    modeSelector: { justifyContent: 'flex-start', marginBottom: 12 },
    paletteGrid: {
      flexDirection: 'row',
      flexWrap: 'wrap',
      gap: 8,
      marginBottom: 8,
    },
    paletteChip: {
      flexDirection: 'row',
      alignItems: 'center',
      gap: 8,
      paddingHorizontal: 12,
      paddingVertical: 8,
      borderRadius: 16,
      backgroundColor: colors.surface,
      borderWidth: 1,
      borderColor: colors.border,
    },
    paletteChipActive: {
      backgroundColor: colors.accent,
      borderColor: colors.accent,
    },
    paletteSwatch: {
      width: 12,
      height: 12,
      borderRadius: 6,
      borderWidth: 1,
      borderColor: 'rgba(0,0,0,0.2)',
    },
    paletteName: {
      color: colors.text,
      fontSize: 13,
      fontWeight: '600',
    },
    paletteNameActive: {
      color: colors.onAccent,
    },
    fieldLabel: { color: colors.textSecondary, fontSize: 13, fontWeight: '600', marginBottom: 6 },
    settingsLabel: { color: colors.text, fontSize: 18, fontWeight: '600', marginBottom: 12 },
    debugToggle: { marginBottom: 12, marginTop: 12 },
    codeBtnText: { color: colors.accentText, fontWeight: '600', fontSize: 15 },
    logBox: { marginTop: 8 },
    logLine: {
      color: colors.textDim,
      fontSize: 10,
      fontFamily: Platform.OS === 'ios' ? 'Menlo' : 'monospace',
      marginBottom: 2,
    },
    logoutBtn: { marginTop: 24, marginBottom: 32 },
  });
