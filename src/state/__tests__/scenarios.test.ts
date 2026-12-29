import {
  useStore,
  loadSession,
  sweepAndRefresh,
  applyObscuraEvent,
  addFriend,
  acceptFriend,
  removeFriend,
  markSeen,
  resetSession,
} from '../store';
import { logIn, linkThisDevice } from '../login';
import { sendCapture, type Capture } from '../media';
import { activityPreview, chatTimeline, friendActivities } from '../../domain/chats';
import { onObscuraEvent, type Friend, type ObscuraEvent } from '../../native/ObscuraModule';
import { UNVERIFIED_IDENTITY } from '../../domain/friends';
import { getFakeBridge } from '../../native/__fixtures__/reactNativeMock';
import { role } from './support';

const bridge = getFakeBridge();

const ALICE = '11111111-1111-4111-8111-111111111111';
const DEVICE = 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa';
const BOB: Friend = {
  userId: '22222222-2222-4222-8222-222222222222',
  username: 'bob',
  status: 'accepted',
  identity: UNVERIFIED_IDENTITY,
};

beforeEach(() => {
  resetSession();
  bridge.__authenticate({ userId: ALICE, username: 'alice', deviceId: DEVICE });
});

describe('Scenario 1: device relink + friend handshake', () => {
  it('wipes a mismatched device, links as secondary, then manages friends on primary', async () => {
    bridge.__setLoginScenario('deviceMismatch', 'linkRequired');

    expect(await logIn('alice', 'password-1234')).toBe('linkRequired');

    const codes: string[] = [];
    const linking = linkThisDevice('alice', 'password-1234', code => codes.push(code));
    await Promise.resolve();
    expect(codes).toHaveLength(1);
    bridge.__approvePendingLink();
    await linking;

    await loadSession();
    expect(useStore.getState().session).toEqual({
      status: 'signedIn',
      me: { userId: ALICE, username: 'alice', deviceId: DEVICE },
      role: 'linked',
    });

    // Switch to primary and run the friend lifecycle through store actions.
    bridge.__setPrimary(true);
    await loadSession();
    expect(role()).toBe('primary');

    await addFriend('obscura:friend:bob-code');
    expect(useStore.getState().friends).toEqual([
      expect.objectContaining({ status: 'pending_sent', identity: UNVERIFIED_IDENTITY }),
    ]);

    const pendingId = useStore.getState().friends[0].userId;
    bridge.__setFriends([
      {
        userId: pendingId,
        username: 'bob',
        status: 'pending_received',
        identity: UNVERIFIED_IDENTITY,
      },
    ]);
    await acceptFriend(pendingId);
    expect(useStore.getState().friends[0].status).toBe('accepted');

    await removeFriend(pendingId);
    expect(useStore.getState().friends).toEqual([]);
  });
});

describe('Scenario 2: offline capture -> delivery -> peer seen receipt -> expiry sweep refresh', () => {
  it('shows an offline capture as sending until delivered, deletes temp files, updates activity on seen receipt, and refreshes slices touched by sweepExpired', async () => {
    bridge.__setFriends([BOB]);
    await loadSession();

    // 1. Alice captures a photo while Bob is unreachable.
    bridge.__setUnreachable([BOB.userId]);
    const capture: Capture = {
      path: '/fake/shot.jpg',
      mediaType: 'photo',
      caption: 'secret',
      displayDuration: 5,
    };
    await sendCapture(capture, [BOB], true);

    expect(bridge.deletedFiles).toContain('/fake/shot.jpg');
    expect(useStore.getState().messages).toHaveLength(1);
    expect(useStore.getState().stories).toEqual([expect.objectContaining({ delivery: 'sending' })]);

    const [pixEntry] = useStore.getState().messages;
    if (pixEntry.kind !== 'pix') throw new Error('Expected pix entry');
    let [bobActivity] = friendActivities(
      useStore.getState().friends,
      ALICE,
      useStore.getState().messages,
    );
    expect(activityPreview(bobActivity, ALICE)).toEqual({
      text: 'Pix sending…',
      highlight: false,
    });

    // 2. Bob becomes reachable: the core delivers and reports each model.
    const events: ObscuraEvent[] = [];
    const off = onObscuraEvent(e => events.push(e));
    bridge.__setUnreachable([]);
    bridge.__deliverOwed();
    off();
    expect(events).toEqual([
      { type: 'deliveryChanged', model: 'pix' },
      { type: 'deliveryChanged', model: 'story' },
    ]);
    await Promise.all(events.map(applyObscuraEvent));

    expect(useStore.getState().stories).toEqual([expect.objectContaining({ delivery: 'sent' })]);
    [bobActivity] = friendActivities(
      useStore.getState().friends,
      ALICE,
      useStore.getState().messages,
    );
    expect(activityPreview(bobActivity, ALICE)).toEqual({
      text: 'Pix sent',
      highlight: false,
    });

    // 3. Bob opens the pix and his seen receipt arrives for Alice.
    const viewedAt = pixEntry.sentAt + 5_000;
    bridge.__deliverSeen({
      entryId: pixEntry.id,
      senderUserId: BOB.userId,
      viewedAt,
      sentAt: viewedAt,
    });
    await applyObscuraEvent({ type: 'messageReceived', model: 'seen' });

    expect(useStore.getState().messages[0].viewedAt).toBe(viewedAt);
    [bobActivity] = friendActivities(
      useStore.getState().friends,
      ALICE,
      useStore.getState().messages,
    );
    expect(activityPreview(bobActivity, ALICE)).toEqual({ text: 'Pix opened', highlight: false });

    // 4. Native sweep erases the expired pix and reports 'pix' as touched; sweepAndRefresh reloads the slice.
    bridge.messages = [];
    bridge.__setSweepResult(['pix']);
    await sweepAndRefresh();

    expect(useStore.getState().messages).toEqual([]);
  });
});

describe('Scenario 3: incoming pix viewed locally', () => {
  it('highlights an incoming unopened pix in activityPreview until markSeen marks it viewed', async () => {
    bridge.__setFriends([BOB]);
    await loadSession();

    bridge.__deliverPix({
      id: 'pix_in_1',
      peerUserId: BOB.userId,
      authorUserId: BOB.userId,
      attachment: { id: 'att_1', mediaType: 'photo' },
      caption: 'look!',
      displayDuration: 5,
    });
    await applyObscuraEvent({ type: 'messageReceived', model: 'pix' });

    let [activity] = friendActivities(
      useStore.getState().friends,
      ALICE,
      useStore.getState().messages,
    );
    expect(activity.unopenedPix).toHaveLength(1);
    expect(activityPreview(activity, ALICE)).toEqual({
      text: 'New pix · tap to view',
      highlight: true,
    });
    expect(chatTimeline(useStore.getState().messages, BOB.userId, ALICE)).toEqual([
      {
        kind: 'pix',
        id: 'pix_in_1',
        sentAt: expect.any(Number),
        status: 'received_new',
      },
    ]);

    await markSeen(activity.unopenedPix[0].id);

    [activity] = friendActivities(useStore.getState().friends, ALICE, useStore.getState().messages);
    expect(activity.unopenedPix).toHaveLength(0);
    expect(activityPreview(activity, ALICE)).toEqual({ text: 'Pix viewed', highlight: false });
    // Once a received pix is seen, the chat timeline hides it immediately even before the 15m sweep.
    expect(chatTimeline(useStore.getState().messages, BOB.userId, ALICE)).toEqual([]);
  });
});
