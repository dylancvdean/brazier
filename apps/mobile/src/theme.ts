import accents from '../../../packages/theme/accents.json';
import shared from '../../../packages/theme/palette.json';
import { createContext, useContext } from 'react';

export type ThemePreference = 'system' | 'dark' | 'light';
export type Palette = {
  dark: boolean; overlay: string; bg: string; panel: string; raised: string; line: string; muted: string; soft: string;
  text: string; accent: string; accentSoft: string; onAccent: string; danger: string; dangerSoft: string;
};

export const palettes: Record<'dark' | 'light', Palette> = {
  dark: { ...shared.dark, dark: true },
  light: { ...shared.light, dark: false },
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
