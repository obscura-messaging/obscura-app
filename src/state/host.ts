import { Obscura, onObscuraEvent } from '../native/ObscuraModule';
import { getJsLog, logError } from '../utils/log';

export function copyToClipboard(text: string): Promise<void> {
  return Obscura.setClipboard(text);
}

export async function loadDebugLog(): Promise<string[]> {
  const native = await Obscura.getDebugLog();
  return [...native, ...getJsLog().reverse()];
}

export function subscribeToLaunchScreen(onScreen: (screen: string) => void): () => void {
  Obscura.getLaunchIntent()
    .then(intent => {
      if (intent) onScreen(intent.screen);
    })
    .catch(e => logError('launchIntent', e));
  return onObscuraEvent(event => {
    if (event.type === 'launchedFrom') onScreen(event.screen);
  });
}
