import type { DeviceRole } from './session';

/** Whether this device's user compared safety numbers with a friend; derived by the core from keys. */
export type FriendStatus = 'pending_sent' | 'pending_received' | 'accepted';
export type IdentityVerification = 'unverified' | 'verified' | 'changedSinceVerified';

/** A friend's identity trust on this device. Never synced to linked devices. */
export interface FriendIdentity {
  verification: IdentityVerification;
  /** Their identity key changed and the user has not acknowledged it. */
  unacknowledgedChange: boolean;
}

/** Trust on first use: how every friend starts. */
export const UNVERIFIED_IDENTITY: FriendIdentity = Object.freeze({
  verification: 'unverified',
  unacknowledgedChange: false,
});

export interface Friend {
  userId: string;
  username: string;
  status: FriendStatus;
  identity: FriendIdentity;
}

export function isAccepted(friend: Friend): boolean {
  return friend.status === 'accepted';
}

export function acceptedFriends(friends: readonly Friend[]): Friend[] {
  return friends.filter(isAccepted);
}

export function pendingFriends(friends: readonly Friend[]): Friend[] {
  return friends.filter(f => !isAccepted(f));
}

export interface Identity {
  myUserId: string;
  myUsername: string;
  /** Every relationship, any status. */
  friends: readonly Friend[];
}

/**
 * The name to show for a transport-attributed user, or `null` when they are neither me nor an
 * accepted friend; callers hide such content rather than label it "unknown".
 */
export function displayNameFor(
  userId: string,
  { myUserId, myUsername, friends }: Identity,
): string | null {
  if (userId === '') return null;
  if (userId === myUserId) return myUsername;
  return friends.find(f => f.userId === userId && isAccepted(f))?.username ?? null;
}

export interface ProfileItem {
  userId: string;
  updatedAt: number;
  displayName: string;
  bio: string;
}

export function friendProfileEntries<P extends { userId: string }>(
  profiles: readonly P[],
  identity: Identity,
): Array<{ entry: P; name: string }> {
  return profiles.flatMap(entry => {
    const name = entry.userId === identity.myUserId ? null : displayNameFor(entry.userId, identity);
    return name === null ? [] : [{ entry, name }];
  });
}

export function pendingFriendSubtitle(friend: Pick<Friend, 'status'>, role: DeviceRole): string {
  if (friend.status !== 'pending_received') return 'Requested';
  return role === 'linked' ? 'Wants to be friends · accept on your primary' : 'Wants to be friends';
}

export function removeFriendPrompt(friend: Pick<Friend, 'username' | 'status'>): {
  title: string;
  body: string;
  actionLabel: string;
} {
  switch (friend.status) {
    case 'pending_received':
      return {
        title: `Decline ${friend.username}?`,
        body: 'This pending friend request will be removed.',
        actionLabel: 'Decline',
      };
    case 'pending_sent':
      return {
        title: `Cancel request to ${friend.username}?`,
        body: 'This pending friend request will be removed.',
        actionLabel: 'Cancel Request',
      };
    case 'accepted':
      return {
        title: `Remove ${friend.username}?`,
        body: 'This also deletes your chat on your devices.',
        actionLabel: 'Remove',
      };
  }
}

/** Confirms a send that is queued but may not have reached anyone yet. */
export function sendingMessage(recipientCount: number, includeStory: boolean): string {
  if (recipientCount === 0) return 'Sending to your story';
  const suffix = recipientCount === 1 ? '' : 's';
  return `Sending to ${recipientCount} friend${suffix}${includeStory ? ' + story' : ''}`;
}

export function sendButtonLabel(
  selectedCount: number,
  includeStory: boolean,
  sending: boolean,
): string {
  if (sending) return 'Sending…';
  const total = selectedCount + (includeStory ? 1 : 0);
  return total === 0 ? 'Select recipients' : `Send to ${total}`;
}
