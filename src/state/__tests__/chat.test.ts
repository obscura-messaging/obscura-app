import { markSeen, nextPeerTypingState, notifyTyping, sendChatMessage } from '../chat';
import { refreshMessages } from '../refresh';
import { loadSession } from '../session';
import { resetSession, useStore } from '../store';
import { Obscura, type Friend } from '../../native/ObscuraModule';
import { UNVERIFIED_IDENTITY } from '../../domain/friends';
import { getFakeBridge } from '../../native/__fixtures__/reactNativeMock';
import { getJsLog } from '../../utils/log';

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
  bridge.__reset();
  bridge.__authenticate({ userId: ALICE, username: 'alice', deviceId: DEVICE });
});

describe('sendChatMessage', () => {
  it('stops typing, sends the message, and refreshes the message slice', async () => {
    bridge.__setFriends([BOB]);
    await loadSession();

    await sendChatMessage(BOB.userId, 'hello bob');

    expect(bridge.__calls).toContain('stopTyping');
    expect(await Obscura.getConversationItems()).toEqual([
      expect.objectContaining({ peerUserId: BOB.userId, kind: 'message', content: 'hello bob' }),
    ]);
    expect(useStore.getState().messages).toEqual([
      expect.objectContaining({ peerUserId: BOB.userId, kind: 'message', content: 'hello bob' }),
    ]);
  });

  it('still sends and refreshes messages when stopTyping fails', async () => {
    bridge.__setFriends([BOB]);
    await loadSession();
    bridge.__failNext('stopTyping', 'SEND_FAILED', 'stop typing boom');

    await sendChatMessage(BOB.userId, 'still sent');

    expect(getJsLog().some(l => l.includes('[typing.stop] stop typing boom'))).toBe(true);
    expect(useStore.getState().messages).toEqual([
      expect.objectContaining({ peerUserId: BOB.userId, kind: 'message', content: 'still sent' }),
    ]);
  });
});

describe('sendChatMessage offline', () => {
  it('stores the message as sending without waiting for the typing signal', async () => {
    bridge.__setFriends([BOB]);
    await loadSession();
    bridge.__setUnreachable([BOB.userId]);
    const releaseTyping = bridge.__deferNext('stopTyping');

    await sendChatMessage(BOB.userId, 'later');

    expect(useStore.getState().messages).toEqual([
      expect.objectContaining({ content: 'later', delivery: 'sending' }),
    ]);
    releaseTyping();
  });

  it('rejects a message to someone who is not a friend and stores nothing', async () => {
    await expect(sendChatMessage(BOB.userId, 'hi')).rejects.toMatchObject({
      code: 'INVALID_ARGUMENT',
    });
    expect(await Obscura.getConversationItems()).toEqual([]);
  });
});

describe('markSeen', () => {
  it('marks the entry through the bridge and refreshes messages', async () => {
    bridge.__setFriends([BOB]);
    await loadSession();
    bridge.__deliverMessage({
      id: 'dm_1',
      peerUserId: BOB.userId,
      authorUserId: BOB.userId,
      content: 'hi',
    });
    await refreshMessages();
    expect(useStore.getState().messages[0].viewedAt).toBeNull();

    await markSeen('dm_1');

    expect((await Obscura.getConversationItems())[0].viewedAt).toEqual(expect.any(Number));
    expect(typeof useStore.getState().messages[0].viewedAt).toBe('number');
  });
});

describe('notifyTyping & nextPeerTypingState', () => {
  it('sends sendTyping on non-empty input, stopTyping when cleared, and logs failures without throwing', async () => {
    await notifyTyping(BOB.userId, '', '');
    await notifyTyping(BOB.userId, '', 'h');
    await notifyTyping(BOB.userId, 'h', 'hi');
    await notifyTyping(BOB.userId, 'hi', '');

    expect(bridge.__calls.filter(c => c === 'sendTyping')).toHaveLength(2);
    expect(bridge.__calls.filter(c => c === 'stopTyping')).toHaveLength(1);

    bridge.__failNext('sendTyping', 'SEND_FAILED', 'send typing err');
    bridge.__failNext('stopTyping', 'SEND_FAILED', 'stop typing err');
    await notifyTyping(BOB.userId, '', 'h');
    await notifyTyping(BOB.userId, 'h', '');
    expect(getJsLog().some(l => l.includes('[typing.send] send typing err'))).toBe(true);
    expect(getJsLog().some(l => l.includes('[typing.stop] stop typing err'))).toBe(true);
  });

  it('updates peer typing state on typingChanged for that peer and resets on directMessage receipt', () => {
    expect(
      nextPeerTypingState(false, BOB.userId, {
        type: 'typingChanged',
        peerUserId: BOB.userId,
        typing: true,
      }),
    ).toBe(true);
    expect(
      nextPeerTypingState(true, BOB.userId, {
        type: 'typingChanged',
        peerUserId: 'other-peer',
        typing: false,
      }),
    ).toBe(true);
    expect(
      nextPeerTypingState(false, BOB.userId, {
        type: 'typingChanged',
        peerUserId: 'other-peer',
        typing: true,
      }),
    ).toBe(false);
    expect(
      nextPeerTypingState(true, BOB.userId, {
        type: 'contentReceived',
        kind: 'story',
      }),
    ).toBe(true);
    expect(
      nextPeerTypingState(true, BOB.userId, {
        type: 'contentReceived',
        kind: 'directMessage',
      }),
    ).toBe(false);
    expect(
      nextPeerTypingState(true, BOB.userId, {
        type: 'deliveryChanged',
        kind: 'directMessage',
      }),
    ).toBe(true);
    expect(
      nextPeerTypingState(true, BOB.userId, {
        type: 'friendsChanged',
      }),
    ).toBe(true);
  });
});
