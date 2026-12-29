import { useEffect, useRef } from 'react';
import type { Friend } from '../domain/friends';
import { deviceRole, toMe, type ConnectionState } from '../domain/session';
import { Obscura, onObscuraEvent, type ObscuraEvent } from '../native/ObscuraModule';
import { logError } from '../utils/log';
import { refreshFriends } from './friends';
import { requestStartupPermissions } from './permissions';
import { REFRESH_FOR_KIND, refreshAll } from './refresh';
import { resetSession, sessionEpoch, useStore } from './store';

/**
 * Read the session identity, role and friends, enter `signedIn`, then sync all domain slices.
 * Resolves false, entering `signedOut` (or writing nothing, if the session was reset while the reads
 * were in flight), when the core reports no complete identity.
 */
export async function loadSession(): Promise<boolean> {
  const epoch = sessionEpoch();
  const pull = <T>(p: Promise<T>, fallback: T): Promise<T> =>
    p.catch(e => {
      logError('session.load', e);
      return fallback;
    });
  const [userId, username, deviceId, isPrimary, connState, friends] = await Promise.all([
    pull(Obscura.getUserId(), null),
    pull(Obscura.getUsername(), null),
    pull(Obscura.getDeviceId(), null),
    pull(Obscura.isPrimary(), null),
    pull(Obscura.getConnectionState(), 'disconnected' as ConnectionState),
    pull(Obscura.getFriends(), [] as Friend[]),
  ]);
  if (epoch !== sessionEpoch()) return false;
  const me = toMe(userId, username, deviceId);
  if (me === null) {
    useStore.setState({ session: { status: 'signedOut' } });
    return false;
  }
  useStore.setState({
    session: { status: 'signedIn', me, role: deviceRole(isPrimary) },
    connState,
    friends,
  });
  // Push can store rows with no JS running and `contentReceived` may be dropped, so cold start refreshes.
  await refreshAll();
  return true;
}

/** Enter the session the core just authenticated; rejects if it reports none. */
export async function startSession(): Promise<void> {
  if (!(await loadSession())) throw new Error('Signed in, but the session could not be loaded');
}

/** The cold-start auth check: leaves `booting` for `signedIn` or `signedOut`, whatever happens. */
export async function bootstrapAuthState(): Promise<void> {
  const epoch = sessionEpoch();
  try {
    const authState = await Obscura.getAuthState();
    if (epoch !== sessionEpoch()) return;
    if (authState === 'authenticated') await loadSession();
  } catch (e) {
    logError('bootstrap.authState', e);
  } finally {
    if (epoch === sessionEpoch() && useStore.getState().session.status === 'booting') {
      useStore.setState({ session: { status: 'signedOut' } });
    }
  }
}

/** Signs out locally even when the core call fails. */
export async function logout(): Promise<void> {
  try {
    await Obscura.logout();
  } catch (e) {
    logError('logout', e);
  }
  resetSession();
}

export async function applyObscuraEvent(event: ObscuraEvent): Promise<void> {
  switch (event.type) {
    case 'friendsChanged':
    case 'identityChanged':
      await refreshFriends().catch(e => logError('friends.refresh', e));
      return;
    case 'connectionChanged':
      useStore.setState({ connState: event.state });
      // The server redelivers anything unacknowledged on reconnect.
      if (event.state === 'connected') await refreshAll();
      return;
    case 'authStateChanged':
      if (event.state === 'loggedOut') resetSession();
      else if (useStore.getState().session.status !== 'signedIn') await loadSession();
      return;
    case 'appStateChanged':
      // Native code may have stored rows while JS was suspended.
      if (event.state === 'active') await refreshAll();
      return;
    case 'pushTokenReceived':
      if (useStore.getState().session.status === 'signedIn') {
        await Obscura.registerPushToken(event.token).catch(e => logError('push.register', e));
      }
      return;
    case 'contentReceived':
    case 'deliveryChanged':
    case 'contentErased':
      if (useStore.getState().session.status === 'signedIn') await REFRESH_FOR_KIND[event.kind]();
      return;
  }
}

export function shouldRequestStartupPermissions(
  signedIn: boolean,
  connState: ConnectionState,
  alreadyRequested: boolean,
): boolean {
  return signedIn && connState === 'connected' && !alreadyRequested;
}

/** Mounted once at the app root: the auth check, the event subscription and the startup permissions. */
/* istanbul ignore next */
export function ObscuraBootstrap(): null {
  useEffect(() => {
    bootstrapAuthState();
  }, []);

  useEffect(
    () =>
      onObscuraEvent(e => {
        applyObscuraEvent(e);
      }),
    [],
  );

  const signedIn = useStore(s => s.session.status === 'signedIn');
  // Once per session, after the first connect. Android drops concurrent permission prompts.
  const connState = useStore(s => s.connState);
  const permissionsRequested = useRef(false);
  useEffect(() => {
    if (!signedIn) {
      permissionsRequested.current = false;
      return;
    }
    if (!shouldRequestStartupPermissions(signedIn, connState, permissionsRequested.current)) return;
    permissionsRequested.current = true;
    requestStartupPermissions().catch(e => logError('permissions.startup', e));
  }, [signedIn, connState]);

  return null;
}
