import { describe, expect, it } from 'vitest'

import { agentRunWasInterrupted } from './agentApi'

describe('agentRunWasInterrupted', () => {
  it('is true for a recorded run this app is no longer carrying out', () => {
    expect(agentRunWasInterrupted('running', 'session-1', { activeSessions: [] })).toBe(true)
    expect(agentRunWasInterrupted('running', 'session-1', { activeSessions: ['other'] })).toBe(true)
  })

  it('leaves a live run, a finished run and an unknown worker alone', () => {
    expect(agentRunWasInterrupted('running', 'session-1', { activeSessions: ['session-1'] })).toBe(false)
    expect(agentRunWasInterrupted('completed', 'session-1', { activeSessions: [] })).toBe(false)
    expect(agentRunWasInterrupted('running', 'session-1', null)).toBe(false)
    expect(agentRunWasInterrupted('running', 'session-1', {})).toBe(false)
  })
})
