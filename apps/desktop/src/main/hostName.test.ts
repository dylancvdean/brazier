import { describe, expect, it } from 'vitest'
import { hostDisplayName } from './hostName'

describe('hostDisplayName', () => {
  it('uses the computer name without a local-network suffix', () => {
    expect(hostDisplayName('Studio-Mac.local')).toBe('Studio-Mac')
    expect(hostDisplayName('  basement-gpu ')).toBe('basement-gpu')
  })

  it('leaves the daemon default in place when the OS name says nothing', () => {
    expect(hostDisplayName('')).toBeUndefined()
    expect(hostDisplayName('localhost')).toBeUndefined()
    expect(hostDisplayName('localhost.localdomain')).toBeUndefined()
  })

  it('stays within what the daemon accepts as a name', () => {
    expect(hostDisplayName('a\u0007b\u0085c\u007f')).toBe('abc')
    expect([...hostDisplayName('x'.repeat(200))!]).toHaveLength(80)
  })
})
