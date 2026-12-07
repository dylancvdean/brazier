import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { keepGenerated, readGenerateHistory, writeGenerateHistory } from './generateHistory'

beforeEach(() => {
  const values = new Map<string, string>()
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => values.set(key, value)
  })
})

afterEach(() => vi.unstubAllGlobals())

describe('generation history of a profile that is not on screen', () => {
  it('gains the result without touching the history of the profile on screen', () => {
    writeGenerateHistory('home', [{ id: 'older' }] as never)
    writeGenerateHistory('office', [{ id: 'office-only' }] as never)

    keepGenerated('home', { id: 'finished-late' } as never)

    expect(readGenerateHistory('home').map((entry) => entry.id)).toEqual([
      'finished-late',
      'older'
    ])
    expect(readGenerateHistory('office').map((entry) => entry.id)).toEqual(['office-only'])
  })
})
