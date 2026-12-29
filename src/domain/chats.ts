import type { CaptionMeta } from './caption';
import type { Friend } from './friends';
import type { MediaAttachment, MediaType } from './viewer';

export type { MediaAttachment, MediaType };

/**
 * What became of an entry this device sent: still on its way, accepted by the server, or neither
 * because the server refused it or the friend was removed. `null` for an entry that arrived from
 * another device, own devices included, as only the sender knows.
 */
export type DeliveryStatus = 'sending' | 'sent' | 'failed';

export interface DirectMessageItem {
  kind: 'message';
  id: string;
  peerUserId: string;
  authorUserId: string;
  sentAt: number;
  viewedAt: number | null;
  delivery: DeliveryStatus | null;
  content: string;
}

export interface PixItem {
  kind: 'pix';
  id: string;
  peerUserId: string;
  authorUserId: string;
  sentAt: number;
  viewedAt: number | null;
  delivery: DeliveryStatus | null;
  attachment: MediaAttachment;
  caption: string | null;
  captionMeta: CaptionMeta | null;
  displayDuration: number;
}

export type ConversationItem = DirectMessageItem | PixItem;

/** How a pix looks from this user's side of the conversation. */
export type PixStatus =
  'received_new' | 'received_viewed' | DeliveryStatus | 'sent_elsewhere' | 'opened';

export function pixStatus(
  pix: Pick<PixItem, 'authorUserId' | 'viewedAt' | 'delivery'>,
  myUserId: string,
): PixStatus {
  const viewed = pix.viewedAt !== null;
  if (pix.authorUserId === myUserId) {
    // One of the friend's devices can open a pix while it is still owed to another.
    if (viewed) return 'opened';
    return pix.delivery ?? 'sent_elsewhere';
  }
  return viewed ? 'received_viewed' : 'received_new';
}

export type ActivePixStatus = Exclude<PixStatus, 'received_viewed'>;

/** How a text message looks from this user's side of the conversation. */
export type MessageStatus = 'received' | DeliveryStatus;

export function messageStatus(
  message: Pick<DirectMessageItem, 'authorUserId' | 'delivery'>,
  myUserId: string,
): MessageStatus {
  if (message.authorUserId !== myUserId) return 'received';
  return message.delivery ?? 'sent';
}

export type PixBadge =
  | { readonly kind: 'new'; readonly count: number }
  | { readonly kind: 'sent' }
  | { readonly kind: 'opened' }
  | null;

export type ChatTimelineItem =
  | {
      readonly kind: 'message';
      readonly id: string;
      readonly sentAt: number;
      readonly content: string;
      readonly status: MessageStatus;
    }
  | {
      readonly kind: 'pix';
      readonly id: string;
      readonly sentAt: number;
      readonly status: ActivePixStatus;
    };

/** Items of one peer conversation, oldest first. */
export function conversationItems<T extends { peerUserId: string; sentAt: number }>(
  items: readonly T[],
  friendUserId: string,
): T[] {
  return items.filter(item => item.peerUserId === friendUserId).sort((a, b) => a.sentAt - b.sentAt);
}

/**
 * IDs of received text messages that are currently visible on screen, have not been viewed yet,
 * and do not already have an in-flight `markSeen` call.
 */
export function unseenVisibleMessageIds(
  messages: readonly ConversationItem[],
  visibleIds: ReadonlySet<string>,
  myUserId: string,
  alreadyMarked?: ReadonlySet<string>,
): string[] {
  const result: string[] = [];
  for (const m of messages) {
    if (m.kind !== 'message') continue;
    if (!visibleIds.has(m.id) || m.viewedAt !== null || m.authorUserId === myUserId) continue;
    if (alreadyMarked?.has(m.id)) continue;
    result.push(m.id);
  }
  return result;
}

/**
 * Chronological chat timeline for one conversation, oldest first.
 *
 * - Received pix that have been seen (`received_viewed`) are omitted so they never appear in chat.
 * - Pix timeline items carry only metadata (`id`, `sentAt`, `status`), never the viewer
 *   payload (`caption`, `mediaRef`, etc.), making caption leaks in chat impossible.
 */
