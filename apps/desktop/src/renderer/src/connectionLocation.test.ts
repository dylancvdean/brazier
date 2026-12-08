import { describe, expect, it } from 'vitest'

import {
  agentExecutionChoices,
  computerExecutionChoices,
  connectionStatusAdvice,
  connectionStatusLabel,
  remoteIdentityNote,
  remoteUserLabel,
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

describe('who this device is on a remote', () => {
  const maya = { id: 'u1', name: 'Maya', role: 'member' as const, agent_allowed: false }
  const owner = { id: 'admin', name: 'Owner', role: 'admin' as const, agent_allowed: true }

  it('names a member beside the host and leaves the owner and this computer as they were', () => {
    expect(remoteUserLabel(remote, maya)).toBe('Maya')
    expect(remoteUserLabel(remote, owner)).toBeNull()
    expect(remoteUserLabel(remote, undefined)).toBeNull()
    expect(remoteUserLabel(LOCAL_CONNECTION_PROFILE, owner)).toBeNull()
  })

  it('says whose data the device sees', () => {
    expect(remoteIdentityNote(remote, maya)).toContain('You are Maya on Lab GPU')
    expect(remoteIdentityNote(remote, owner)).toBe('You are the owner of Lab GPU.')
    expect(remoteIdentityNote(LOCAL_CONNECTION_PROFILE, owner)).toBeNull()
  })

  it('explains that the owner has not allowed Agent for a member', () => {
    const [host] = agentExecutionChoices(remote, ['inference'], maya)
    expect(host.disabledReason).toContain('has not turned on Agent for you')
    const [allowed] = agentExecutionChoices(remote, ['inference'], { ...maya, agent_allowed: true })
    expect(allowed.disabledReason).toContain('not allowed to run agent tasks')
  })
})

describe('computer execution choices', () => {
  const user = { id: 'u1', name: 'Dee', role: 'member' as const, agent_allowed: true }

  it('offers nothing while this computer is selected', () => {
    expect(computerExecutionChoices(LOCAL_CONNECTION_PROFILE, undefined, true)).toEqual([])
  })

  it('disables the host until its owner allows remote computer use', () => {
    const [host, local] = computerExecutionChoices(
      remote,
      { ...user, remote_computer_use: false },
      true
    )
    expect(host.disabledReason).toContain('Remote computer use is off')
    expect(local.disabledReason).toBeNull()
    const [allowed] = computerExecutionChoices(remote, { ...user, remote_computer_use: true }, true)
    expect(allowed.disabledReason).toBeNull()
    // The host's own key is never limited by the per-user setting.
    expect(
      computerExecutionChoices(remote, { ...user, remote_computer_use: false }, true, true)[0]
        .disabledReason
    ).toBeNull()
    // A host from before the setting does not report it and is not blocked.
    expect(computerExecutionChoices(remote, user, true)[0].disabledReason).toBeNull()
  })

  it('disables this computer where computer use is unavailable', () => {
    expect(computerExecutionChoices(remote, user, false)[1].disabledReason).toContain('Windows')
  })
})
