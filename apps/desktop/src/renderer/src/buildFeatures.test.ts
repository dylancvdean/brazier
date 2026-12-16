import { afterEach, expect, it, vi } from 'vitest'

afterEach(() => { vi.unstubAllGlobals(); vi.resetModules() })

it('keeps voice unavailable in a default build', async () => {
  const features = await import('./buildFeatures')
  expect(features.VOICE_ENABLED).toBe(false)
  expect(features.voiceModeAvailable('voice')).toBe(false)
  expect(features.voiceModeAvailable('chat')).toBe(true)
})

it('keeps legacy voice disabled even if the old build global is set', async () => {
  vi.stubGlobal('__BRAZIER_VOICE_ENABLED__', true)
  const features = await import('./buildFeatures')
  expect(features.VOICE_ENABLED).toBe(false)
  expect(features.voiceModeAvailable('voice')).toBe(false)
})
