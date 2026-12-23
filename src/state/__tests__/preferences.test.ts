import { Obscura } from '../../native/ObscuraModule';
import { getFakeBridge } from '../../native/__fixtures__/reactNativeMock';
import { loadThemePreferences, saveThemeMode, saveThemePalette } from '../preferences';

const bridge = getFakeBridge();

describe('theme preferences', () => {
  it('returns Sunny and system defaults when nothing is stored', async () => {
    await expect(loadThemePreferences()).resolves.toEqual({
      palette: 'Sunny',
      modePreference: 'system',
    });
  });

  it('persists and reloads saved palette and mode preferences', async () => {
    await saveThemePalette('Mint');
    await saveThemeMode('light');

    await expect(loadThemePreferences()).resolves.toEqual({
      palette: 'Mint',
      modePreference: 'light',
    });
  });

  it('falls back to defaults when stored values are invalid', async () => {
    await Obscura.setPreference('theme.palette', 'Bogus');
    await Obscura.setPreference('theme.mode', 'sepia');

    await expect(loadThemePreferences()).resolves.toEqual({
      palette: 'Sunny',
      modePreference: 'system',
    });
  });

  it('returns defaults if reading preferences fails', async () => {
    bridge.__failNext('getPreference', 'PREF_ERROR', 'disk error');

    await expect(loadThemePreferences()).resolves.toEqual({
      palette: 'Sunny',
      modePreference: 'system',
    });
  });

  it('logs and resolves if saving palette or mode fails', async () => {
    bridge.__failNext('setPreference', 'PREF_ERROR', 'disk full');
    await expect(saveThemePalette('Grape')).resolves.toBeUndefined();

    bridge.__failNext('setPreference', 'PREF_ERROR', 'disk full');
    await expect(saveThemeMode('dark')).resolves.toBeUndefined();
  });
});
