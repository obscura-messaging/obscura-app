import {
  DEFAULT_MODE_PREFERENCE,
  DEFAULT_PALETTE,
  isPaletteName,
  isThemeModePreference,
  type PaletteName,
  type ThemeModePreference,
} from '../domain/theme';
import { Obscura } from '../native/ObscuraModule';
import { logError } from '../utils/log';

const PALETTE_KEY = 'theme.palette';
const MODE_KEY = 'theme.mode';

export interface ThemePreferences {
  readonly palette: PaletteName;
  readonly modePreference: ThemeModePreference;
}

const DEFAULTS: ThemePreferences = {
  palette: DEFAULT_PALETTE,
  modePreference: DEFAULT_MODE_PREFERENCE,
};

export async function loadThemePreferences(): Promise<ThemePreferences> {
  try {
    const [rawPalette, rawMode] = await Promise.all([
      Obscura.getPreference(PALETTE_KEY),
      Obscura.getPreference(MODE_KEY),
    ]);
    return {
      palette: isPaletteName(rawPalette) ? rawPalette : DEFAULT_PALETTE,
      modePreference: isThemeModePreference(rawMode) ? rawMode : DEFAULT_MODE_PREFERENCE,
    };
  } catch (e) {
    logError('preferences.loadTheme', e);
    return DEFAULTS;
  }
}

export async function saveThemePalette(palette: PaletteName): Promise<void> {
  try {
    await Obscura.setPreference(PALETTE_KEY, palette);
  } catch (e) {
    logError('preferences.savePalette', e);
  }
}

export async function saveThemeMode(mode: ThemeModePreference): Promise<void> {
  try {
    await Obscura.setPreference(MODE_KEY, mode);
  } catch (e) {
    logError('preferences.saveMode', e);
  }
}
