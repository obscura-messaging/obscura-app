import {
  MIN_PASSWORD_LENGTH,
  cancelLink,
  cancelPendingLinkOnUnmount,
  credentialsProblem,
  linkThisDevice,
  logIn,
  register,
  resetAccount,
} from '../login';
import { resetSession } from '../store';
import { sessionStatus, signInAs } from './support';
import { Obscura } from '../../native/ObscuraModule';
import { getFakeBridge } from '../../native/__fixtures__/reactNativeMock';

const bridge = getFakeBridge();

beforeEach(() => {
  resetSession();
});

describe('logIn', () => {
  it('connects an existing device without provisioning', async () => {
    expect(await logIn('alice', 'password-1234')).toBe('signedIn');

    expect(sessionStatus()).toBe('signedIn');
    expect(bridge.connectionState).toBe('connected');
  });

  it('asks for a link when there is no local device', async () => {
    bridge.__setLoginScenario('linkRequired');

    expect(await logIn('alice', 'password-1234')).toBe('linkRequired');

    expect(sessionStatus()).toBe('signedOut');
    expect(bridge.connectionState).toBe('disconnected');
  });

  it('wipes a device the account no longer has, then logs in again to link', async () => {
    bridge.__deliverMessage({ id: 'stale_dm', content: 'old' });
    bridge.__deliverStory({ id: 'stale_story', content: 'old' });
    bridge.__setLoginScenario('deviceMismatch', 'linkRequired');

    expect(await logIn('alice', 'password-1234')).toBe('linkRequired');

    expect(await Obscura.getConversationItems()).toEqual([]);
    expect(await Obscura.getStories()).toEqual([]);
    expect(bridge.authState).toBe('loggedOut');
  });

  it('refuses a second mismatch rather than wiping in a loop', async () => {
    bridge.__deliverMessage({ id: 'stale_dm', content: 'old' });
    bridge.__setLoginScenario('deviceMismatch');

    await expect(logIn('alice', 'password-1234')).rejects.toThrow(/after a wipe/);

    expect(await Obscura.getConversationItems()).toEqual([]);
    expect(sessionStatus()).toBe('signedOut');
  });

  it('does not log in again when the wipe fails', async () => {
    bridge.__deliverMessage({ id: 'keep_dm', content: 'still here' });
    bridge.__setLoginScenario('deviceMismatch');
    bridge.__failNext('wipeDevice', 'WIPE_ERROR');

    await expect(logIn('alice', 'password-1234')).rejects.toMatchObject({ code: 'WIPE_ERROR' });

    expect(await Obscura.getConversationItems()).toHaveLength(1);
    expect(sessionStatus()).toBe('signedOut');
  });

  it('reports rejected credentials without touching the device', async () => {
    bridge.__setLoginScenario('invalidCredentials');

    expect(await logIn('alice', 'password-1234')).toBe('invalidCredentials');

    expect(sessionStatus()).toBe('signedOut');
    expect(bridge.connectionState).toBe('disconnected');
  });
});

describe('offline sign-in', () => {
  it.each<[string, () => Promise<unknown>]>([
    ['logIn', () => logIn('alice', 'password-1234')],
    ['register', () => register('alice', 'password-1234')],
    ['resetAccount', () => resetAccount('alice', 'password-1234')],
  ])('%s enters the session when only the first connect failed', async (_name, signIn) => {
    bridge.__failNext('connect', 'CONNECTION_FAILED');

    await signIn();

    expect(sessionStatus()).toBe('signedIn');
    expect(bridge.connectionState).toBe('disconnected');
  });

  it('rejects with the connect error when the server ended the session', async () => {
    jest.spyOn(bridge, 'connect').mockImplementationOnce(async () => {
      bridge.__setAuthState('loggedOut');
      throw Object.assign(new Error('Not authenticated'), { code: 'NOT_AUTHENTICATED' });
    });

    await expect(logIn('alice', 'password-1234')).rejects.toMatchObject({
      code: 'NOT_AUTHENTICATED',
    });
    expect(sessionStatus()).toBe('signedOut');
  });
});

