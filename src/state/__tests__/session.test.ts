import {
  applyObscuraEvent,
  bootstrapAuthState,
  loadSession,
  logout,
  shouldRequestStartupPermissions,
  startSession,
} from '../session';
import { refreshFriends } from '../friends';
import { refreshMessages, refreshProfiles, refreshStories } from '../refresh';
import { resetSession, useStore } from '../store';
import { myUserId, sessionStatus, signInAs } from './support';
import { UNVERIFIED_IDENTITY } from '../../domain/friends';
import type { ConnectionState } from '../../domain/session';
import type { ContentKind } from '../../native/ObscuraModule';
import { getFakeBridge } from '../../native/__fixtures__/reactNativeMock';

const bridge = getFakeBridge();

const SELF = '11111111-1111-4111-8111-111111111111';
const DEVICE = 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa';
const BOB = '22222222-2222-4222-8222-222222222222';

function session() {
  signInAs({ userId: SELF, username: 'me', deviceId: DEVICE }, 'primary', [
    { userId: BOB, username: 'bob', status: 'accepted', identity: UNVERIFIED_IDENTITY },
  ]);
}

beforeEach(() => {
  resetSession();
  bridge.__authenticate({ userId: SELF, username: 'me', deviceId: DEVICE });
});

describe('logout & sessionEpoch race protection', () => {
  it('clears the session and tells the core', async () => {
    session();
    useStore.setState({
      messages: [
        {
          kind: 'message',
          id: 'm1',
          peerUserId: BOB,
          authorUserId: BOB,
          sentAt: 1,
          viewedAt: null,
          delivery: null,
          content: 'hi',
        },
      ],
    });

    await logout();

    expect(useStore.getState()).toMatchObject({
      session: { status: 'signedOut' },
      friends: [],
      messages: [],
      stories: [],
      profiles: [],
    });
    expect(bridge.__calls).toContain('logout');
  });

  /** A user who taps logout must not stay signed in because the network was down. */
  it('clears the session even when the core call fails', async () => {
    session();
    bridge.__failNext('logout', 'SEND_FAILED', 'network down');

    await logout();

    expect(sessionStatus()).toBe('signedOut');
  });

  it('discards stale in-flight getConversationItems, getStories, and getProfiles responses across resetSession/logout', async () => {
    session();
    bridge.__deliverMessage({
      id: 'stale_m',
      peerUserId: BOB,
      authorUserId: BOB,
      content: 'stale',
    });
    bridge.__deliverStory({ id: 'stale_s', authorUserId: BOB, content: 'stale' });
    bridge.__deliverProfile({ userId: BOB, displayName: 'Stale', bio: '' });

    const releaseMessages = bridge.__deferNext('getConversationItems');
    const releaseStories = bridge.__deferNext('getStories');
    const releaseProfiles = bridge.__deferNext('getProfiles');

    const inflight = Promise.all([refreshMessages(), refreshStories(), refreshProfiles()]);
    await logout();
    const freshInflight = refreshMessages();

    releaseMessages();
    releaseStories();
    releaseProfiles();
    await inflight;
    await freshInflight;

    expect(useStore.getState().messages).toEqual([]);
    expect(useStore.getState().stories).toEqual([]);
    expect(useStore.getState().profiles).toEqual([]);
  });

  it('discards a stale in-flight getFriends response across resetSession', async () => {
    session();
    bridge.__setFriends([
      { userId: BOB, username: 'bob', status: 'accepted', identity: UNVERIFIED_IDENTITY },
    ]);
    const release = bridge.__deferNext('getFriends');

    const inflight = refreshFriends();
    resetSession();
    release();
    await inflight;

    expect(useStore.getState().friends).toEqual([]);
  });

  it('does not restore the identity of a session reset while loadSession was reading it', async () => {
    const release = bridge.__deferNext('getFriends');

    const inflight = loadSession();
    await logout();
    release();

    await expect(inflight).resolves.toBe(false);
    expect(useStore.getState()).toMatchObject({ session: { status: 'signedOut' }, friends: [] });
  });

  it('bails out of bootstrapAuthState when resetSession runs while getAuthState is in flight', async () => {
    useStore.setState({ session: { status: 'booting' } });
    const release = bridge.__deferNext('getAuthState');
    bridge.__calls.length = 0;

    const inflight = bootstrapAuthState();
    resetSession();
    useStore.setState({ session: { status: 'booting' } });
    release();
    await inflight;

    expect(bridge.__calls).toEqual(['getAuthState']);
    expect(sessionStatus()).toBe('booting');
  });
});

