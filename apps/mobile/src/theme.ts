import accents from '../../../packages/theme/accents.json';
import shared from '../../../packages/theme/palette.json';
import { createContext, useContext } from 'react';

export type ThemePreference = 'system' | 'dark' | 'light';
export type Palette = {
  dark: boolean; overlay: string; bg: string; panel: string; raised: string; line: string; muted: string; soft: string;
  text: string; accent: string; accentSoft: string; onAccent: string; danger: string; dangerSoft: string;
  /** Phone surfaces. The desktop separates near-black panels with hairlines; a phone held at arm's length needs a visible step. */
  card: string; fill: string; thumb: string; success: string;
  /** A switch's track while off, and the knob on it. */
  track: string; knob: string;
};

export const palettes: Record<'dark' | 'light', Palette> = {
  dark: { ...shared.dark, dark: true, card: '#141416', fill: '#202024', thumb: '#3a3a40', success: '#62c879', track: '#3a3a40', knob: '#ffffff' },
  light: { ...shared.light, dark: false, card: '#f4f4f6', fill: '#e8e8ec', thumb: '#ffffff', success: '#1f7a3d', track: '#c9c9cf', knob: '#ffffff' },
};

export const accentChoices = [{ id: 'ember', name: 'Ember', dark: shared.dark.accent, light: shared.light.accent }, ...accents];

export function resolvePalette(preference: ThemePreference, system: string | null | undefined, id?: string): Palette {
  const scheme = preference === 'system' ? (system === 'light' ? 'light' : 'dark') : preference;
  const choice = accents.find(a => a.id === id);
  const base = palettes[scheme];
  if (!choice) return base;
  return { ...base, accent: choice[scheme], onAccent: base.dark ? choice.ink : shared.light.onAccent,
    accentSoft: base.dark ? choice.fill : choice.light + shared.light.accentSoft.slice(7) };
}

export const ThemeContext = createContext<Palette>(palettes.dark);
export const useTheme = () => useContext(ThemeContext);

/** The palette for a surface that is itself lifted off the page, so that groups and fields on it still stand out. */
export const lifted = (palette: Palette): Palette =>
  palette.dark ? { ...palette, card: '#1e1e22', fill: '#2a2a2f', thumb: '#4a4a52', track: '#4a4a52' } : palette;
