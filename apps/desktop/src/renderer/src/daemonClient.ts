import { computerExecutionMode } from './computerExecution'
import { daemonAvailability, daemonFetch, daemonVerificationPending, setDaemonAvailability } from './daemonAvailability'

type Connection = Awaited<ReturnType<typeof window.brazier.getConnection>>
type ConnectionProfile = Connection['profile']
const ACTIVE_CONNECTION_PROFILE_KEY = 'brazier.activeConnectionProfile.v1'
let connectionPromise: Promise<Connection> | undefined
let cachedAddress: string | undefined

export function invalidateConnectionCache(): void {
  connectionPromise = undefined
  cachedAddress = undefined
}

export function cacheVerifiedConnection(ready: Connection): void {
  if (connectionPromise && !cachedAddress) return
  if (cachedAddress === ready.address) return
  if (cachedAddress && cachedAddress !== ready.address) setDaemonAvailability('checking')
  cachedAddress = ready.address
  connectionPromise = Promise.resolve(ready)
}

export function rememberConnectionProfile(profile: ConnectionProfile): void {
  try {
    localStorage.setItem(ACTIVE_CONNECTION_PROFILE_KEY, profile.id)
  } catch {
    // Profile-scoped caches are best-effort.
  }
}

export function rememberedConnectionProfileId(): string {
  try {
    return localStorage.getItem(ACTIVE_CONNECTION_PROFILE_KEY) || 'local'
  } catch {
    return 'local'
  }
}

if (typeof window !== 'undefined' && window.brazier?.onConnectionProfileChanged) {
  window.brazier.onConnectionProfileChanged((profile) => {
    invalidateConnectionCache()
    rememberConnectionProfile(profile)
    setDaemonAvailability('checking')
  })
}

if (typeof window !== 'undefined' && window.brazier?.onConnectionProfileRenamed) {
  // Same daemon, new label: refetch the summary without pausing requests.
  window.brazier.onConnectionProfileRenamed(() => invalidateConnectionCache())
}

export async function connection(): Promise<Connection> {
  connectionPromise ??= window.brazier.getConnection()
  const pending = connectionPromise
  try {
    const ready = await pending
    if (connectionPromise !== pending) {
      throw new DOMException('The selected connection changed.', 'AbortError')
    }
    cachedAddress = ready.address
    rememberConnectionProfile(ready.profile)
    return ready
  } catch (error) {
    if (connectionPromise === pending) {
      invalidateConnectionCache()
      if (!daemonVerificationPending()) setDaemonAvailability('offline')
    }
    throw error
  }
}

/**
 * Base URL of the daemon that owns agent sessions. It is the selected daemon
 * unless a remote profile keeps agent execution on this computer.
 */
export async function agentDaemonAddress(): Promise<string> {
  const daemon = await connection()
  if (daemon.agent_execution?.mode !== 'local') return daemon.address
  if (!daemon.agent_address) {
    throw new Error(daemon.agent_problem ?? 'This computer cannot run agent tasks right now.')
  }
  return daemon.agent_address
}

/** `request`, addressed to the daemon that runs agent sessions. */
export async function agentRequest<T>(path: string, init?: RequestInit): Promise<T> {
  return requestAt(await agentDaemonAddress(), path, init)
}

/**
 * `request`, addressed to this computer's daemon. Chat's `computer_use` tool
 * acts on the computer the person is at, whichever daemon serves the model.
 */
export async function localComputerRequest<T>(path: string, init?: RequestInit): Promise<T> {
  return requestAt(await window.brazier.computer.localAddress(), path, init)
}

/**
 * Base URL of the daemon Computer mode acts on: the selected daemon, or this
 * computer's when a remote profile keeps computer use here.
 */
export async function computerDaemonAddress(): Promise<string> {
  const daemon = await connection()
  if (computerExecutionMode(daemon.profile) !== 'local') return daemon.address
  return window.brazier.computer.localAddress()
}

/** `request`, addressed to the daemon Computer mode acts on. */
export async function computerRequest<T>(
  path: string,
  init?: RequestInit,
  address: Promise<string> = computerDaemonAddress()
): Promise<T> {
  return requestAt(await address, path, init)
}

export async function request<T>(path: string, init?: RequestInit): Promise<T> {
  const daemon = await connection()
  return requestAt(daemon.address, path, init)
}

export async function requestAt<T>(address: string, path: string, init?: RequestInit): Promise<T> {
  const headers = new Headers(init?.headers)
  headers.set('content-type', 'application/json')
  const response = await daemonFetch(`${address}${path}`, { ...init, headers })
  if (!response.ok) {
    const payload = (await response.json().catch(() => null)) as {
      error?: { message?: string }
    } | null
    throw new Error(payload?.error?.message ?? `Request failed with status ${response.status}.`)
  }
  if (response.status === 204 || response.status === 205) return undefined as T
  return response.json() as Promise<T>
}

/** Re-verify the daemon on demand, e.g. after main restarted it for pairing. */
export async function ensureHealthyDaemon(): Promise<void> {
  if (daemonAvailability() === 'healthy') return
  const result = await window.brazier.verifyConnection()
  if (result.status !== 'healthy') throw new Error(result.message)
  setDaemonAvailability('healthy')
}
