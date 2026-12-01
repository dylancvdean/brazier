import { describe, expect, it } from 'vitest'

import { createRendererRecovery } from './rendererRecovery'

describe('createRendererRecovery', () => {
  it('reloads a crashed renderer and ignores a clean exit', () => {
    const recover = createRendererRecovery(() => 0)
    expect(recover('crashed')).toBe('reload')
    expect(recover('oom')).toBe('reload')
    expect(recover('clean-exit')).toBe('ignore')
  })

  it('stops reloading a renderer that keeps dying, then recovers after a quiet spell', () => {
    let time = 0
    const recover = createRendererRecovery(() => time, 2, 1000)
    expect(recover('crashed')).toBe('reload')
    time = 100
    expect(recover('crashed')).toBe('reload')
    time = 200
    expect(recover('crashed')).toBe('give-up')
    time = 5000
    expect(recover('crashed')).toBe('reload')
  })
})
