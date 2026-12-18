import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import test from 'node:test';
import accents from '../packages/theme/accents.json' with { type: 'json' };
import palette from '../packages/theme/palette.json' with { type: 'json' };

test('shared theme uses RGB colors and explicit RGBA overlays', () => {
  assert.deepEqual(Object.keys(palette.dark).sort(), Object.keys(palette.light).sort());
  for (const [mode, colors] of Object.entries(palette)) {
    for (const [name, value] of Object.entries(colors)) {
      const alpha = name === 'overlay' || (mode === 'light' && name === 'accentSoft');
      assert.match(value, alpha ? /^#[\da-f]{8}$/i : /^#[\da-f]{6}$/i, mode + '.' + name);
    }
  }
  assert.equal(palette.light.accentSoft.slice(0, 7), palette.light.accent);
});

test('muted text meets 4.5:1 contrast on shared surfaces and selected panels', () => {
  const rgb = hex => hex.slice(1, 7).match(/../g).map(channel => parseInt(channel, 16) / 255);
  const luminance = (channels) => channels
    .map(channel => channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4)
    .reduce((sum, channel, index) => sum + channel * [0.2126, 0.7152, 0.0722][index], 0);
  for (const [mode, colors] of Object.entries(palette)) {
    const text = luminance(rgb(colors.muted));
    const check = (surface, name) => {
      const background = luminance(surface);
      const contrast = (Math.max(text, background) + 0.05) / (Math.min(text, background) + 0.05);
      assert.ok(contrast >= 4.5, `${mode}.${name} has ${contrast.toFixed(2)}:1 contrast`);
    };
    for (const surface of ['bg', 'panel', 'raised']) check(rgb(colors[surface]), surface);

    const alpha = parseInt(palette.light.accentSoft.slice(7), 16) / 255;
    const panel = rgb(colors.panel);
    for (const choice of [{ id: 'ember', light: colors.accent, fill: colors.accentSoft }, ...accents]) {
      const fill = mode === 'dark' ? rgb(choice.fill) : rgb(choice.light)
        .map((channel, index) => channel * alpha + panel[index] * (1 - alpha));
      check(fill, choice.id);
    }
  }
});

test('settings screens use theme colors and typography', () => {
  const desktop = new URL('../apps/gpui/src/', import.meta.url);
  const mobile = new URL('../apps/mobile/src/', import.meta.url);
  const files = ['settings.rs', ...readdirSync(new URL('settings/', desktop))
    .filter(name => name.endsWith('.rs')).map(name => 'settings/' + name)];
  for (const file of files) {
    const source = readFileSync(new URL(file, desktop), 'utf8');
    // The appearance picker also declares the desktop-only swatch options.
    assert.doesNotMatch(source, /\brgba?\(\s*0x|\.(?:rounded|text_size|gap|p[xy]?)\(px\(\d/, file);
  }
  for (const file of ['Settings.tsx', 'ModelSettings.tsx', 'SettingsUI.tsx']) {
    const source = readFileSync(new URL(file, mobile), 'utf8');
    assert.doesNotMatch(source, /['"](?:#[\da-f]{3,8}['"]|rgba?\()|\b(?:fontSize|borderRadius|gap):\s*\d/i, file);
  }
});
