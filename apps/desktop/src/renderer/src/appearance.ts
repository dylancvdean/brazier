export const ACCENT_PRESETS = {
  ember: { accent: '#ff8a3d', dark: '#2a1608', onAccent: '#1a0e04' },
  blue: { accent: '#6aa9ff', dark: '#10253d', onAccent: '#081522' },
  green: { accent: '#63d68b', dark: '#102a1b', onAccent: '#07190f' },
  violet: { accent: '#b59aff', dark: '#211738', onAccent: '#120c20' },
  rose: { accent: '#ff7fae', dark: '#331322', onAccent: '#200a12' },
  gold: { accent: '#e8bc58', dark: '#2b220d', onAccent: '#1b1506' },
  // Resolve against the actual canvas color scheme, even if the OS preference
  // differs. CSS updates these automatically when the canvas scheme changes.
  monochrome: {
    accent: 'light-dark(#000000, #ffffff)',
    dark: 'light-dark(#e6e6e6, #222222)',
    onAccent: 'light-dark(#ffffff, #000000)'
  }
} as const

export type AccentPreset = keyof typeof ACCENT_PRESETS

export const ACCENT_PRESET_LABELS: Record<AccentPreset, string> = {
  ember: 'Ember', blue: 'Blue', green: 'Green', violet: 'Violet', rose: 'Rose', gold: 'Gold', monochrome: 'Black / White'
}

export const DEFAULT_ACCENT_PRESET: AccentPreset = 'ember'

const ACCENT_PRESET_STORAGE_KEY = 'brazier.accentPreset.v1'

export function isAccentPreset(value: unknown): value is AccentPreset {
  return (
    typeof value === 'string' &&
    Object.prototype.hasOwnProperty.call(ACCENT_PRESETS, value)
  )
}

export function readAccentPreset(): AccentPreset {
  try {
    const stored = localStorage.getItem(ACCENT_PRESET_STORAGE_KEY)
    return isAccentPreset(stored) ? stored : DEFAULT_ACCENT_PRESET
  } catch {
    return DEFAULT_ACCENT_PRESET
  }
}

export function applyAccentPreset(preset: AccentPreset): void {
  const colors = ACCENT_PRESETS[preset]
  const root = document.documentElement
  root.style.setProperty('--accent', colors.accent)
  root.style.setProperty('--accent-dark', colors.dark)
  root.style.setProperty('--on-accent', colors.onAccent)
  root.dataset.accentPreset = preset
}

export function setAccentPreset(preset: AccentPreset): void {
  // Appearance is immediate and useful for this window even when storage is
  // unavailable (for example, because the embedder blocks persistence).
  applyAccentPreset(preset)
  try {
    localStorage.setItem(ACCENT_PRESET_STORAGE_KEY, preset)
  } catch {
    // Best-effort persistence; the in-memory appearance has already changed.
  }
}
