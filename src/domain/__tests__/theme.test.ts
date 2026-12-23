import {
  DARK_OVERLAY,
  DEFAULT_MODE_PREFERENCE,
  DEFAULT_PALETTE,
  PALETTES,
  SHADE,
  isPaletteName,
  isThemeModePreference,
  mixHex,
  resolveMode,
  resolveTheme,
  withAlpha,
  type PaletteName,
} from '../theme';

describe('theme guards and mode resolution', () => {
  it('validates palette names', () => {
    for (const p of PALETTES) {
      expect(isPaletteName(p.name)).toBe(true);
    }
    expect(isPaletteName('Unknown')).toBe(false);
    expect(isPaletteName('')).toBe(false);
    expect(isPaletteName(null)).toBe(false);
    expect(isPaletteName(42)).toBe(false);
  });

  it('validates theme mode preferences', () => {
    expect(isThemeModePreference('system')).toBe(true);
    expect(isThemeModePreference('light')).toBe(true);
    expect(isThemeModePreference('dark')).toBe(true);
    expect(isThemeModePreference('auto')).toBe(false);
    expect(isThemeModePreference(undefined)).toBe(false);
  });

  it('resolves mode from preference and system color scheme', () => {
    expect(resolveMode('light', 'dark')).toBe('light');
    expect(resolveMode('dark', 'light')).toBe('dark');
    expect(resolveMode('system', 'light')).toBe('light');
    expect(resolveMode('system', 'dark')).toBe('dark');
    expect(resolveMode('system', null)).toBe('dark');
    expect(resolveMode('system', undefined)).toBe('dark');
  });

  it('exposes Sunny and system as defaults', () => {
    expect(DEFAULT_PALETTE).toBe('Sunny');
    expect(DEFAULT_MODE_PREFERENCE).toBe('system');
  });
});

describe('color helpers', () => {
  it('mixes hex colors linearly in sRGB', () => {
    expect(mixHex('#FFFFFF', 50, '#000000')).toBe('#808080');
    expect(mixHex('#FF0000', 100, '#0000FF')).toBe('#FF0000');
    expect(mixHex('#FF0000', 0, '#0000FF')).toBe('#0000FF');
  });

  it('appends hex alpha channel', () => {
    expect(withAlpha('#000000', 50)).toBe('#00000080');
    expect(withAlpha('#ffffff', 100)).toBe('#FFFFFFFF');
    expect(withAlpha('#123456', 0)).toBe('#12345600');
  });

  it('throws on invalid hex strings', () => {
    expect(() => mixHex('#FFF', 50, '#000000')).toThrow('expected #RRGGBB');
    expect(() => withAlpha('not-a-color', 50)).toThrow('expected #RRGGBB');
  });
});

describe('resolveTheme', () => {
  it('resolves all 6 palettes in both light and dark modes', () => {
    expect(PALETTES).toHaveLength(6);

    for (const p of PALETTES) {
      const light = resolveTheme(p.name, 'light');
      expect(light.palette).toBe(p.name);
      expect(light.mode).toBe('light');
      expect(light.paper).toBe(p.white ?? SHADE.light);
      expect(light.ink).toBe(p.black);
      expect(light.yellow).toBe(p.yellow);
      expect(light.bar).toBe(p.bar);
      expect(light.outline).toBe(p.bar);
      expect(light.shadeWhite).toBe(p.white ?? SHADE.light);

      const dark = resolveTheme(p.name, 'dark');
      expect(dark.palette).toBe(p.name);
      expect(dark.mode).toBe('dark');
      expect(dark.paper).toBe(p.darkPanel);
      expect(dark.ink).toBe(p.white ?? SHADE.light);
      expect(dark.yellow).toBe(p.darkYellow);
      expect(dark.bar).toBe(p.darkBar);
      expect(dark.outline).toBe(p.white ?? SHADE.light);
      expect(dark.shadeWhite).toBe(p.black);
      expect(dark.onSecondary.paper).toBe(p.white ?? SHADE.light);
    }
  });

  it('uses distinct darkYellow for Bubblegum', () => {
    const light = resolveTheme('Bubblegum', 'light');
    const dark = resolveTheme('Bubblegum', 'dark');
    expect(light.yellow).toBe('#DBFA75');
    expect(dark.yellow).toBe('#CDFF80');
  });

  it('throws for unknown palette names', () => {
    expect(() => resolveTheme('Neon' as PaletteName, 'dark')).toThrow('unknown palette Neon');
  });

  it('exposes dark overlay presets', () => {
    expect(DARK_OVERLAY.messageBackground).toEqual({ color: '#000000', alpha: 56 });
  });
});
