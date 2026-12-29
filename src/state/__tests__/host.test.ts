import { copyToClipboard, loadDebugLog, subscribeToLaunchScreen } from '../host';
import { getFakeBridge } from '../../native/__fixtures__/reactNativeMock';
import { logError } from '../../utils/log';

const bridge = getFakeBridge();

describe('subscribeToLaunchScreen', () => {
  it('delivers both cold-start getLaunchIntent and warm launchedFrom events via subscribeToLaunchScreen', async () => {
    bridge.launchIntent = { screen: 'ChatList' };
    const screens: string[] = [];

    const off = subscribeToLaunchScreen(s => screens.push(s));
    await Promise.resolve();
    expect(screens).toEqual(['ChatList']);

    bridge.__emit({ type: 'friendsChanged' });
    bridge.__emit({ type: 'launchedFrom', screen: 'Profile' });
    expect(screens).toEqual(['ChatList', 'Profile']);

    off();
    bridge.__emit({ type: 'launchedFrom', screen: 'Camera' });
    expect(screens).toEqual(['ChatList', 'Profile']);

    bridge.launchIntent = null;
    const offNull = subscribeToLaunchScreen(s => screens.push(s));
    await Promise.resolve();
    expect(screens).toEqual(['ChatList', 'Profile']);
    offNull();
  });

  it('swallows a failure to read the launch intent', async () => {
    bridge.__failNext('getLaunchIntent', 'STORAGE_ERROR');
    const off = subscribeToLaunchScreen(() => {});
    await Promise.resolve();
    off();
  });
});

describe('debug log & clipboard', () => {
  it('combines native and JS debug logs newest-first, and copies to clipboard', async () => {
    bridge.debugLog = ['00:00:01 Native boot'];
    logError('test.tag', new Error('first'));
    logError('test.tag', new Error('second'));

    const lines = await loadDebugLog();
    expect(lines[0]).toBe('00:00:01 Native boot');
    expect(lines[1]).toContain('[test.tag] second');
    expect(lines[2]).toContain('[test.tag] first');

    await copyToClipboard('copied-text');
    expect(bridge.clipboard).toBe('copied-text');
  });
});
