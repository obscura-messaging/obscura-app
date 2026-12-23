import { Platform } from 'react-native';
import { Camera } from 'react-native-vision-camera';
import {
  useStore,
  refreshMessages,
  refreshStories,
  refreshProfiles,
  markSeen,
  saveOwnProfile,
  applyObscuraEvent,
  loadSession,
  refreshFriends,
  resetSession,
  logout,
  flushOutboxFromStore,
  sweepAndRefresh,
  subscribeToLaunchScreen,
  loadDebugLog,
  copyToClipboard,
  getFriendCode,
  bootstrapAuthState,
  startSession,
  shouldRequestStartupPermissions,
} from '../store';
import { myUserId, sessionStatus, signInAs } from './support';
import { UNVERIFIED_IDENTITY } from '../../domain/friends';
import { canPromptFor, requestStartupPermissions } from '../permissions';
import { Obscura, type ConnectionState, type EntryModel } from '../../native/ObscuraModule';
import { getFakeBridge } from '../../native/__fixtures__/reactNativeMock';
import { openPixViewer } from '../../navigation/openPixViewer';
import { logError } from '../../utils/log';

jest.mock('react-native-vision-camera', () => ({
  Camera: {
    getCameraPermissionStatus: jest.fn(() => 'not-determined'),
    requestCameraPermission: jest.fn(async () => 'granted'),
    getMicrophonePermissionStatus: jest.fn(() => 'not-determined'),
    requestMicrophonePermission: jest.fn(async () => 'granted'),
  },
}));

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

