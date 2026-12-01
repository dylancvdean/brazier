import { describe, expect, it } from 'vitest'
import type { DaemonUser } from '../../api'
import { deviceCountLabel, hostAccess, inviteAgentBlock, removeUserWarning, userNameFor } from './hostUserRules'

const owner: DaemonUser = { id: 'admin', name: 'Owner', role: 'admin', agent_allowed: true }
const maya: DaemonUser = { id: 'u1', name: 'Maya', role: 'member', agent_allowed: false, device_count: 2 }

describe('host users', () => {
  it('treats the local owner key and a host without users as full access', () => {
    expect(hostAccess({})).toEqual({ admin: false, canManage: true })
    expect(hostAccess({ client: { scopes: [], owner: true }, user: owner })).toMatchObject({
      admin: true,
      canManage: true
    })
  })

  it('lets a member manage only with the management scope, never as admin', () => {
    const user = { id: 'u1', name: 'Maya', role: 'member' as const, agent_allowed: false }
    expect(hostAccess({ client: { scopes: ['inference'], owner: false }, user })).toMatchObject({
      admin: false,
      canManage: false
    })
    expect(
      hostAccess({ client: { scopes: ['inference', 'management'], owner: false }, user })
    ).toMatchObject({ admin: false, canManage: true })
  })

  it('blocks Agent in an invite for a member until the owner allows it', () => {
    expect(inviteAgentBlock(maya)).toContain('Maya')
    expect(inviteAgentBlock({ ...maya, agent_allowed: true })).toBeNull()
    expect(inviteAgentBlock(owner)).toBeNull()
    expect(inviteAgentBlock(undefined)).toBeNull()
  })

  it('says what removing a user deletes and how many devices stop', () => {
    const text = removeUserWarning(maya, 'this computer')
    expect(text).toContain('permanently deletes their chats, memories')
    expect(text).toContain('Their 2 devices stop working')
    expect(removeUserWarning({ ...maya, device_count: 0 }, 'Lab')).not.toContain('stop working')
  })

  it('labels devices and names', () => {
    expect([0, 1, 3].map(deviceCountLabel)).toEqual(['No devices', '1 device', '3 devices'])
    expect(userNameFor([owner, maya], 'u1')).toBe('Maya')
    expect(userNameFor([owner], 'gone')).toBe('Unknown user')
  })
})
