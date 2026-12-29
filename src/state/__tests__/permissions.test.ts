import { Platform } from 'react-native';
import { Camera } from 'react-native-vision-camera';
import { canPromptFor, requestStartupPermissions } from '../permissions';
import { getFakeBridge } from '../../native/__fixtures__/reactNativeMock';

jest.mock('react-native-vision-camera', () => ({
  Camera: {
    getCameraPermissionStatus: jest.fn(() => 'not-determined'),
    requestCameraPermission: jest.fn(async () => 'granted'),
    getMicrophonePermissionStatus: jest.fn(() => 'not-determined'),
    requestMicrophonePermission: jest.fn(async () => 'granted'),
  },
}));

const bridge = getFakeBridge();

describe('permissions', () => {
  afterEach(() => {
    (Platform as { OS: string }).OS = 'ios';
  });

  it('prompts for not-determined on any platform, and for denied only on Android', () => {
    (Platform as { OS: string }).OS = 'ios';
    expect(canPromptFor('not-determined')).toBe(true);
    expect(canPromptFor('denied')).toBe(false);
    expect(canPromptFor('granted')).toBe(false);

    (Platform as { OS: string }).OS = 'android';
    expect(canPromptFor('not-determined')).toBe(true);
    expect(canPromptFor('denied')).toBe(true);
    expect(canPromptFor('granted')).toBe(false);
  });

  it('requests camera, microphone, and push permissions only when statuses require prompting', async () => {
    (Camera.getCameraPermissionStatus as jest.Mock).mockReturnValueOnce('not-determined');
    (Camera.getMicrophonePermissionStatus as jest.Mock).mockReturnValueOnce('not-determined');
    (Camera.requestCameraPermission as jest.Mock).mockClear();
    (Camera.requestMicrophonePermission as jest.Mock).mockClear();
    bridge.__calls.length = 0;

    await requestStartupPermissions();

    expect(Camera.requestCameraPermission).toHaveBeenCalledTimes(1);
    expect(Camera.requestMicrophonePermission).toHaveBeenCalledTimes(1);
    expect(bridge.__calls).toContain('requestPushPermission');

    (Camera.getCameraPermissionStatus as jest.Mock).mockReturnValueOnce('granted');
    (Camera.getMicrophonePermissionStatus as jest.Mock).mockReturnValueOnce('granted');
    (Camera.requestCameraPermission as jest.Mock).mockClear();
    (Camera.requestMicrophonePermission as jest.Mock).mockClear();
    bridge.__calls.length = 0;

    await requestStartupPermissions();

    expect(Camera.requestCameraPermission).not.toHaveBeenCalled();
    expect(Camera.requestMicrophonePermission).not.toHaveBeenCalled();
    expect(bridge.__calls).toContain('requestPushPermission');
  });
});
