import { describe, expect, it } from 'vitest'

import { agentRunWasInterrupted } from './agentApi'

const now = Date.parse('2026-11-30T12:00:00Z')
const session = (status: string, updated: string): Parameters<typeof agentRunWasInterrupted>[0] => ({
  id: 'session-1',
  last_run_status: status,
  updated_at: updated
})

describe('agentRunWasInterrupted', () => {
  it('is true for a long-quiet run this app is not carrying out', () => {
    expect(agentRunWasInterrupted(session('running', '2026-11-30 11:00:00'), { activeSessions: [] }, now)).toBe(true)
    expect(
      agentRunWasInterrupted(session('running', '2026-11-30T11:00:00Z'), { activeSessions: ['other'] }, now)
    ).toBe(true)
  })

  it('leaves alone a run another device may still be carrying out', () => {
    expect(agentRunWasInterrupted(session('running', '2026-11-30 11:58:00'), { activeSessions: [] }, now)).toBe(false)
    expect(agentRunWasInterrupted(session('running', 'not a date'), { activeSessions: [] }, now)).toBe(false)
  })

  it('leaves a live run, a finished run and an unknown worker alone', () => {
    const old = '2026-11-30 11:00:00'
    expect(agentRunWasInterrupted(session('running', old), { activeSessions: ['session-1'] }, now)).toBe(false)
    expect(agentRunWasInterrupted(session('completed', old), { activeSessions: [] }, now)).toBe(false)
    expect(agentRunWasInterrupted(session('running', old), null, now)).toBe(false)
    expect(agentRunWasInterrupted(session('running', old), {}, now)).toBe(false)
  })
})
