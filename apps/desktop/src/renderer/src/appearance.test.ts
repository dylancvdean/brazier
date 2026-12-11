import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import {
  ACCENT_PRESETS,
  DEFAULT_ACCENT_PRESET,
  applyAccentPreset,
  isAccentPreset,
  readAccentPreset,
  setAccentPreset,
  type AccentPreset
} from './appearance'

const STORAGE_KEY = 'brazier.accentPreset.v1'

describe('accent appearance', () => {
  let stored: Map<string, string>
  let getItem: ReturnType<typeof vi.fn>
  let setItem: ReturnType<typeof vi.fn>
  let setProperty: ReturnType<typeof vi.fn>
  let dataset: Record<string, string>

  beforeEach(() => {
    stored = new Map()
    getItem = vi.fn((key: string) => stored.get(key) ?? null)
    setItem = vi.fn((key: string, value: string) => {
      stored.set(key, value)
    })
    vi.stubGlobal('localStorage', { getItem, setItem })

    setProperty = vi.fn()
    dataset = {}
    vi.stubGlobal('document', {
      documentElement: { style: { setProperty }, dataset }
    })
  })

  afterEach(() => {
    vi.unstubAllGlobals()
  })

  function expectApplied(preset: AccentPreset): void {
    const colors = ACCENT_PRESETS[preset]
    expect(setProperty).toHaveBeenCalledWith('--accent', colors.accent)
    expect(setProperty).toHaveBeenCalledWith('--accent-dark', colors.dark)
    expect(setProperty).toHaveBeenCalledWith('--on-accent', colors.onAccent)
    expect(dataset.accentPreset).toBe(preset)
  }

  it('defines the supported presets with Ember as the default', () => {
    expect(DEFAULT_ACCENT_PRESET).toBe('ember')
    expect(ACCENT_PRESETS).toEqual({
      ember: { accent: '#ff8a3d', dark: '#2a1608', onAccent: '#1a0e04' },
      blue: { accent: '#6aa9ff', dark: '#10253d', onAccent: '#081522' },
      green: { accent: '#63d68b', dark: '#102a1b', onAccent: '#07190f' },
      violet: { accent: '#b59aff', dark: '#211738', onAccent: '#120c20' },
      rose: { accent: '#ff7fae', dark: '#331322', onAccent: '#200a12' },
      gold: { accent: '#e8bc58', dark: '#2b220d', onAccent: '#1b1506' },
      monochrome: { accent: 'light-dark(#000000, #ffffff)', dark: 'light-dark(#e6e6e6, #222222)', onAccent: 'light-dark(#ffffff, #000000)' }
    })
    expect(Object.keys(ACCENT_PRESETS).every(isAccentPreset)).toBe(true)
    expect(isAccentPreset('unknown')).toBe(false)
    expect(isAccentPreset(null)).toBe(false)
  })

  it('uses Ember when no preference is stored', () => {
    expect(readAccentPreset()).toBe('ember')
    expect(getItem).toHaveBeenCalledWith(STORAGE_KEY)
  })

  it.each(['', 'BLUE', ' blue ', '{"preset":"blue"}', 'unknown', 'toString'])(
    'uses Ember for malformed or unknown stored value %j',
    (value) => {
      stored.set(STORAGE_KEY, value)
      expect(readAccentPreset()).toBe('ember')
    }
  )

  it('uses Ember when reading storage throws', () => {
    getItem.mockImplementation(() => {
      throw new Error('Storage blocked')
    })
    expect(readAccentPreset()).toBe('ember')
  })

  it('round trips every preset through local storage', () => {
    for (const preset of Object.keys(ACCENT_PRESETS) as AccentPreset[]) {
      setAccentPreset(preset)
      expect(stored.get(STORAGE_KEY)).toBe(preset)
      expect(readAccentPreset()).toBe(preset)
      expectApplied(preset)
    }
  })

  it('applies, switches, and restores all three color tokens and the dataset', () => {
    applyAccentPreset('blue')
    expectApplied('blue')

    setProperty.mockClear()
    applyAccentPreset('violet')
    expectApplied('violet')
    expect(setProperty).toHaveBeenCalledTimes(3)

    setProperty.mockClear()
    applyAccentPreset('ember')
    expectApplied('ember')
    expect(setProperty).toHaveBeenNthCalledWith(1, '--accent', '#ff8a3d')
    expect(setProperty).toHaveBeenNthCalledWith(2, '--accent-dark', '#2a1608')
    expect(setProperty).toHaveBeenNthCalledWith(3, '--on-accent', '#1a0e04')
  })

  it('still applies the preset when persistence fails', () => {
    setItem.mockImplementation(() => {
      throw new Error('Storage full')
    })

    expect(() => setAccentPreset('green')).not.toThrow()
    expectApplied('green')
    expect(stored.has(STORAGE_KEY)).toBe(false)
    expect(readAccentPreset()).toBe('ember')
  })
})
