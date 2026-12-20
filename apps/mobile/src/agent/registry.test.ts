import { describe, expect, it } from 'vitest'

import { normalizeRuntimeId } from './registry'

describe('normalizeRuntimeId', () => {
  it('keeps live catalog ids and falls back for unknown ones', () => {
    expect(normalizeRuntimeId('light')).toBe('light')
    expect(normalizeRuntimeId('heavy')).toBe('heavy')
    expect(normalizeRuntimeId('simple')).toBe('light')
    expect(normalizeRuntimeId('powerful')).toBe('heavy')
    expect(normalizeRuntimeId('')).toBe('light')
    expect(normalizeRuntimeId(null)).toBe('light')
    expect(normalizeRuntimeId('omp')).toBe('light')
  })
})
