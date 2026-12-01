/** Wording and rules for a host's users, kept apart from the view so they can be tested. */
import type { DaemonUser } from '../../api'

export type HostAccess = {
  /** Who this device is on the host. Undefined on a host without users. */
  user?: { id: string; name: string; role: 'admin' | 'member'; agent_allowed: boolean }
  /** This device acts as the host's owner. */
  admin: boolean
  /** This device may list and change invites and devices at all. */
  canManage: boolean
}

export function hostAccess(daemon: {
  client?: { scopes: readonly string[]; owner: boolean }
  user?: HostAccess['user']
}): HostAccess {
  const canManage = !daemon.client || daemon.client.owner || daemon.client.scopes.includes('management')
  return {
    ...(daemon.user ? { user: daemon.user } : {}),
    admin: daemon.user?.role === 'admin',
    canManage
  }
}

export function userNameFor(users: readonly DaemonUser[], id: string | undefined): string {
  return users.find((user) => user.id === id)?.name ?? 'Unknown user'
}

/** Why an invite for this user cannot include Agent, or null when it can. */
export function inviteAgentBlock(user: DaemonUser | undefined): string | null {
  return user?.role === 'member' && !user.agent_allowed
    ? `Agent and Computer Use are off for ${user.name}. Allow them under People first.`
    : null
}

export function deviceCountLabel(count: number): string {
  return count === 0 ? 'No devices' : count === 1 ? '1 device' : `${count} devices`
}

/** What removing a user destroys, said before the admin confirms. */
export function removeUserWarning(user: DaemonUser, hostName: string): string {
  const devices = user.device_count ?? 0
  const access =
    devices === 0
      ? ''
      : devices === 1
        ? ' Their device stops working at once.'
        : ` Their ${devices} devices stop working at once.`
  return `Remove ${user.name} from ${hostName}? This permanently deletes their chats, memories, files, generations and agent sessions on this host.${access} It cannot be undone.`
}
