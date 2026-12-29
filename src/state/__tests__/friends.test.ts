import { getFriendCode, refreshFriends, saveOwnProfile } from '../friends';
import { resetSession, useStore } from '../store';
import { signInAs } from './support';
import { UNVERIFIED_IDENTITY } from '../../domain/friends';
import { Obscura } from '../../native/ObscuraModule';
import { getFakeBridge } from '../../native/__fixtures__/reactNativeMock';

const bridge = getFakeBridge();

const SELF = '11111111-1111-4111-8111-111111111111';
const DEVICE = 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa';
const BOB = '22222222-2222-4222-8222-222222222222';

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

describe('getFriendCode', () => {
  it('fetches the friend code', async () => {
    expect(await getFriendCode()).toBe(`${SELF}:me`);
  });
});

describe('saveOwnProfile', () => {
  it('updates the profile through the bridge and refreshes profiles', async () => {
    signInAs({ userId: SELF, username: 'me', deviceId: DEVICE });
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
