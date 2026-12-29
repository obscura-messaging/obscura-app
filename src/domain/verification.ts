import type { Friend } from './friends';

const DIGITS = 60;
const GROUP = 5;
const GROUPS_PER_ROW = 4;

/** A 60-digit safety number split into Signal's twelve groups of five. Only `parseSafetyNumber` makes one. */
export interface SafetyNumber {
  readonly groups: readonly string[];
  readonly __brand: 'SafetyNumber';
}

/** The core's 60-digit string as a `SafetyNumber`, or null when it is anything else. */
export function parseSafetyNumber(raw: string): SafetyNumber | null {
  if (raw.length !== DIGITS || !/^\d+$/.test(raw)) return null;
  const groups: string[] = [];
  for (let i = 0; i < DIGITS; i += GROUP) groups.push(raw.slice(i, i + GROUP));
  return { groups, __brand: 'SafetyNumber' } as SafetyNumber;
}

/** Three rows of four groups, as Signal lays the number out for reading aloud. */
export function safetyNumberRows(number: SafetyNumber): string[] {
  const rows: string[] = [];
  for (let i = 0; i < number.groups.length; i += GROUPS_PER_ROW) {
    rows.push(number.groups.slice(i, i + GROUPS_PER_ROW).join(' '));
  }
  return rows;
}

/** What the safety-number screen shows for a friend, and the one action it offers. */
export type VerificationView =
  | {
      kind: 'unverified';
      title: string;
      body: string;
      action: { kind: 'markVerified'; label: string };
    }
  | {
      kind: 'verified';
      title: string;
      body: string;
      action: { kind: 'clearVerified'; label: string };
    }
  | {
      kind: 'changedSinceVerified';
      title: string;
      body: string;
      action: { kind: 'markVerified'; label: string };
    };

const MARK_VERIFIED = { kind: 'markVerified', label: 'Mark as verified' } as const;

export function verificationView(friend: Pick<Friend, 'username' | 'identity'>): VerificationView {
  const name = friend.username;
  switch (friend.identity.verification) {
    case 'unverified':
      return {
        kind: 'unverified',
        title: 'Not verified',
        body:
          `To check that only ${name} can read your messages, compare this number with the one ` +
          'on their phone, in person or on a call you trust.',
        action: MARK_VERIFIED,
      };
    case 'verified':
      return {
        kind: 'verified',
        title: 'Verified',
        body: `You verified ${name}'s safety number. If it changes, you will be told here and in your chat.`,
        action: { kind: 'clearVerified', label: 'Clear verification' },
      };
    case 'changedSinceVerified':
      return {
        kind: 'changedSinceVerified',
        title: 'Changed since you verified',
        body:
          `${name}'s safety number changed after you verified it, usually because they reset ` +
          'their account. Compare the new number with them again before trusting it.',
        action: MARK_VERIFIED,
      };
  }
}

/** The chat notice for a friend whose identity key changed, or null when there is none to show. */
export function identityChangeNotice(friend: Pick<Friend, 'username' | 'identity'>): string | null {
  return friend.identity.unacknowledgedChange ? `${friend.username}'s safety number changed` : null;
}
