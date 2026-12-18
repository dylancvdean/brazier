import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import test from 'node:test';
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
