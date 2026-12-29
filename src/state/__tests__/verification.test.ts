import { UNVERIFIED_IDENTITY, type Friend } from '../../domain/friends';
import { getFakeBridge } from '../../native/__fixtures__/reactNativeMock';
import { getJsLog } from '../../utils/log';
import { applyObscuraEvent, loadSession } from '../session';
import { resetSession, useStore } from '../store';
import {
  acknowledgeIdentityChange,
  clearVerified,
  loadSafetyNumber,
  markVerified,
} from '../verification';

const bridge = getFakeBridge();

const ALICE = '11111111-1111-4111-8111-111111111111';
const DEVICE = 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa';
const BOB: Friend = {
  userId: '22222222-2222-4222-8222-222222222222',
  username: 'bob',
  status: 'accepted',
  identity: UNVERIFIED_IDENTITY,
};
const NUMBER = '0'.repeat(30) + '1'.repeat(30);
const NEW_NUMBER = '2'.repeat(60);

const bobIdentity = () => useStore.getState().friends.find(f => f.userId === BOB.userId)?.identity;

beforeEach(async () => {
  resetSession();
  bridge.__reset();
  bridge.__authenticate({ userId: ALICE, username: 'alice', deviceId: DEVICE });
  bridge.friends = [BOB];
  await loadSession();
});

describe('safety numbers', () => {
  it('loads the number as twelve groups', async () => {
    bridge.__setIdentityKnown(BOB.userId, NUMBER);
    const number = await loadSafetyNumber(BOB.userId);
    expect(number.groups).toHaveLength(12);
    expect(number.groups.join('')).toBe(NUMBER);
  });

  it('rejects before any session with the friend, or on a malformed number', async () => {
    await expect(loadSafetyNumber(BOB.userId)).rejects.toMatchObject({ code: 'INVALID_ARGUMENT' });
    bridge.__setIdentityKnown(BOB.userId, '123');
    await expect(loadSafetyNumber(BOB.userId)).rejects.toThrow('Malformed safety number');
  });
});

describe('verification', () => {
  it('marks verified and clears it, refreshing friends each time', async () => {
    bridge.__setIdentityKnown(BOB.userId, NUMBER);
    await markVerified(BOB.userId);
    expect(bobIdentity()).toEqual({ verification: 'verified', unacknowledgedChange: false });
    await clearVerified(BOB.userId);
    expect(bobIdentity()).toEqual(UNVERIFIED_IDENTITY);
  });

  it('still refreshes friends when the core rejects', async () => {
    bridge.__failNext('markVerified', 'STORAGE_ERROR');
    const calls = bridge.__calls.length;
    await expect(markVerified(BOB.userId)).rejects.toMatchObject({ code: 'STORAGE_ERROR' });
    expect(bridge.__calls.slice(calls)).toEqual(['markVerified', 'getFriends']);
  });

  it('logs rather than rejects when only the refresh fails', async () => {
    bridge.__setIdentityKnown(BOB.userId, NUMBER);
    bridge.__failNext('getFriends', 'STORAGE_ERROR');
    await expect(markVerified(BOB.userId)).resolves.toBeUndefined();
    expect(getJsLog().some(line => line.includes('friends.refresh'))).toBe(true);
  });

  it('shows a peer reset as a change since verification until acknowledged', async () => {
    bridge.__setIdentityKnown(BOB.userId, NUMBER);
    await markVerified(BOB.userId);

    bridge.__changeIdentity(BOB.userId, NEW_NUMBER);
    await applyObscuraEvent({ type: 'identityChanged' });
    expect(bobIdentity()).toEqual({
      verification: 'changedSinceVerified',
      unacknowledgedChange: true,
    });
    expect((await loadSafetyNumber(BOB.userId)).groups.join('')).toBe(NEW_NUMBER);

    await acknowledgeIdentityChange(BOB.userId);
    expect(bobIdentity()).toEqual({
      verification: 'changedSinceVerified',
      unacknowledgedChange: false,
    });

    await markVerified(BOB.userId);
    expect(bobIdentity()).toEqual({ verification: 'verified', unacknowledgedChange: false });
  });
});
