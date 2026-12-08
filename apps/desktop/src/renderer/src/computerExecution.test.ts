import { beforeEach, describe, expect, it, vi } from 'vitest'

import { computerExecutionMode, setComputerExecutionMode } from './computerExecution'

const remote = { id: 'r1', kind: 'remote' as const }

const stored = new Map<string, string>()
vi.stubGlobal('window', {
  localStorage: {
    getItem: (key: string) => stored.get(key) ?? null,
    setItem: (key: string, value: string) => void stored.set(key, value),
    clear: () => stored.clear()
  },
  dispatchEvent: () => true
})
vi.stubGlobal('Event', class {})

describe('computer execution mode', () => {
  beforeEach(() => window.localStorage.clear())

  it('is the selected daemon when this computer is selected', () => {
    expect(computerExecutionMode({ id: 'local', kind: 'local' }, 'darwin')).toBe('host')
  })

  it('defaults to this computer on a remote and remembers a change per connection', () => {
    expect(computerExecutionMode(remote, 'darwin')).toBe('local')
    setComputerExecutionMode(remote, 'host')
    expect(computerExecutionMode(remote, 'darwin')).toBe('host')
    expect(computerExecutionMode({ id: 'r2', kind: 'remote' }, 'darwin')).toBe('local')
  })

  it('stays on the host on Windows, which cannot run computer use itself', () => {
    expect(computerExecutionMode(remote, 'win32')).toBe('host')
  })
})
