import React, { useEffect, useState } from 'react';
import { View, Text, StyleSheet } from 'react-native';
import { useNavigation } from '@react-navigation/native';
import type { NativeStackNavigationProp } from '@react-navigation/native-stack';
import { toast } from '../components/Toast';
import { CodeCard } from '../components/CodeCard';
import { Button, Input, Screen, SectionHeader } from '../components/ui';
import { addFriend, getFriendCode } from '../state/friends';
import { useSignedIn } from '../state/store';
import { logError, reportError } from '../utils/log';
import type { RootStackParamList } from '../navigation/types';
import { useThemedStyles, type Theme } from '../theme';

export function AddFriendScreen() {
  const afs = useThemedStyles(createStyles);
  const nav = useNavigation<NativeStackNavigationProp<RootStackParamList>>();
  const { role } = useSignedIn();
  const [myCode, setMyCode] = useState<string | null>(null);
  const [codeInput, setCodeInput] = useState('');
  const [adding, setAdding] = useState(false);

  useEffect(() => {
    getFriendCode()
      .then(setMyCode)
      .catch(e => logError('getFriendCode', e));
  }, []);

  const addByCode = async () => {
    if (!codeInput.trim() || adding) return;
    setAdding(true);
    try {
      await addFriend(codeInput);
      setCodeInput('');
      toast.success('Friend requested');
    } catch (e) {
      toast.error(reportError('friend.add', e));
    } finally {
      setAdding(false);
    }
  };

  return (
    <Screen style={afs.container}>
      <CodeCard
        kind="friend"
        code={myCode}
        caption="Friends can scan this to add you"
        copiedMessage="Friend code copied"
      />

      <View style={afs.divider} />

      {role === 'linked' && (
        <Text style={afs.note}>Friends are added and accepted on your primary device.</Text>
      )}
      {role === 'primary' && (
        <>
          <SectionHeader title="add by code" style={afs.sectionLabel} />
          <View style={afs.enterRow}>
            <Input
              style={afs.input}
              placeholder="Paste friend code"
              value={codeInput}
              onChangeText={setCodeInput}
              autoCapitalize="none"
              autoCorrect={false}
            />
            <Button label={adding ? '…' : 'Add'} onPress={addByCode} disabled={adding} />
          </View>

          <Button
            label="Scan a friend's QR"
            variant="secondary"
            onPress={() => nav.navigate('ScanFriend')}
            style={afs.scanBtn}
          />
        </>
      )}
    </Screen>
  );
}

const createStyles = ({ colors }: Theme) =>
  StyleSheet.create({
    container: { paddingHorizontal: 24, paddingTop: 24, alignItems: 'center' },
    divider: {
      height: 1,
      backgroundColor: colors.border,
      alignSelf: 'stretch',
      marginVertical: 24,
    },
    note: { color: colors.textDim, fontSize: 14, textAlign: 'center' },
    sectionLabel: { alignSelf: 'flex-start', marginTop: 0 },
    enterRow: { flexDirection: 'row', gap: 8, alignSelf: 'stretch' },
    input: { flex: 1, marginBottom: 0 },
    scanBtn: { alignSelf: 'stretch', marginTop: 16 },
  });
