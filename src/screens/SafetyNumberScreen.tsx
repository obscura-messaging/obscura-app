import React, { useEffect, useState } from 'react';
import { View, Text, TouchableOpacity, ScrollView, StyleSheet, Platform } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { toast } from '../components/Toast';
import { errorMessage } from '../domain/errors';
import { safetyNumberRows, verificationView } from '../domain/verification';
import { useFriend } from '../state/store';
import {
  clearVerified,
  loadSafetyNumber,
  markVerified,
  type SafetyNumber,
} from '../state/verification';
import type { RootStackScreenProps } from '../navigation/types';
import { s, colors } from '../styles';

export function SafetyNumberScreen({ route }: RootStackScreenProps<'SafetyNumber'>) {
  const { userId } = route.params;
  const insets = useSafeAreaInsets();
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
        setLoadError(errorMessage(e));
      });
    return () => {
      cancelled = true;
    };
  }, [userId, identity]);

  if (friend === null) {
    return (
      <View style={[s.container, sn.screen]}>
        <Text style={sn.hint}>{route.params.username} is no longer a friend.</Text>
      </View>
    );
  }

  const view = verificationView(friend);
  const act = async () => {
    setBusy(true);
    try {
      if (view.action.kind === 'markVerified') await markVerified(userId);
      else await clearVerified(userId);
    } catch (e) {
      toast.error(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <ScrollView
      style={s.container}
      contentContainerStyle={[sn.screen, { paddingBottom: insets.bottom + 24 }]}
    >
      <Text style={[sn.status, view.kind === 'verified' && sn.verified]}>{view.title}</Text>
      <View style={sn.numberCard}>
        {number !== null ? (
          safetyNumberRows(number).map((row, i) => (
            <Text key={i} style={sn.numberRow} selectable>
              {row}
            </Text>
          ))
        ) : (
          <Text style={sn.hint}>{loadError ?? 'Loading…'}</Text>
        )}
      </View>
      <Text style={sn.body}>{view.body}</Text>
      {number !== null && (
        <TouchableOpacity
          style={[
            view.action.kind === 'markVerified' ? s.primaryBtn : s.secondaryBtn,
            busy && s.btnDisabled,
          ]}
          onPress={act}
          disabled={busy}
        >
          <Text style={view.action.kind === 'markVerified' ? s.primaryBtnText : s.secondaryBtnText}>
            {view.action.label}
          </Text>
        </TouchableOpacity>
      )}
    </ScrollView>
  );
}

const sn = StyleSheet.create({
  screen: { padding: 16 },
  status: { color: colors.textSecondary, fontSize: 15, fontWeight: '700', marginBottom: 12 },
  verified: { color: colors.success },
  numberCard: {
    backgroundColor: colors.surface,
    borderRadius: 12,
    borderWidth: 1,
    borderColor: colors.border,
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