describe('linkThisDevice', () => {
  it('enters the session when the device was linked but its first connect failed', async () => {
    jest.spyOn(bridge, 'completeLink').mockImplementationOnce(async () => {
      bridge.__setAuthState('authenticated');
      throw Object.assign(new Error('offline'), { code: 'CONNECTION_FAILED' });
    });

    await linkThisDevice('alice', 'password-1234', () => {});

    expect(sessionStatus()).toBe('signedIn');
  });

  it('shows the code, then signs in once the primary approves', async () => {
    const codes: string[] = [];
    const linking = linkThisDevice('alice', 'password-1234', code => codes.push(code));
    await waitForCall('completeLink');

    expect(codes).toHaveLength(1);
    expect(sessionStatus()).toBe('signedOut');

    bridge.__approvePendingLink();
    await linking;

    expect(sessionStatus()).toBe('signedIn');
    expect(await bridge.isPrimary()).toBe(false);
  });

  it('rejects LINK_FAILED when the session expires, and can start over', async () => {
    const first = linkThisDevice('alice', 'password-1234', () => {});
    await waitForCall('completeLink');
    bridge.__expirePendingLink();
    await expect(first).rejects.toMatchObject({ code: 'LINK_FAILED' });

    const second = linkThisDevice('alice', 'password-1234', () => {});
    await waitForCall('completeLink', 2);
    bridge.__approvePendingLink();
    await second;

    expect(sessionStatus()).toBe('signedIn');
  });

  it('rejects CANCELLED when cancelled while waiting', async () => {
    const linking = linkThisDevice('alice', 'password-1234', () => {});
    await waitForCall('completeLink');

    await cancelLink();

    await expect(linking).rejects.toMatchObject({ code: 'CANCELLED' });
    expect(sessionStatus()).toBe('signedOut');
  });

  it('does not wait for approval when cancelled while the session opens', async () => {
    const codes: string[] = [];
    const linking = linkThisDevice('alice', 'password-1234', code => codes.push(code));

    await cancelPendingLinkOnUnmount();

    await expect(linking).rejects.toMatchObject({ code: 'CANCELLED' });
    expect(codes).toEqual([]);
    expect(bridge.__calls).toContain('beginLink');
    expect(bridge.__calls).toContain('cancelLink');
    expect(bridge.__calls).not.toContain('completeLink');

    bridge.__calls.length = 0;
    signInAs();
    await cancelPendingLinkOnUnmount();
    expect(bridge.__calls).not.toContain('cancelLink');
  });
});

describe('resetAccount', () => {
  it('resets and provisions this device as the new primary, then connects', async () => {
    await resetAccount('alice', 'password-1234');

    expect(sessionStatus()).toBe('signedIn');
    expect(bridge.connectionState).toBe('connected');
  });

  it('connects nothing when the reset fails', async () => {
    bridge.__failNext('resetAccount', 'HTTP_ERROR');

    await expect(resetAccount('alice', 'password-1234')).rejects.toMatchObject({
      code: 'HTTP_ERROR',
    });

    expect(sessionStatus()).toBe('signedOut');
    expect(bridge.connectionState).toBe('disconnected');
  });
});

/** Let the flow under test reach its `count`th call to `method`. */
async function waitForCall(method: string, count = 1): Promise<void> {
  const maxTicks = 50;
  for (let tick = 0; tick < maxTicks; tick += 1) {
    if (bridge.__calls.filter(call => call === method).length >= count) return;
    await new Promise(resolve => setImmediate(resolve));
  }
  if (bridge.__calls.filter(call => call === method).length < count) {
    throw new Error(`Timed out waiting for ${method} (#${count})`);
  }
}

describe('register', () => {
  it('registers, connects and signs in', async () => {
    await register('alice', 'password-1234');

    expect(sessionStatus()).toBe('signedIn');
    expect(bridge.connectionState).toBe('connected');
  });
});

describe('credentialsProblem', () => {
  const validPw = 'x'.repeat(MIN_PASSWORD_LENGTH);
  const badUsername = 'Username must be 3–50 letters, numbers, or _';

  it.each<[string, string, string, string | null]>([
    ['accepts an alphabetic username with valid password', 'alice', validPw, null],
    ['accepts an alphanumeric and underscore username', 'user_123', validPw, null],
    ['rejects an empty username', '', validPw, 'Enter a username'],
    ['rejects a username shorter than 3 chars', 'ab', validPw, badUsername],
    ['rejects a username longer than 50 chars', 'a'.repeat(51), validPw, badUsername],
    ['rejects a username with disallowed punctuation', 'alice!', validPw, badUsername],
    [
      'rejects a password shorter than MIN_PASSWORD_LENGTH',
      'alice',
      'x'.repeat(MIN_PASSWORD_LENGTH - 1),
      `Password must be ${MIN_PASSWORD_LENGTH}+ chars`,
    ],
  ])('%s', (_desc, username, password, expected) => {
    expect(credentialsProblem(username, password)).toBe(expected);
  });
});
