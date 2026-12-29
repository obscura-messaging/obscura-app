import { Obscura } from '../native/ObscuraModule';
import { parseSafetyNumber, type SafetyNumber } from '../domain/verification';
import { logError } from '../utils/log';
import { refreshFriends } from './store';

export type { SafetyNumber };

/** Rejects when no session with the friend exists yet, or the core returns a malformed number. */
export async function loadSafetyNumber(userId: string): Promise<SafetyNumber> {
  const number = parseSafetyNumber(await Obscura.getSafetyNumber(userId));
  if (number === null) throw new Error('Malformed safety number');
  return number;
}

// Trust is local to this device and nothing is sent, so linked devices may change it too.

async function changeTrust(action: () => Promise<void>): Promise<void> {
  try {
    await action();
  } finally {
    await refreshFriends().catch(e => logError('friends.refresh', e));
  }
}

export function markVerified(userId: string): Promise<void> {
  return changeTrust(() => Obscura.markVerified(userId));
}

export function clearVerified(userId: string): Promise<void> {
  return changeTrust(() => Obscura.clearVerified(userId));
}

export function acknowledgeIdentityChange(userId: string): Promise<void> {
  return changeTrust(() => Obscura.acknowledgeIdentityChange(userId));
}