describe('event and lifecycle sync triggers', () => {
  it('refreshes all slices on reconnect', async () => {
    session();
    bridge.__deliverMessage({ id: 'dm_1', peerUserId: BOB, authorUserId: BOB, content: 'hello' });

    await applyObscuraEvent({ type: 'connectionChanged', state: 'connected' });

    expect(useStore.getState().connState).toBe('connected');
    expect(useStore.getState().messages.map(m => m.id)).toEqual(['dm_1']);
  });

  it.each<ConnectionState>(['disconnected', 'connecting', 'reconnecting'])(
    'does not sync on connectionChanged (%s)',
    async state => {
      session();
      bridge.__calls.length = 0;

      await applyObscuraEvent({ type: 'connectionChanged', state });

      expect(useStore.getState().connState).toBe(state);
      expect(bridge.__calls).toEqual([]);
    },
  );

  it('refreshes on foreground, connected or not', async () => {
    session();
    bridge.__deliverMessage({ id: 'dm_1', peerUserId: BOB, authorUserId: BOB, content: 'hello' });

    useStore.setState({ connState: 'disconnected' });
    bridge.__calls.length = 0;
    await applyObscuraEvent({ type: 'appStateChanged', state: 'active' });
    expect(useStore.getState().messages.map(m => m.id)).toEqual(['dm_1']);
  });

  it('does not sync on background', async () => {
    session();
    const callsBefore = bridge.__calls.length;

    await applyObscuraEvent({ type: 'appStateChanged', state: 'background' });

    expect(bridge.__calls.slice(callsBefore)).toEqual([]);
  });

  it.each<[ContentKind, 'getConversationItems' | 'getStories' | 'getProfiles']>([
    ['directMessage', 'getConversationItems'],
    ['pix', 'getConversationItems'],
    ['seen', 'getConversationItems'],
    ['story', 'getStories'],
    ['profile', 'getProfiles'],
  ])('refreshes only the affected slice for a changed %s', async (kind, expectedCall) => {
    session();
    bridge.__deliverMessage({ id: 'dm_1', peerUserId: BOB, authorUserId: BOB, content: 'hello' });
    bridge.__deliverStory({ id: 's_1', authorUserId: BOB, content: 'story' });
    bridge.__deliverProfile({ userId: BOB, displayName: 'Bobby' });

    for (const type of ['contentReceived', 'deliveryChanged', 'contentErased'] as const) {
      bridge.__calls.length = 0;
      await applyObscuraEvent({ type, kind });
      expect(bridge.__calls).toEqual([expectedCall]);
    }
    expect(useStore.getState().messages.map(m => m.id)).toEqual(
      expectedCall === 'getConversationItems' ? ['dm_1'] : [],
    );
    expect(useStore.getState().stories.map(s => s.id)).toEqual(
      expectedCall === 'getStories' ? ['s_1'] : [],
    );
    expect(useStore.getState().profiles.map(p => p.displayName)).toEqual(
      expectedCall === 'getProfiles' ? ['Bobby'] : [],
    );
  });

  it('reads nothing for content that changed while signed out', async () => {
    bridge.__calls.length = 0;
    await applyObscuraEvent({ type: 'contentErased', kind: 'story' });
    expect(bridge.__calls).toEqual([]);
  });

  it('loads identity, friends, and all slices on cold start, falling back on individual pull failures', async () => {
    bridge.__setFriends([
      { userId: BOB, username: 'bob', status: 'accepted', identity: UNVERIFIED_IDENTITY },
    ]);
    bridge.__deliverMessage({ id: 'dm_1', peerUserId: BOB, authorUserId: BOB, content: 'hello' });
    bridge.__failNext('getFriends', 'STORAGE_ERROR');

    await loadSession();

    expect(myUserId()).toBe(SELF);
    expect(useStore.getState().friends).toEqual([]);
    expect(useStore.getState().messages.map(m => m.id)).toEqual(['dm_1']);
  });

  it('loads the session on `authStateChanged: authenticated` and clears it on `loggedOut`', async () => {
    expect(sessionStatus()).toBe('signedOut');

    await applyObscuraEvent({ type: 'authStateChanged', state: 'authenticated' });
    expect(useStore.getState().session).toEqual({
      status: 'signedIn',
      me: { userId: SELF, username: 'me', deviceId: DEVICE },
      role: 'primary',
    });

    bridge.__calls.length = 0;
    await applyObscuraEvent({ type: 'authStateChanged', state: 'authenticated' });
    expect(bridge.__calls).not.toContain('getUserId');

    session();
    await applyObscuraEvent({ type: 'authStateChanged', state: 'loggedOut' });
    expect(sessionStatus()).toBe('signedOut');
    expect(myUserId()).toBeNull();
  });

  it('refreshes the friend graph after friendsChanged', async () => {
    bridge.__setFriends([
      { userId: BOB, username: 'bob', status: 'accepted', identity: UNVERIFIED_IDENTITY },
    ]);
    useStore.setState({ friends: [] });

    await applyObscuraEvent({ type: 'friendsChanged' });

    expect(useStore.getState().friends.map(f => f.username)).toEqual(['bob']);
  });

  it('registers a push token when one arrives while authenticated and ignores it when signed out', async () => {
    await applyObscuraEvent({ type: 'pushTokenReceived', token: 'token-unauthed' });
    expect(bridge.__registeredPushToken()).toBeNull();

    session();
    await applyObscuraEvent({ type: 'pushTokenReceived', token: 'token-abcdefgh' });
    expect(bridge.__registeredPushToken()).toBe('token-abcdefgh');
  });

  it('swallows event handler and bootstrap failures rather than rejecting', async () => {
    session();
    bridge.__failNext('getFriends', 'STORAGE_ERROR');
    await applyObscuraEvent({ type: 'friendsChanged' });

    bridge.__failNext('registerPushToken', 'STORAGE_ERROR');
    await applyObscuraEvent({ type: 'pushTokenReceived', token: 'tok' });

    useStore.setState({ session: { status: 'booting' } });
    bridge.__failNext('getAuthState', 'STORAGE_ERROR');
    await bootstrapAuthState();
    expect(sessionStatus()).toBe('signedOut');
  });
});

