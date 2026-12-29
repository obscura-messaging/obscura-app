import React, { useEffect, useState } from 'react';
import { Text, StyleSheet, Platform } from 'react-native';
import { toast } from '../components/Toast';
import { Button, Card, Screen } from '../components/ui';
import { reportError } from '../utils/log';
import { safetyNumberRows, verificationView } from '../domain/verification';
import { useFriend } from '../state/store';
import {
  clearVerified,
  loadSafetyNumber,
  markVerified,
  type SafetyNumber,
} from '../state/verification';
import type { RootStackScreenProps } from '../navigation/types';
import { useThemedStyles, type Theme } from '../theme';

export function SafetyNumberScreen({ route }: RootStackScreenProps<'SafetyNumber'>) {
  const sn = useThemedStyles(createStyles);
  const { userId } = route.params;
  const friend = useFriend(userId);
  const [number, setNumber] = useState<SafetyNumber | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  // The number changes with the friend's key, which the identity tracks.
  const identity = friend?.identity;
  useEffect(() => {
    let cancelled = false;
    loadSafetyNumber(userId)
      .then(n => {
        if (cancelled) return;
        setNumber(n);
        setLoadError(null);
      })
      .catch(e => {
        if (cancelled) return;
        setLoadError(reportError('safetyNumber.load', e));
      });
    return () => {
      cancelled = true;
    };
  }, [userId, identity]);

  if (friend === null) {
    return (
      <Screen padded>
        <Text style={sn.hint}>{route.params.username} is no longer a friend.</Text>
      </Screen>
    );
  }

  const view = verificationView(friend);
  const act = async () => {
    setBusy(true);
    try {
      if (view.action.kind === 'markVerified') await markVerified(userId);
      else await clearVerified(userId);
    } catch (e) {
      toast.error(reportError('safetyNumber.verify', e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Screen scroll padded>
      <Text style={[sn.status, view.kind === 'verified' && sn.verified]}>{view.title}</Text>
      <Card style={sn.numberCard}>
        {number !== null ? (
          safetyNumberRows(number).map((row, i) => (
            <Text key={i} style={sn.numberRow} selectable>
              {row}
            </Text>
          ))
        ) : (
          <Text style={sn.hint}>{loadError ?? 'Loading…'}</Text>
        )}
      </Card>
      <Text style={sn.body}>{view.body}</Text>
      {number !== null && (
        <Button
          label={view.action.label}
          variant={view.action.kind === 'markVerified' ? 'primary' : 'secondary'}
          onPress={act}
          disabled={busy}
        />
      )}
    </Screen>
  );
}

const createStyles = ({ colors }: Theme) =>
  StyleSheet.create({
    status: { color: colors.textSecondary, fontSize: 15, fontWeight: '700', marginBottom: 12 },
    verified: { color: colors.success },
    numberCard: {
      paddingVertical: 18,
      alignItems: 'center',
      gap: 8,
      marginBottom: 16,
    },
    numberRow: {
      color: colors.text,
      fontSize: 20,
      letterSpacing: 1,
      fontFamily: Platform.select({ ios: 'Menlo', default: 'monospace' }),
    },
    body: { color: colors.textSecondary, fontSize: 14, lineHeight: 20, marginBottom: 20 },
    hint: { color: colors.textDim, fontSize: 14 },
  });
