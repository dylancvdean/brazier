/**
 * Wording for where work happens: which machine serves the model, which one
 * runs agent sessions, and what a saved connection's health means.
 */
import type { ConnectionProfileStatus } from './api'
import type { ActiveConnectionProfile } from './connectionProfile'

export type ProbeState = ConnectionProfileStatus | { status: 'checking' } | undefined

export function connectionStatusLabel(state: ProbeState): string {
  switch (state?.status) {
    case 'healthy':
      return `Connected · v${state.version}`
    case 'checking':
      return 'Checking…'
    case 'offline':
      return 'Unreachable'
    case 'unauthorized':
      return 'Access revoked · pair again'
    case 'forbidden':
      return 'Access denied by the host'
    case 'identity-changed':
      return 'Different daemon at this address'
    default:
      return ''
  }
}

/** What the user can do about a connection that is not healthy. */
export function connectionStatusAdvice(state: ProbeState, name: string): string | null {
  switch (state?.status) {
    case 'offline':
      return `${name} did not answer. Check that it is on and reachable from this network, then reconnect.`
    case 'unauthorized':
      return `${name} no longer accepts this device's credential. Ask its owner for a new invite and pair again from Connections.`
    case 'forbidden':
      return `${name} denied access to this device. Its owner can grant more access with a new invite.`
    case 'identity-changed':
      return `The address saved for ${name} now answers as a different daemon. Remove this connection and pair again if that is expected.`
    default:
      return null
  }
}

export function statusDotClass(state: ProbeState): string {
  if (!state || state.status === 'checking') return 'checking'
  return state.status === 'healthy' ? 'healthy' : 'offline'
}

/** Who this device is on the selected host, as `daemon/info` reports it. */
export type HostIdentity = {
  id: string
  name: string
  role: 'admin' | 'member'
  agent_allowed: boolean
  /** Absent on a host from before the setting existed. */
  remote_computer_use?: boolean
}

/**
 * The name to show beside a remote host: the member this device is paired as.
 * The host's owner sees the host alone, as before users existed.
 */
export function remoteUserLabel(
  profile: ActiveConnectionProfile,
  user: HostIdentity | undefined
): string | null {
  return profile.kind === 'remote' && user?.role === 'member' ? user.name : null
}

/** One line saying whose data this device sees on a remote host. */
export function remoteIdentityNote(
  profile: ActiveConnectionProfile,
  user: HostIdentity | undefined
): string | null {
  if (profile.kind !== 'remote' || !user) return null
  return user.role === 'admin'
    ? `You are the owner of ${profile.name}.`
    : `You are ${user.name} on ${profile.name}. Your chats, memories and files there are private to you; models and settings are shared.`
}

/**
 * The two machines Computer mode can act on while a remote serves the model.
 * Acting on the remote needs its owner to allow remote computer use for you.
 */
export function computerExecutionChoices(
  profile: ActiveConnectionProfile,
  user: HostIdentity | undefined,
  localAvailable: boolean,
  /** Connected with the host's own key rather than as a paired device. */
  owner = false
): AgentExecutionChoice[] {
  if (profile.kind !== 'remote') return []
  return [
    {
      mode: 'host',
      label: profile.name,
      detail: `Controls a browser or the screen on ${profile.hostLabel}.`,
      disabledReason:
        !owner && user?.remote_computer_use === false
          ? `Remote computer use is off for you on ${profile.name}. Its owner can turn it on under Users.`
          : null
    },
    {
      mode: 'local',
      label: 'This computer',
      detail: `Controls a browser or the screen here. ${profile.name} only serves the model.`,
      disabledReason: localAvailable ? null : 'Computer use isn’t available on Windows yet.'
    }
  ]
}

export type AgentExecutionChoice = {
  mode: 'host' | 'local'
  label: string
  detail: string
  disabledReason: string | null
}

/**
 * The two places an agent can run while a remote serves the model. Running on
 * the remote needs its `agent` scope; running here needs only inference.
 */
export function agentExecutionChoices(
  profile: ActiveConnectionProfile,
  scopes: readonly string[] | undefined,
  user?: HostIdentity
): AgentExecutionChoice[] {
  if (profile.kind !== 'remote') return []
  const remoteAllowed = !scopes || scopes.includes('agent')
  const userBlocked = user?.role === 'member' && !user.agent_allowed
  return [
    {
      mode: 'host',
      label: profile.name,
      detail: `Tools, files and commands run on ${profile.hostLabel}.`,
      disabledReason: remoteAllowed
        ? null
        : userBlocked
          ? `The owner of ${profile.name} has not turned on Agent for you. Ask them to allow it, then pair this device again with Agent access.`
          : `This device is not allowed to run agent tasks on ${profile.name}.`
    },
    {
      mode: 'local',
      label: 'This computer',
      detail: `Tools, files and commands run here. ${profile.name} only serves the model.`,
      disabledReason: null
    }
  ]
}