describe('refreshFriends', () => {
  it('pulls every relationship, whatever its status', async () => {
    bridge.__setFriends([
      { userId: BOB, username: 'bob', status: 'accepted', identity: UNVERIFIED_IDENTITY },
      {
        userId: 'carol',
        username: 'carol',
        status: 'pending_received',
        identity: UNVERIFIED_IDENTITY,
      },
    ]);

    await refreshFriends();

    expect(useStore.getState().friends.map(f => f.username)).toEqual(['bob', 'carol']);
  });

  it('ignores an out-of-order earlier getFriends response when a newer refresh finishes first', async () => {
    const bob = {
      userId: BOB,
      username: 'bob',
      status: 'accepted' as const,
      identity: UNVERIFIED_IDENTITY,
    };
    const carol = {
      userId: 'carol',
      username: 'carol',
      status: 'accepted' as const,
      identity: UNVERIFIED_IDENTITY,
    };
    let resolveFirst!: (value: (typeof bob)[]) => void;
    let resolveSecond!: (value: (typeof bob)[]) => void;
    const spy = jest
      .spyOn(bridge, 'getFriends')
      .mockImplementationOnce(
        () =>
          new Promise(r => {
            resolveFirst = r;
          }),
      )
      .mockImplementationOnce(
        () =>
          new Promise(r => {
            resolveSecond = r;
          }),
      );

    try {
      const first = refreshFriends();
      const second = refreshFriends();
      resolveSecond([bob, carol]);
      await second;
      expect(useStore.getState().friends.map(f => f.username)).toEqual(['bob', 'carol']);

      resolveFirst([bob]);
      await first;
      expect(useStore.getState().friends.map(f => f.username)).toEqual(['bob', 'carol']);
    } finally {
      spy.mockRestore();
    }
  });

  it('propagates getFriends failures to callers', async () => {
    bridge.__failNext('getFriends', 'STORAGE_ERROR', 'db locked');

    await expect(refreshFriends()).rejects.toThrow('db locked');
  });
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

  it('discards stale in-flight getMessages, getStories, and getProfiles responses across resetSession/logout', async () => {
    session();
    bridge.__deliverMessage({
      id: 'stale_m',
      peerUserId: BOB,
      authorUserId: BOB,
      content: 'stale',
    });
    bridge.__deliverStory({ id: 'stale_s', authorUserId: BOB, content: 'stale' });
    bridge.__deliverProfile({ userId: BOB, displayName: 'Stale', bio: '' });

    const releaseMessages = bridge.__deferNext('getMessages');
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

describe('seen receipts & profile writes', () => {
  it('markSeen marks the entry through the bridge and refreshes messages', async () => {
    session();
    bridge.__deliverMessage({ id: 'dm_1', peerUserId: BOB, authorUserId: BOB, content: 'hi' });
    await refreshMessages();
    expect(useStore.getState().messages[0].viewedAt).toBeNull();

    await markSeen('dm_1');

    expect((await Obscura.getMessages())[0].viewedAt).toEqual(expect.any(Number));
    expect(typeof useStore.getState().messages[0].viewedAt).toBe('number');
  });

  it('saveOwnProfile updates the profile through the bridge and refreshes profiles', async () => {
    session();
    bridge.__setFriends([
      { userId: BOB, username: 'bob', status: 'accepted', identity: UNVERIFIED_IDENTITY },
    ]);

    await saveOwnProfile('Alice', 'In Wonderland');

    expect(await Obscura.getProfiles()).toEqual([
      expect.objectContaining({ userId: SELF, displayName: 'Alice', bio: 'In Wonderland' }),
    ]);
    expect(useStore.getState().profiles).toEqual([
      expect.objectContaining({ userId: SELF, displayName: 'Alice', bio: 'In Wonderland' }),
    ]);
  });
});

describe('slice refresh & coalescing', () => {
  it('refreshes messages, stories, and profiles from the bridge', async () => {
    bridge.__deliverMessage({ id: 'dm_1', peerUserId: BOB, authorUserId: BOB, content: 'hello' });
    bridge.__deliverStory({ id: 's_1', authorUserId: BOB, content: 'my day' });
    bridge.__deliverProfile({ userId: BOB, displayName: 'Bob', bio: 'hi' });

    await Promise.all([refreshMessages(), refreshStories(), refreshProfiles()]);

    expect(useStore.getState().messages.map(m => m.id)).toEqual(['dm_1']);
    expect(useStore.getState().stories.map(s => s.id)).toEqual(['s_1']);
    expect(useStore.getState().profiles.map(p => p.userId)).toEqual([BOB]);
  });

  it('coalesces concurrent refreshMessages calls so in-flight arrivals are not lost', async () => {
    session();
    const firstRefresh = refreshMessages();
    bridge.__deliverMessage({
      id: 'dm_race',
      peerUserId: BOB,
      authorUserId: BOB,
      content: 'arrived during refresh',
    });
    await Promise.all([firstRefresh, refreshMessages()]);

    expect(useStore.getState().messages.map(m => m.id)).toEqual(['dm_race']);
  });

  it('coalesces concurrent refreshStories, refreshProfiles, flushOutboxFromStore, and sweepAndRefresh calls into at most one in-flight + one trailing pass', async () => {
    bridge.__setSweepResult(['story']);
    bridge.__calls.length = 0;

    await Promise.all([refreshStories(), refreshStories(), refreshStories()]);
    expect(bridge.__calls.filter(c => c === 'getStories')).toHaveLength(2);

    bridge.__calls.length = 0;
    await Promise.all([refreshProfiles(), refreshProfiles(), refreshProfiles()]);
    expect(bridge.__calls.filter(c => c === 'getProfiles')).toHaveLength(2);

    bridge.__calls.length = 0;
    await Promise.all([flushOutboxFromStore(), flushOutboxFromStore(), flushOutboxFromStore()]);
    expect(bridge.__calls.filter(c => c === 'flushOutbox')).toHaveLength(2);

    bridge.__calls.length = 0;
    await Promise.all([sweepAndRefresh(), sweepAndRefresh(), sweepAndRefresh()]);
    expect(bridge.__calls.filter(c => c === 'sweepExpired')).toHaveLength(2);
  });

  it('swallows refresh, flushOutbox, sweepExpired, event handler, and bootstrap failures rather than rejecting', async () => {
    session();
    bridge.__failNext('getMessages', 'STORAGE_ERROR');
    bridge.__failNext('getStories', 'STORAGE_ERROR');
    bridge.__failNext('getProfiles', 'STORAGE_ERROR');
    bridge.__failNext('flushOutbox', 'STORAGE_ERROR');
    bridge.__failNext('sweepExpired', 'STORAGE_ERROR');

    await expect(
      Promise.all([
        refreshMessages(),
        refreshStories(),
        refreshProfiles(),
        flushOutboxFromStore(),
        sweepAndRefresh(),
      ]),
    ).resolves.toBeDefined();

    bridge.__failNext('getFriends', 'STORAGE_ERROR');
    await applyObscuraEvent({ type: 'friendsChanged' });

    bridge.__failNext('registerPushToken', 'STORAGE_ERROR');
    await applyObscuraEvent({ type: 'pushTokenReceived', token: 'tok' });

    bridge.__failNext('getLaunchIntent', 'STORAGE_ERROR');
    const off = subscribeToLaunchScreen(() => {});
    await Promise.resolve();
    off();

    useStore.setState({ session: { status: 'booting' } });
    bridge.__failNext('getAuthState', 'STORAGE_ERROR');
    await bootstrapAuthState();
    expect(sessionStatus()).toBe('signedOut');
  });
});

describe('event and lifecycle sync triggers', () => {
  it('refreshes all slices, flushes outbox, and sweeps expired on reconnect', async () => {
    session();
    bridge.__deliverMessage({ id: 'dm_1', peerUserId: BOB, authorUserId: BOB, content: 'hello' });

    await applyObscuraEvent({ type: 'connectionChanged', state: 'connected' });

    expect(useStore.getState().connState).toBe('connected');
    expect(useStore.getState().messages.map(m => m.id)).toEqual(['dm_1']);
    expect(bridge.__calls).toContain('flushOutbox');
    expect(bridge.__calls).toContain('sweepExpired');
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

  it('refreshes and sweeps on foreground, flushing outbox only while connected', async () => {
    session();
    bridge.__deliverMessage({ id: 'dm_1', peerUserId: BOB, authorUserId: BOB, content: 'hello' });

    useStore.setState({ connState: 'disconnected' });
    bridge.__calls.length = 0;
    await applyObscuraEvent({ type: 'appStateChanged', state: 'active' });
    expect(useStore.getState().messages.map(m => m.id)).toEqual(['dm_1']);
    expect(bridge.__calls).toContain('sweepExpired');
    expect(bridge.__calls).not.toContain('flushOutbox');

    useStore.setState({ connState: 'connected' });
    bridge.__calls.length = 0;
    await applyObscuraEvent({ type: 'appStateChanged', state: 'active' });
    expect(bridge.__calls).toContain('flushOutbox');
    expect(bridge.__calls).toContain('sweepExpired');
  });

  it('does not sync on background', async () => {
    session();
    const callsBefore = bridge.__calls.length;

    await applyObscuraEvent({ type: 'appStateChanged', state: 'background' });

    expect(bridge.__calls.slice(callsBefore)).toEqual([]);
  });

  it.each<[EntryModel, 'getMessages' | 'getStories' | 'getProfiles']>([
    ['directMessage', 'getMessages'],
    ['pix', 'getMessages'],
    ['seen', 'getMessages'],
    ['story', 'getStories'],
    ['profile', 'getProfiles'],
  ])('refreshes only the affected slice on messageReceived (%s)', async (model, expectedCall) => {
    session();
    bridge.__deliverMessage({ id: 'dm_1', peerUserId: BOB, authorUserId: BOB, content: 'hello' });
    bridge.__deliverStory({ id: 's_1', authorUserId: BOB, content: 'story' });
    bridge.__deliverProfile({ userId: BOB, displayName: 'Bobby' });
    bridge.__calls.length = 0;

    await applyObscuraEvent({ type: 'messageReceived', model });

    expect(bridge.__calls).toEqual([expectedCall]);
    expect(useStore.getState().messages.map(m => m.id)).toEqual(
      expectedCall === 'getMessages' ? ['dm_1'] : [],
    );
    expect(useStore.getState().stories.map(s => s.id)).toEqual(
      expectedCall === 'getStories' ? ['s_1'] : [],
    );
    expect(useStore.getState().profiles.map(p => p.displayName)).toEqual(
      expectedCall === 'getProfiles' ? ['Bobby'] : [],
    );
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
});

describe('launch intent, debug log, clipboard & friend code helpers', () => {
  it('delivers both cold-start getLaunchIntent and warm launchedFrom events via subscribeToLaunchScreen', async () => {
    bridge.launchIntent = { screen: 'ChatList' };
    const screens: string[] = [];

    const off = subscribeToLaunchScreen(s => screens.push(s));
    await Promise.resolve();
    expect(screens).toEqual(['ChatList']);

    bridge.__emit({ type: 'friendsChanged' });
    bridge.__emit({ type: 'launchedFrom', screen: 'Profile' });
    expect(screens).toEqual(['ChatList', 'Profile']);

    off();
    bridge.__emit({ type: 'launchedFrom', screen: 'Camera' });
    expect(screens).toEqual(['ChatList', 'Profile']);

    bridge.launchIntent = null;
    const offNull = subscribeToLaunchScreen(s => screens.push(s));
    await Promise.resolve();
    expect(screens).toEqual(['ChatList', 'Profile']);
    offNull();

    bridge.__failNext('getUserId', 'ERR', 'no uid');
    await expect(loadSession()).resolves.toBe(false);
    expect(sessionStatus()).toBe('signedOut');
  });

  it('combines native and JS debug logs newest-first, copies to clipboard, and fetches the friend code', async () => {
    bridge.debugLog = ['00:00:01 Native boot'];
    logError('test.tag', new Error('first'));
    logError('test.tag', new Error('second'));

    const lines = await loadDebugLog();
    expect(lines[0]).toBe('00:00:01 Native boot');
    expect(lines[1]).toContain('[test.tag] second');
    expect(lines[2]).toContain('[test.tag] first');

    await copyToClipboard('copied-text');
    expect(bridge.clipboard).toBe('copied-text');

    expect(await getFriendCode()).toBe(`${SELF}:me`);
  });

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

    const navigate = jest.fn();
    openPixViewer({ navigate } as any, { userId: BOB, username: 'bob' }, []);
    expect(navigate).not.toHaveBeenCalled();
    openPixViewer({ navigate } as any, { userId: BOB, username: 'bob' }, [
      { id: 'p2', sentAt: 200 },
      { id: 'p1', sentAt: 100 },
    ]);
    expect(navigate).toHaveBeenCalledWith('MediaViewer', {
      mode: 'pix',
      userId: BOB,
      username: 'bob',
      entryIds: ['p1', 'p2'],
    });
  });
});

describe('permissions', () => {
  afterEach(() => {
    (Platform as { OS: string }).OS = 'ios';
  });

  it('prompts for not-determined on any platform, and for denied only on Android', () => {
    (Platform as { OS: string }).OS = 'ios';
    expect(canPromptFor('not-determined')).toBe(true);
    expect(canPromptFor('denied')).toBe(false);
    expect(canPromptFor('granted')).toBe(false);

    (Platform as { OS: string }).OS = 'android';
    expect(canPromptFor('not-determined')).toBe(true);
    expect(canPromptFor('denied')).toBe(true);
    expect(canPromptFor('granted')).toBe(false);
  });

  it('requests camera, microphone, and push permissions only when statuses require prompting', async () => {
    (Camera.getCameraPermissionStatus as jest.Mock).mockReturnValueOnce('not-determined');
    (Camera.getMicrophonePermissionStatus as jest.Mock).mockReturnValueOnce('not-determined');
    (Camera.requestCameraPermission as jest.Mock).mockClear();
    (Camera.requestMicrophonePermission as jest.Mock).mockClear();
    bridge.__calls.length = 0;

    await requestStartupPermissions();

    expect(Camera.requestCameraPermission).toHaveBeenCalledTimes(1);
    expect(Camera.requestMicrophonePermission).toHaveBeenCalledTimes(1);
    expect(bridge.__calls).toContain('requestPushPermission');

    (Camera.getCameraPermissionStatus as jest.Mock).mockReturnValueOnce('granted');
    (Camera.getMicrophonePermissionStatus as jest.Mock).mockReturnValueOnce('granted');
    (Camera.requestCameraPermission as jest.Mock).mockClear();
    (Camera.requestMicrophonePermission as jest.Mock).mockClear();
    bridge.__calls.length = 0;

    await requestStartupPermissions();

    expect(Camera.requestCameraPermission).not.toHaveBeenCalled();
    expect(Camera.requestMicrophonePermission).not.toHaveBeenCalled();
    expect(bridge.__calls).toContain('requestPushPermission');
  });
});
