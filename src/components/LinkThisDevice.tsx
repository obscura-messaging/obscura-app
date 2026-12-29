import React, { useCallback, useEffect, useState } from 'react';
import { Text, ScrollView, StyleSheet } from 'react-native';
import { CodeCard } from './CodeCard';
import { confirm } from './confirm';
import { Button } from './ui';
import { linkProblem, type LinkProblem } from '../domain/devices';
import {
  cancelLink,
  cancelPendingLinkOnUnmount,
  linkThisDevice,
  resetAccount,
} from '../state/login';
import { logError, reportError } from '../utils/log';
import { useThemedStyles, type Theme } from '../theme';

type Phase =
  { kind: 'starting' } | { kind: 'waiting'; code: string } | { kind: 'resetting' } | LinkProblem;

interface LinkThisDeviceProps {
  username: string;
  password: string;
  onBack: () => void;
}

/** Shown when the account already has devices: the primary scans this device's code to link it. */
export function LinkThisDevice({ username, password, onBack }: LinkThisDeviceProps) {
  const styles = useThemedStyles(createStyles);
  const [phase, setPhase] = useState<Phase>({ kind: 'starting' });

  const start = useCallback(() => {
    setPhase({ kind: 'starting' });
    linkThisDevice(username, password, code => setPhase({ kind: 'waiting', code })).catch(e => {
      const problem = linkProblem(e);
      if (problem === null) return;
      logError('link', e);
      setPhase(problem);
    });
  }, [username, password]);

  useEffect(() => {
    start();
    return () => {
      cancelPendingLinkOnUnmount().catch(e => logError('link.cancel', e));
    };
  }, [start]);

  const reset = async () => {
    const confirmed = await confirm(
      'Reset account?',
      'Every device signed in to this account is signed out and this phone becomes your new primary. ' +
        'Friends will see that your safety number changed. This cannot be undone.',
      'Reset',
      true,
    );
    if (!confirmed) return;
    setPhase({ kind: 'resetting' });
    try {
      await cancelLink();
      await resetAccount(username, password);
    } catch (e) {
      setPhase({ kind: 'failed', message: reportError('account.reset', e) });
    }
  };

  return (
    <ScrollView contentContainerStyle={styles.box}>
      <Text style={styles.title}>Link this device</Text>
      <Text style={styles.body}>
        {username} is already signed in on another device. On your primary device, open Profile →
        Devices and scan this code.
      </Text>

      {phase.kind === 'waiting' && (
        <CodeCard
          kind="link"
          code={phase.code}
          caption="Waiting for approval…"
          copiedMessage="Link code copied"
        />
      )}
      {phase.kind === 'starting' && <Text style={styles.status}>Creating a link code…</Text>}
      {phase.kind === 'resetting' && <Text style={styles.status}>Resetting account…</Text>}
      {phase.kind === 'expired' && (
        <Text style={styles.error}>The code expired or could not be used.</Text>
      )}
      {phase.kind === 'failed' && <Text style={styles.error}>{phase.message}</Text>}

      {(phase.kind === 'expired' || phase.kind === 'failed') && (
        <Button label="Try again" onPress={start} style={styles.stretch} />
      )}

      <Button
        label="Back"
        variant="secondary"
        onPress={onBack}
        style={[styles.stretch, styles.backBtn]}
      />
      <Button
        label="Lost your primary device? Reset account"
        variant="ghost"
        size="sm"
        onPress={reset}
        disabled={phase.kind === 'starting' || phase.kind === 'resetting'}
        style={styles.resetBtn}
        textStyle={styles.resetText}
      />
    </ScrollView>
  );
}

const createStyles = ({ colors }: Theme) =>
  StyleSheet.create({
    box: { flexGrow: 1, justifyContent: 'center', alignItems: 'center', padding: 32 },
    title: { color: colors.text, fontSize: 22, fontWeight: '700', marginBottom: 8 },
    body: { color: colors.textSecondary, fontSize: 14, textAlign: 'center', marginBottom: 8 },
    status: { color: colors.textDim, fontSize: 14, marginVertical: 24 },
    error: { color: colors.error, fontSize: 14, textAlign: 'center', marginVertical: 24 },
    stretch: { alignSelf: 'stretch' },
    backBtn: { marginTop: 24 },
    resetBtn: { marginTop: 20, paddingHorizontal: 8, paddingVertical: 8 },
    resetText: { color: colors.error },
  });