export function chatTimeline(
  items: readonly ConversationItem[],
  friendUserId: string,
  myUserId: string,
): ChatTimelineItem[] {
  return conversationItems(items, friendUserId).flatMap((item): ChatTimelineItem[] => {
    if (item.kind === 'message') {
      return [
        {
          kind: 'message',
          id: item.id,
          sentAt: item.sentAt,
          content: item.content,
          status: messageStatus(item, myUserId),
        },
      ];
    }
    const status = pixStatus(item, myUserId);
    if (status === 'received_viewed') return [];
    return [
      {
        kind: 'pix',
        id: item.id,
        sentAt: item.sentAt,
        status,
      },
    ];
  });
}

export interface FriendActivity {
  friend: Friend;
  lastMessage: DirectMessageItem | undefined;
  /** Received pix not yet seen, oldest first. */
  unopenedPix: PixItem[];
  /** The status of the newest pix either way, if any. */
  latestPix: PixStatus | undefined;
  /** When anything last happened in the conversation, or 0. */
  latestAt: number;
  /** Mutually-exclusive avatar badge state; `new` always takes precedence over older/newer viewed status. */
  badge: PixBadge;
}

export function pixBadgeFor(unopenedCount: number, latestPix: PixStatus | undefined): PixBadge {
  if (unopenedCount > 0) return { kind: 'new', count: unopenedCount };
  if (latestPix === 'sent') return { kind: 'sent' };
  if (latestPix === 'received_viewed' || latestPix === 'opened') return { kind: 'opened' };
  return null;
}

/** Each friend's conversation summary, most recently active first. */
export function friendActivities(
  friends: readonly Friend[],
  myUserId: string,
  items: readonly ConversationItem[],
): FriendActivity[] {
  return friends
    .map(friend => {
      const peerItems = conversationItems(items, friend.userId);
      const messages = peerItems.filter(
        (item): item is DirectMessageItem => item.kind === 'message',
      );
      const pix = peerItems.filter((item): item is PixItem => item.kind === 'pix');
      const lastMessage = messages.at(-1);
      const latest = pix.at(-1);
      const unopenedPix = pix.filter(p => pixStatus(p, myUserId) === 'received_new');
      const latestPix = latest && pixStatus(latest, myUserId);
      return {
        friend,
        lastMessage,
        unopenedPix,
        latestPix,
        latestAt: Math.max(lastMessage?.sentAt ?? 0, latest?.sentAt ?? 0),
        badge: pixBadgeFor(unopenedPix.length, latestPix),
      };
    })
    .sort((a, b) => b.latestAt - a.latestAt);
}

const MESSAGE_PREFIX: Record<MessageStatus, string> = {
  received: '',
  sending: 'Sending: ',
  sent: 'You: ',
  failed: 'Not delivered: ',
};

/** Subtitle and emphasis for a conversation row in the chat list. */
export function activityPreview(
  activity: FriendActivity,
  myUserId: string,
): { text: string; highlight: boolean } {
  const unopened = activity.unopenedPix.length;
  if (unopened > 0) {
    return {
      text: unopened === 1 ? 'New pix · tap to view' : `${unopened} new pix · tap to view`,
      highlight: true,
    };
  }
  const msg = activity.lastMessage;
  const messagePreview =
    msg && msg.content !== ''
      ? { text: `${MESSAGE_PREFIX[messageStatus(msg, myUserId)]}${msg.content}`, highlight: false }
      : null;
  if (msg && messagePreview && msg.sentAt >= activity.latestAt) return messagePreview;
  switch (activity.latestPix) {
    case 'sending':
      return { text: 'Pix sending…', highlight: false };
    case 'sent':
      return { text: 'Pix sent', highlight: false };
    case 'failed':
      return { text: 'Pix not delivered', highlight: false };
    case 'sent_elsewhere':
      return { text: 'Pix sent from another device', highlight: false };
    case 'opened':
      return { text: 'Pix opened', highlight: false };
    case 'received_viewed':
      return { text: 'Pix viewed', highlight: false };
    default:
      return messagePreview ?? { text: 'Tap to chat', highlight: false };
  }
}
