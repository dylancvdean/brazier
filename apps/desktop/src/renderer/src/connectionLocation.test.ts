import { describe, expect, it } from 'vitest'

import {
  agentExecutionChoices,
  connectionStatusAdvice,
  connectionStatusLabel,
  statusDotClass
} from './connectionLocation'
import { agentHostProfile, LOCAL_CONNECTION_PROFILE } from './connectionProfile'

const remote = {
  id: 'r1',
  name: 'Lab GPU',
  kind: 'remote' as const,
  baseUrl: 'https://lab.example:7614',
  hostLabel: 'lab.example:7614'
}

describe('connection status wording', () => {
  it('names each failure and what to do about it', () => {
    expect(connectionStatusLabel({ status: 'healthy', version: '1.2.3' })).toBe('Connected · v1.2.3')
    expect(connectionStatusLabel({ status: 'unauthorized', message: '' })).toContain('pair again')
    expect(connectionStatusAdvice({ status: 'offline', message: '' }, 'Lab GPU')).toContain(
      'reachable'
    )
    expect(connectionStatusAdvice({ status: 'unauthorized', message: '' }, 'Lab GPU')).toContain(
      'new invite'
    )
    expect(connectionStatusAdvice({ status: 'healthy', version: '1' }, 'Lab GPU')).toBeNull()
    expect(statusDotClass(undefined)).toBe('checking')
    expect(statusDotClass({ status: 'identity-changed', message: '' })).toBe('offline')
  })
})

describe('agent execution choices', () => {
  it('offers nothing while this computer is selected', () => {
    expect(agentExecutionChoices(LOCAL_CONNECTION_PROFILE, undefined)).toEqual([])
  })

  it('offers the remote and this computer on a remote', () => {
    const choices = agentExecutionChoices(remote, ['inference', 'agent'])
    expect(choices.map((choice) => [choice.mode, choice.label, choice.disabledReason])).toEqual([
      ['host', 'Lab GPU', null],
      ['local', 'This computer', null]
    ])
  })

  it('disables remote execution when the credential lacks the agent scope', () => {
    const [host, local] = agentExecutionChoices(remote, ['inference'])
    expect(host.disabledReason).toContain('not allowed')
    expect(local.disabledReason).toBeNull()
  })

  it('treats agent paths as local when the agent runs on this computer', () => {
    expect(agentHostProfile(remote)).toBe(remote)
    expect(agentHostProfile({ ...remote, agentOnThisComputer: true })).toBe(
      LOCAL_CONNECTION_PROFILE
    )
  })
})
