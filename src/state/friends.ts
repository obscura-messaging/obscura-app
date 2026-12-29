import { cleanCode } from '../domain/qr';
import { Obscura } from '../native/ObscuraModule';
import { primaryOnly } from './devices';
import { refreshProfiles } from './refresh';
import { sessionEpoch, useStore } from './store';

let friendsSeq = 0;

export async function refreshFriends(): Promise<void> {
  const epoch = sessionEpoch();
  const seq = ++friendsSeq;
  const friends = await Obscura.getFriends();
  if (epoch === sessionEpoch() && seq === friendsSeq) useStore.setState({ friends });
}

export async function addFriend(rawCode: string): Promise<void> {
  const code = cleanCode('friend', rawCode);
  await primaryOnly(() => Obscura.addFriendByCode(code));
  await refreshFriends();
}

export async function acceptFriend(userId: string): Promise<void> {
  await primaryOnly(() => Obscura.acceptFriend(userId));
  await refreshFriends();
}

export async function removeFriend(userId: string): Promise<void> {
  await primaryOnly(() => Obscura.removeFriend(userId));
  await refreshFriends();
}

export function getFriendCode(): Promise<string> {
  return Obscura.getFriendCode();
}

export async function saveOwnProfile(displayName: string, bio: string): Promise<void> {
  await Obscura.updateProfile(displayName, bio);
  await refreshProfiles();
}
