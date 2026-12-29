import { UNVERIFIED_IDENTITY } from '../../domain/friends';
import { Obscura, onObscuraEvent, type ObscuraEvent } from '../ObscuraModule';
import { getFakeBridge } from '../__fixtures__/reactNativeMock';

const bridge = getFakeBridge();

describe('onObscuraEvent', () => {
  it('delivers native events and stops after unsubscribe', () => {
    const seen: ObscuraEvent[] = [];
    const off = onObscuraEvent(e => seen.push(e));

    bridge.__setConnectionState('connecting');
    expect(seen).toEqual([{ type: 'connectionChanged', state: 'connecting' }]);

    off();
    bridge.__setConnectionState('connected');

    expect(seen).toHaveLength(1);
    expect(bridge.__listenerCount()).toBe(0);
  });
});

describe('Obscura.getMessages', () => {
  it('transforms RawConversationItem into DirectMessageItem | PixItem, parses captionMeta, and normalizes mediaType', async () => {
    const boldMeta = {
      style: 'bold' as const,
      x: 0.5,
      y: 0.5,
      rot: 0,
      scale: 1,
      color: '#ffffff',
      font: 0,
    };

    bridge.messages = [
      {
        kind: 'message',
        id: 'dm_1',
        peerUserId: 'u_bob',
        authorUserId: 'u_bob',
        sentAt: 100,
        viewedAt: null,
        delivery: null,
        content: 'hello',
      },
      {
        kind: 'pix',
        id: 'pix_nested',
        peerUserId: 'u_bob',
        authorUserId: 'u_bob',
        sentAt: 200,
        viewedAt: 250,
        delivery: null,
        attachment: { id: 'att_1', mediaType: 'video' },
        caption: 'clip',
        captionMeta: JSON.stringify(boldMeta),
        displayDuration: 8,
      },
      {
        kind: 'pix',
        id: 'pix_photo',
        peerUserId: 'u_bob',
        authorUserId: 'u_self',
        sentAt: 300,
        viewedAt: null,
        delivery: 'sending',
        attachment: { id: 'att_2', mediaType: 'photo' },
        caption: null,
        captionMeta: 'invalid-json',
        displayDuration: 5,
      },
    ];

    const items = await Obscura.getMessages();

    expect(items).toEqual([
      {
        kind: 'message',
        id: 'dm_1',
        peerUserId: 'u_bob',
        authorUserId: 'u_bob',
        sentAt: 100,
        viewedAt: null,
        delivery: null,
        content: 'hello',
      },
      {
        kind: 'pix',
        id: 'pix_nested',
        peerUserId: 'u_bob',
        authorUserId: 'u_bob',
        sentAt: 200,
        viewedAt: 250,
        delivery: null,
        attachment: { id: 'att_1', mediaType: 'video' },
        caption: 'clip',
        captionMeta: boldMeta,
        displayDuration: 8,
      },
      {
        kind: 'pix',
        id: 'pix_photo',
        peerUserId: 'u_bob',
        authorUserId: 'u_self',
        sentAt: 300,
        viewedAt: null,
        delivery: 'sending',
        attachment: { id: 'att_2', mediaType: 'photo' },
        caption: null,
        captionMeta: null,
        displayDuration: 5,
      },
    ]);
  });

  it('rejects unknown mediaType values instead of coercing them to photo', async () => {
    bridge.messages = [
      {
        kind: 'pix',
        id: 'pix_bad_media',
        peerUserId: 'u_bob',
        authorUserId: 'u_self',
        sentAt: 300,
        viewedAt: null,
        delivery: null,
        attachment: { id: 'att_2', mediaType: 'image/jpeg' },
        caption: null,
        captionMeta: null,
        displayDuration: 5,
      },
    ];

    await expect(Obscura.getMessages()).rejects.toThrow('Invalid media type: image/jpeg');
  });
});

describe('Obscura.getStories', () => {
  it('transforms RawStoryItem into StoryItem, parses captionMeta, and handles null vs non-null attachments', async () => {
    const barMeta = { style: 'bar' as const, y: 0.4 };

    bridge.stories = [
      {
        id: 's_nested',
        authorUserId: 'u_bob',
        sentAt: 100,
        content: 'sunset',
        attachment: { id: 'att_1', mediaType: 'photo' },
        captionMeta: JSON.stringify(barMeta),
        delivery: null,
      },
      {
        id: 's_video',
        authorUserId: 'u_bob',
        sentAt: 200,
        content: 'movie',
        attachment: { id: 'att_2', mediaType: 'video' },
        captionMeta: null,
        delivery: 'sending',
      },
      {
        id: 's_null_att',
        authorUserId: 'u_bob',
        sentAt: 300,
        content: 'text only',
        attachment: null,
        captionMeta: null,
        delivery: null,
      },
      {
        id: 's_omitted_att',
        authorUserId: 'u_bob',
        sentAt: 400,
        content: 'also text only',
        captionMeta: null,
        delivery: null,
      },
    ];

    const stories = await Obscura.getStories();

    expect(stories).toEqual([
      {
        id: 's_nested',
        authorUserId: 'u_bob',
        sentAt: 100,
        content: 'sunset',
        attachment: { id: 'att_1', mediaType: 'photo' },
        captionMeta: barMeta,
        delivery: null,
      },
      {
        id: 's_video',
        authorUserId: 'u_bob',
        sentAt: 200,
        content: 'movie',
        attachment: { id: 'att_2', mediaType: 'video' },
        captionMeta: null,
        delivery: 'sending',
      },
      {
        id: 's_null_att',
        authorUserId: 'u_bob',
        sentAt: 300,
        content: 'text only',
        attachment: null,
        captionMeta: null,
        delivery: null,
      },
      {
        id: 's_omitted_att',
        authorUserId: 'u_bob',
        sentAt: 400,
        content: 'also text only',
        attachment: null,
        captionMeta: null,
        delivery: null,
      },
    ]);
  });
});

describe('error code propagation', () => {
  it('propagates native rejection codes on one-shot failures without poisoning subsequent calls', async () => {
    bridge.__setFriends([
      { userId: 'u_bob', username: 'bob', status: 'accepted', identity: UNVERIFIED_IDENTITY },
    ]);
    bridge.__failNext('sendMessage', 'STORAGE_ERROR', 'disk full');

    await expect(Obscura.sendMessage('u_bob', 'hi')).rejects.toMatchObject({
      code: 'STORAGE_ERROR',
    });
    await expect(Obscura.sendMessage('u_bob', 'hi again')).resolves.toEqual(expect.any(String));
  });

  it('forwards non-function property reads through the Obscura proxy', () => {
    expect((Obscura as unknown as { clipboard: string | null }).clipboard).toBeNull();
  });
});

describe('preferences', () => {
  it('stores, reads, and removes string preferences by key', async () => {
    await expect(Obscura.getPreference('theme.palette')).resolves.toBeNull();

    await Obscura.setPreference('theme.palette', 'Grape');
    await expect(Obscura.getPreference('theme.palette')).resolves.toBe('Grape');

    await Obscura.setPreference('theme.palette', null);
    await expect(Obscura.getPreference('theme.palette')).resolves.toBeNull();
  });

  it('rejects blank preference keys', async () => {
    await expect(Obscura.getPreference('   ')).rejects.toMatchObject({ code: 'INVALID_ARG' });
    await expect(Obscura.setPreference('', 'Sunny')).rejects.toMatchObject({ code: 'INVALID_ARG' });
  });
});
