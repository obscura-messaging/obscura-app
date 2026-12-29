import React, { useRef, useState, type ComponentRef } from 'react';
import { View, Text, Image, StyleSheet, TextInput } from 'react-native';
import { MIN_PASSWORD_LENGTH, credentialsProblem, logIn, register } from '../state/login';
import { KeyboardScreen } from '../components/KeyboardScreen';
import { LinkThisDevice } from '../components/LinkThisDevice';
import { Button, Input, Screen } from '../components/ui';
import { reportError } from '../utils/log';
import { useThemedStyles, type Theme } from '../theme';

type Phase =
  | { kind: 'idle' }
  | { kind: 'submitting'; label: string }
  | { kind: 'error'; message: string }
  | { kind: 'linking' };

export function AuthScreen() {
  const a = useThemedStyles(createStyles);
  const passwordRef = useRef<ComponentRef<typeof TextInput>>(null);
  const [username, setUsername] = useState('');
  const [password, setPassword] = useState('');
  const [phase, setPhase] = useState<Phase>({ kind: 'idle' });

  const busy = phase.kind === 'submitting';

  const submit = async (label: string, action: () => Promise<void>) => {
    if (busy) return;
    const problem = credentialsProblem(username, password);
    if (problem !== null) {
      setPhase({ kind: 'error', message: problem });
      return;
    }
    setPhase({ kind: 'submitting', label });
    try {
      await action();
    } catch (e) {
      setPhase({ kind: 'error', message: reportError('signIn', e) });
    }
  };

  const onLogIn = () =>
    submit('Logging in…', async () => {
      switch (await logIn(username, password)) {
        case 'invalidCredentials':
          setPhase({ kind: 'error', message: 'Wrong username or password' });
          return;
        case 'linkRequired':
          setPhase({ kind: 'linking' });
          return;
        case 'signedIn':
          return;
      }
    });
  const onRegister = () => submit('Registering…', () => register(username, password));

  if (phase.kind === 'linking') {
    return (
      <Screen safeArea>
        <LinkThisDevice
          username={username}
          password={password}
          onBack={() => setPhase({ kind: 'idle' })}
        />
      </Screen>
    );
  }

  return (
    <Screen safeArea>
      <KeyboardScreen>
        <View style={a.box}>
          <View style={a.logoWrap}>
            <Image source={require('../assets/logo.png')} style={a.logo} resizeMode="contain" />
          </View>
          <Text style={a.subtitle}>Encrypted everything</Text>
          {phase.kind === 'error' && <Text style={a.error}>{phase.message}</Text>}
          {phase.kind === 'submitting' && <Text style={a.progress}>{phase.label}</Text>}
          <Input
            placeholder="Username"
            value={username}
            onChangeText={setUsername}
            autoCapitalize="none"
            autoCorrect={false}
            textContentType="username"
            autoComplete="username"
            returnKeyType="next"
            submitBehavior="submit"
            onSubmitEditing={() => passwordRef.current?.focus()}
            editable={!busy}
          />
          <Input
            ref={passwordRef}
            placeholder={`Password (${MIN_PASSWORD_LENGTH}+ chars)`}
            value={password}
            onChangeText={setPassword}
            secureTextEntry
            textContentType="password"
            autoComplete="password"
            returnKeyType="go"
            onSubmitEditing={onLogIn}
            editable={!busy}
          />
          <View style={a.buttons}>
            <Button label="Log in" onPress={onLogIn} disabled={busy} />
            <Button label="Sign up" variant="secondary" onPress={onRegister} disabled={busy} />
          </View>
        </View>
      </KeyboardScreen>
    </Screen>
  );
}

const createStyles = ({ colors }: Theme) =>
  StyleSheet.create({
    box: { flex: 1, justifyContent: 'center', padding: 32 },
    logoWrap: {
      alignSelf: 'center',
      backgroundColor: '#000',
      borderRadius: 16,
      paddingHorizontal: 18,
      paddingVertical: 10,
      marginBottom: 10,
    },
    logo: { width: 240, height: 54 },
    subtitle: { fontSize: 14, color: colors.textDim, textAlign: 'center', marginBottom: 32 },
    error: { color: colors.error, textAlign: 'center', marginBottom: 12, fontSize: 13 },
    progress: { color: colors.textSecondary, textAlign: 'center', marginBottom: 12, fontSize: 13 },
    buttons: { flexDirection: 'column', gap: 12, marginTop: 8 },
  });