describe('session bootstrap', () => {
  it('bootstraps into the right session, starts sessions, and gates startup permission requests', async () => {
    useStore.setState({ session: { status: 'booting' } });
    await bootstrapAuthState();
    expect(myUserId()).toBe(SELF);

    resetSession();
    useStore.setState({ session: { status: 'booting' } });
    await bridge.logout();
    bridge.__calls.length = 0;
    await bootstrapAuthState();
    expect(sessionStatus()).toBe('signedOut');
    expect(bridge.__calls).not.toContain('getUserId');

    // The core authenticated but reports no identity: there is no session to enter.
    await expect(startSession()).rejects.toThrow('could not be loaded');
    expect(sessionStatus()).toBe('signedOut');

    bridge.__authenticate({ userId: SELF, username: 'me', deviceId: DEVICE });
    await startSession();
    expect(myUserId()).toBe(SELF);

    expect(shouldRequestStartupPermissions(true, 'connected', false)).toBe(true);
    expect(shouldRequestStartupPermissions(false, 'connected', false)).toBe(false);
    expect(shouldRequestStartupPermissions(true, 'disconnected', false)).toBe(false);
    expect(shouldRequestStartupPermissions(true, 'connected', true)).toBe(false);
  });

  it('enters no session when the core reports an incomplete identity', async () => {
    bridge.__failNext('getUserId', 'ERR', 'no uid');
    await expect(loadSession()).resolves.toBe(false);
    expect(sessionStatus()).toBe('signedOut');
  });
});
