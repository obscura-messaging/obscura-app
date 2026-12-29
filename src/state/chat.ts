import { useEffect, useState } from 'react';
import { Obscura, onObscuraEvent, type ObscuraEvent } from '../native/ObscuraModule';
import { logError } from '../utils/log';
import { refreshMessages } from './store';

/** Real-time typing indicator and message sending for a 1:1 conversation. */

export async function notifyTyping(
  friendUserId: string,
  prevText: string,
  nextText: string,
): Promise<void> {
  if (nextText.length > 0) {
    await Obscura.sendTyping(friendUserId).catch(e => logError('typing.send', e));
  } else if (prevText.length > 0) {
    await Obscura.stopTyping(friendUserId).catch(e => logError('typing.stop', e));
  }
}

export async function sendChatMessage(friendUserId: string, content: string): Promise<void> {
  // Not awaited: offline, the signal would hold the message back until it times out.
  Obscura.stopTyping(friendUserId).catch(e => logError('typing.stop', e));
  await Obscura.sendMessage(friendUserId, content);
  await refreshMessages();
}

export function nextPeerTypingState(
  current: boolean,
  friendUserId: string,
  event: ObscuraEvent,
): boolean {
  if (event.type === 'messageReceived' && event.model === 'directMessage') {
    return false;
  }
  if (event.type === 'typingChanged' && event.peerUserId === friendUserId) {
    return event.typing;
  }
  return current;
}

/* istanbul ignore next */
export function usePeerTyping(friendUserId: string): boolean {
  const [peerTyping, setPeerTyping] = useState(false);
  useEffect(() => {
    setPeerTyping(false);
    const unsubscribe = onObscuraEvent(event => {
      setPeerTyping(current => nextPeerTypingState(current, friendUserId, event));
    });
    Obscura.observeTyping(friendUserId).catch(e => logError('typing.observe', e));
    return () => {
      unsubscribe();
      Obscura.stopObservingTyping(friendUserId).catch(e => logError('typing.unobserve', e));
    };
  }, [friendUserId]);
  return peerTyping;
}
