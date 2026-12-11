import { afterEach, expect, it, vi } from 'vitest'

afterEach(() => { vi.unstubAllGlobals(); vi.resetModules() })

it('keeps voice unavailable in a default build', async () => {
  const features = await import('./buildFeatures')
  expect(features.VOICE_ENABLED).toBe(false)
  expect(features.voiceModeAvailable('voice')).toBe(false)
  expect(features.voiceModeAvailable('chat')).toBe(true)
})

it('retains voice for explicitly enabled builds', async () => {
  vi.stubGlobal('__BRAZIER_VOICE_ENABLED__', true)
  const features = await import('./buildFeatures')
  expect(features.voiceModeAvailable('voice')).toBe(true)
})
