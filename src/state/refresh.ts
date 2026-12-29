import { Obscura, type ContentKind } from '../native/ObscuraModule';
import { logError } from '../utils/log';
import { sessionEpoch, useStore, type State } from './store';

// These never reject: they run from event handlers and timers that cannot act on a failure.

/** Coalesce concurrent triggers within the same session epoch into at most one in-flight execution plus one trailing pass. */
function coalesce(task: () => Promise<void>): () => Promise<void> {
  let inFlight: Promise<void> | null = null;
  let inFlightEpoch = -1;
  let rerun = false;
  return () => {
    if (inFlight !== null && inFlightEpoch === sessionEpoch()) {
      rerun = true;
      return inFlight;
    }
    const epoch = sessionEpoch();
    inFlightEpoch = epoch;
    rerun = false;
    const p = (async () => {
      do {
        rerun = false;
        await task();
      } while (rerun && epoch === sessionEpoch());
    })().finally(() => {
      if (inFlight === p) inFlight = null;
    });
    inFlight = p;
    return p;
  };
}

type Slice = 'messages' | 'stories' | 'profiles';

/** A coalesced, never-rejecting refresh of one slice that drops results from a previous session. */
function sliceRefresher<K extends Slice>(
  key: K,
  read: () => Promise<State[K]>,
): () => Promise<void> {
  return coalesce(async () => {
    const epoch = sessionEpoch();
    try {
      const value = await read();
      if (epoch !== sessionEpoch()) return;
      useStore.setState({ [key]: value } as Pick<State, K>);
    } catch (e) {
      logError(`${key}.refresh`, e);
    }
  });
}

export const refreshMessages = sliceRefresher('messages', () => Obscura.getConversationItems());
export const refreshStories = sliceRefresher('stories', () => Obscura.getStories());
export const refreshProfiles = sliceRefresher('profiles', () => Obscura.getProfiles());

export const REFRESH_FOR_KIND: Record<ContentKind, () => Promise<void>> = {
  directMessage: refreshMessages,
  pix: refreshMessages,
  seen: refreshMessages,
  story: refreshStories,
  profile: refreshProfiles,
};

export async function refreshAll(): Promise<void> {
  await Promise.all([refreshMessages(), refreshStories(), refreshProfiles()]);
}
