import {
  DEFAULT_MODE_PREFERENCE,
  DEFAULT_PALETTE,
  PALETTES,
  isPaletteName,
  isThemeModePreference,
  mixHex,
  resolveMode,
  resolveTheme,
  withAlpha,
  type Mode,
  type PaletteName,
} from '../theme';

function relativeLuminance(hex: string): number {
  const h = hex.slice(1);
  const [r, g, b] = [0, 2, 4].map(offset => {
    const s = parseInt(h.slice(offset, offset + 2), 16) / 255;
    return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function contrastRatio(hexA: string, hexB: string): number {
  const l1 = relativeLuminance(hexA);
  const l2 = relativeLuminance(hexB);
  return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
}

describe('theme guards and mode resolution', () => {
  it('validates palette names', () => {
    for (const p of PALETTES) {
      expect(isPaletteName(p.name)).toBe(true);
    }
    expect(isPaletteName('High contrast')).toBe(false);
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

  it('exposes Obscura and system as defaults', () => {
    expect(DEFAULT_PALETTE).toBe('Obscura');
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
  const modes: readonly Mode[] = ['light', 'dark'];

  it('resolves all 6 palettes in both light and dark modes with distinct accents', () => {
    expect(PALETTES).toHaveLength(6);

    for (const mode of modes) {
      const accents = new Set<string>();
      for (const p of PALETTES) {
        const colors = resolveTheme(p.name, mode);
        expect(colors.bg).toBe(p[mode].bg);
        expect(colors.text).toBe(p[mode].text);
        expect(colors.accent).toBe(p[mode].accent);
        expect(colors.onAccent).toBe(p[mode].onAccent);
        expect(colors.accentText).toBe(p[mode].accentText);
        expect(colors.secondary).toBe(p[mode].secondary);
        expect(colors.surface).not.toBe(colors.bg);
        expect(colors.surfaceMuted).not.toBe(colors.surface);
        expect(colors.border).not.toBe(colors.bg);
        accents.add(colors.accent);
      }
      expect(accents.size).toBe(PALETTES.length);
    }
  });

  it('matches each palette swatch to its dark primary accent', () => {
    for (const p of PALETTES) {
      expect(p.swatch).toBe(p.dark.accent);
    }
  });

  it('meets WCAG contrast requirements for every palette and mode', () => {
    for (const p of PALETTES) {
      for (const mode of modes) {
        const colors = resolveTheme(p.name, mode);
        expect(contrastRatio(colors.text, colors.bg)).toBeGreaterThanOrEqual(7);
        expect(contrastRatio(colors.text, colors.surface)).toBeGreaterThanOrEqual(7);
        expect(contrastRatio(colors.accentText, colors.bg)).toBeGreaterThanOrEqual(4.5);
        expect(contrastRatio(colors.accentText, colors.surface)).toBeGreaterThanOrEqual(4.5);
        expect(contrastRatio(colors.onAccent, colors.accent)).toBeGreaterThanOrEqual(4.5);
      }
    }
  });

  it('throws for unknown palette names', () => {
    expect(() => resolveTheme('Neon' as PaletteName, 'dark')).toThrow('unknown palette Neon');
  });
});
