import { useMemo, useRef } from 'react';
import { create } from 'zustand';
import type { ConversationItem } from '../domain/chats';
import {
  acceptedFriends,
  pendingFriends,
  type Friend,
  type Identity,
  type ProfileItem,
} from '../domain/friends';
import type { ConnectionState, DeviceRole, Session, SignedIn } from '../domain/session';
import type { StoryItem } from '../domain/viewer';

export interface State {
  session: Session;
  /** Every relationship, any status. */
  friends: Friend[];
  connState: ConnectionState;
  messages: ConversationItem[];
  stories: StoryItem[];
  profiles: ProfileItem[];
}

const SIGNED_OUT = {
  session: { status: 'signedOut' },
  friends: [],
  connState: 'disconnected',
  messages: [],
  stories: [],
  profiles: [],
} as const satisfies State;

export const useStore = create<State>(() => ({ ...SIGNED_OUT, session: { status: 'booting' } }));

let epoch = 0;

/** Changes on every `resetSession()`, so a read begun in one session never writes into the next. */
export function sessionEpoch(): number {
  return epoch;
}

export function resetSession(): void {
  epoch += 1;
  useStore.setState(SIGNED_OUT);
}

/** Correct the role of the signed-in session, e.g. when the core rejects a primary-only action. */
export function setDeviceRole(role: DeviceRole): void {
  const { session } = useStore.getState();
  if (session.status === 'signedIn') useStore.setState({ session: { ...session, role } });
}

/* istanbul ignore next */
export function useSessionStatus(): Session['status'] {
  return useStore(s => s.session.status);
}

/* istanbul ignore next */
export function useConnState(): ConnectionState {
  return useStore(s => s.connState);
}

/**
 * The signed-in session, for screens that only mount while signed in. After sign-out it keeps
 * returning the last session, so a screen still animating out renders rather than throws.
 */
/* istanbul ignore next */
export function useSignedIn(): SignedIn {
  const session = useStore(s => s.session);
  const last = useRef<SignedIn | null>(null);
  if (session.status === 'signedIn') last.current = session;
  if (last.current === null) throw new Error('useSignedIn() used outside a signed-in session');
  return last.current;
}

/* istanbul ignore next */
export function useIdentity(): Identity {
  const { me } = useSignedIn();
  const friends = useStore(s => s.friends);
  return useMemo(
    () => ({ myUserId: me.userId, myUsername: me.username, friends }),
    [me.userId, me.username, friends],
  );
}

/* istanbul ignore next */
export function useAcceptedFriends(): Friend[] {
  const friends = useStore(s => s.friends);
  return useMemo(() => acceptedFriends(friends), [friends]);
}

/* istanbul ignore next */
export function usePendingFriends(): Friend[] {
  const friends = useStore(s => s.friends);
  return useMemo(() => pendingFriends(friends), [friends]);
}

/** A relationship by user id, any status, or null when there is none. */
/* istanbul ignore next */
export function useFriend(userId: string): Friend | null {
  return useStore(s => s.friends.find(f => f.userId === userId) ?? null);
}

/* istanbul ignore next */
export function useMessages(): ConversationItem[] {
  return useStore(s => s.messages);
}

/* istanbul ignore next */
export function useStories(): StoryItem[] {
  return useStore(s => s.stories);
}

/* istanbul ignore next */
export function useProfiles(): ProfileItem[] {
  return useStore(s => s.profiles);
}
