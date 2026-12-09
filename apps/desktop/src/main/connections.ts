import { randomBytes, randomUUID } from 'node:crypto'
import {
  mkdirSync,
  readFileSync,
  renameSync,
  rmSync,
  writeFileSync
} from 'node:fs'
import { request as httpsRequest } from 'node:https'
import { isIP } from 'node:net'
import { hostname, networkInterfaces } from 'node:os'
import type { TLSSocket } from 'node:tls'
import { dirname } from 'node:path'

import { isCertificateSha256, normalizeShareableOrigin } from '../../../../packages/pairing/src/invite'
import { certificateFetch, UNTRUSTED_CERTIFICATE } from '../agent/certificateFetch'
import { isRendererDevelopmentOrigin } from './rendererTrust'
import { hostDisplayName } from './hostName'

export const LOCAL_CONNECTION_PROFILE_ID = 'local'
export const MANAGEMENT_API_MAJOR = 1
export const DEFAULT_HANDSHAKE_TIMEOUT_MS = 5_000

export type ClientScope = 'inference' | 'management' | 'agent'

export type LocalConnectionProfile = {
  id: typeof LOCAL_CONNECTION_PROFILE_ID
  name: 'Local'
  kind: 'local'
  baseUrl: null
  apiKey: null
}

export type RemoteConnectionProfile = {
  id: string
  name: string
  kind: 'remote'
  baseUrl: string
  apiKey: string | null
  daemonInstanceId?: string
  /** Agent sessions and tools run on this computer; only inference is remote. */
  agentOnThisComputer?: boolean
  /** SHA-256 of the host's own HTTPS certificate, from the invite that paired it. */
  certificateSha256?: string
  /** The name is the host's own and changes with it; a name typed here stays. */
  followsHostName?: boolean
}

/** Which machine runs agent sessions and their tools. */
export type AgentExecutionMode = 'host' | 'local'

export type AgentExecutionState = {
  mode: AgentExecutionMode
  /** Only a remote profile has a second machine to choose. */
  selectable: boolean
}

/** Agent daemon connection; `inference` is set when it differs. */
export type AgentWorkerConnection = {
  address: string
  apiKey: string | null
  certificateSha256?: string
  inference?: { address: string; apiKey: string | null; certificateSha256?: string }
}

export type ConnectionProfile = LocalConnectionProfile | RemoteConnectionProfile

/** Secret-free profile metadata that is safe to expose to the renderer. */
export type ConnectionProfileView =
  | {
      id: typeof LOCAL_CONNECTION_PROFILE_ID
      name: 'Local'
      kind: 'local'
      baseUrl: null
      hostLabel: string
      hasApiKey: false
    }
  | {
      id: string
      name: string
      kind: 'remote'
      baseUrl: string
      hostLabel: string
      hasApiKey: boolean
    }

export type RemoteConnectionProfileInput = {
  id?: string
  name: string
  kind?: 'remote'
  baseUrl: string
  apiKey?: string | null
}

export type PairingClaimInput = {
  id?: string
  name: string
  baseUrl: string
  pairingId: string
  code: string
  expectedDaemonInstanceId?: string
  /** The certificate the invite says the host serves. */
  certificateSha256?: string
}

export type PairingPreview = {
  /** This computer's automatic name, supplied by the desktop bridge. */
  deviceName?: string
  pairing: {
    id: string
    client_name: string
    scopes: ClientScope[]
    expires_at: number
  }
  daemon: { instance_id: string; display_name: string }
  /** The user the new device will belong to. Absent from hosts without users. */
  user?: HostUser
  /** What the host requires a client to show before the invite is accepted. */
  warnings: HostWarning[]
}

/** A person who uses a host. Every paired device belongs to one. */
export type HostUser = {
  id: string
  name: string
  role: 'admin' | 'member'
  agent_allowed: boolean
  /** Whether this user's paired devices may use Computer Use on the host. Absent on older hosts. */
  remote_computer_use?: boolean
}

export type HostWarning = { code: string; message: string }

export function hostUser(value: unknown): HostUser | undefined {
  if (typeof value !== 'object' || value === null) return undefined
  const candidate = value as Record<string, unknown>
  if (typeof candidate.id !== 'string' || !candidate.id || typeof candidate.name !== 'string') {
    return undefined
  }
  return {
    id: candidate.id,
    name: candidate.name.trim().slice(0, 120) || 'Unnamed user',
    role: candidate.role === 'admin' ? 'admin' : 'member',
    agent_allowed: candidate.agent_allowed === true,
    ...(typeof candidate.remote_computer_use === 'boolean'
      ? { remote_computer_use: candidate.remote_computer_use }
      : {})
  }
}

export function hostWarnings(value: unknown): HostWarning[] {
  if (!Array.isArray(value)) return []
  return value.flatMap((entry) => {
    const candidate = entry as { code?: unknown; message?: unknown } | null
    return typeof candidate?.message === 'string' && candidate.message.trim()
      ? [{
          code: typeof candidate.code === 'string' ? candidate.code : 'warning',
          message: candidate.message.trim().slice(0, 1_000)
        }]
      : []
  })
}

export type VerifiedPairingOrigin = { hostName: string; previewReachable: boolean; certificateSha256?: string }

export type ConnectionVerification =
  | ({ status: 'healthy' } & Omit<DaemonConnection, 'api_key'>)
  | { status: 'offline' | 'unauthorized' | 'forbidden' | 'identity-changed'; message: string }

export type PairedClient = {
  id: string
  name: string
  scopes: ClientScope[]
  created_at: string
  last_used_at?: string | null
  revoked_at?: string | null
}

export type ClaimedConnection = {
  profile: ConnectionProfileSummary
  daemon: DaemonInfo
  client: PairedClient
}

export type ConnectionProfileSummary = {
  id: string
  name: string
  kind: 'local' | 'remote'
  baseUrl: string | null
  hostLabel: string
  /** A remote profile whose agent sessions and tools run on this computer. */
  agentOnThisComputer?: true
}

export type ConnectionProfileStatus =
  | { status: 'healthy'; version: string }
  | {
      status: 'offline' | 'unauthorized' | 'forbidden' | 'identity-changed'
      message: string
    }

export type DaemonInfo = {
  product: 'brazier'
  version: string
  boot_id?: string
  management_api: {
    major: number
    minor: number
  }
  openai_api?: {
    chat_completions?: string
    responses?: string
  }
  daemon?: {
    instance_id: string
    display_name: string
    /** The owner named the host; absent from hosts that cannot be renamed. */
    custom_name?: boolean
    platform: string
    architecture: string
  }
  client?: {
    id: string
    name: string
    scopes: ClientScope[]
    owner: boolean
  }
  /** Who this device is on the host. Absent from hosts without users. */
  user?: HostUser
}

export type DaemonConnection = {
  address: string
  api_key: string | null
  profile: ConnectionProfileSummary
  daemon: DaemonInfo
  /** SHA-256 of the host's own HTTPS certificate, when its invite carried one. */
  certificate_sha256?: string
}

export type ConnectionTestResult = Pick<DaemonConnection, 'profile' | 'daemon'>

type StoredConnectionProfiles = {
  version: 1
  activeId: string
  profiles: RemoteConnectionProfile[]
}

type LocalDaemonHandle = {
  address: string
  api_key: string | null
  local_control_key?: string | null
  boot_id?: string
}

export type ConnectionProfileManagerDependencies = {
  startLocal: () => Promise<LocalDaemonHandle>
  stopLocal: () => void | Promise<void>
  discardGenerationReferences?: () => Promise<void>
  ensureLocalDaemon?: () => Promise<DaemonConnection>
  fetch?: typeof fetch
  handshakeTimeoutMs?: number
}

export type ConnectionCredentialCodec = {
  encrypt: (plaintext: string) => string
  decrypt: (ciphertext: string) => string
}

const LOCAL_PROFILE: LocalConnectionProfile = Object.freeze({
  id: LOCAL_CONNECTION_PROFILE_ID,
  name: 'Local',
  kind: 'local',
  baseUrl: null,
  apiKey: null
})

function cleanName(value: unknown): string {
  if (typeof value !== 'string' || !value.trim()) {
    throw new Error('Connection profile name is required.')
  }
  const name = value.trim()
  if (name.length > 80) throw new Error('Connection profile name must be 80 characters or fewer.')
  return name
}

function validStoredId(value: unknown): value is string {
  return (
    typeof value === 'string' &&
    value !== LOCAL_CONNECTION_PROFILE_ID &&
    /^[a-zA-Z0-9][a-zA-Z0-9_-]{0,127}$/.test(value)
  )
}

/**
 * Normalize a daemon address to an HTTP(S) origin.
 *
 * Renderer API clients append absolute API paths, so accepting a path prefix
 * here would silently discard it and point requests at the wrong service.
 * Credentials also belong in the explicit bearer-token field, never the URL.
 */
export function normalizeDaemonBaseUrl(value: string): string {
  const input = value.trim()
  if (!input) throw new Error('Daemon URL is required.')
  let url: URL
  try {
    url = new URL(input)
  } catch {
    throw new Error('Daemon URL must be a valid http:// or https:// URL.')
  }
  if (url.protocol !== 'http:' && url.protocol !== 'https:') {
    throw new Error('Daemon URL must use http:// or https://.')
  }
  if (!url.hostname) throw new Error('Daemon URL must include a host.')
  if (url.username || url.password) {
    throw new Error('Put the host API key in the API key field, not in the URL.')
  }
  if ((url.pathname && url.pathname !== '/') || url.search || url.hash) {
    throw new Error('Daemon URL must be an origin without a path, query, or fragment.')
  }
  return url.origin
}

function privateIpv4(hostname: string): boolean {
  const parts = hostname.split('.').map(Number)
  if (parts.length !== 4 || parts.some((part) => !Number.isInteger(part) || part < 0 || part > 255)) {
    return false
  }
  return (
    parts[0] === 10 ||
    parts[0] === 127 ||
    (parts[0] === 100 && parts[1] >= 64 && parts[1] <= 127) ||
    (parts[0] === 169 && parts[1] === 254) ||
    (parts[0] === 172 && parts[1] >= 16 && parts[1] <= 31) ||
    (parts[0] === 192 && parts[1] === 168)
  )
}

function privateIpv6(hostname: string): boolean {
  const host = hostname.toLowerCase().replace(/^\[|\]$/g, '')
  return host === '::1' || host.startsWith('fc') || host.startsWith('fd') || /^fe[89ab]/.test(host)
}

function privateNetworkHostname(hostname: string): boolean {
  const host = hostname.toLowerCase().replace(/^\[|\]$/g, '')
  if (host === 'localhost' || host.endsWith('.localhost')) return true
  if (isIP(host) === 4) return privateIpv4(host)
  if (isIP(host) === 6) return privateIpv6(host)
  // DNS names can be rebound or later resolve publicly. Plaintext credentials
  // are therefore limited to address literals and the special localhost name.
  return false
}

/** Pairing over plaintext is limited to hosts that are explicitly private. */
export function normalizePairingDaemonBaseUrl(value: string): string {
  const address = normalizeDaemonBaseUrl(value)
  const url = new URL(address)
  if (url.protocol === 'http:' && !privateNetworkHostname(url.hostname)) {
    throw new Error('Pairing requires HTTPS unless the host URL names a private-network host.')
  }
  return address
}

function normalizeApiKey(value: unknown): string | null {
  if (typeof value !== 'string') return null
  return value.trim() || null
}

function normalizeRemoteProfile(
  input: RemoteConnectionProfileInput & {
    daemonInstanceId?: string
    agentOnThisComputer?: boolean
    certificateSha256?: string
    followsHostName?: boolean
  },
  makeId: () => string
): RemoteConnectionProfile {
  const id = input.id === undefined ? makeId() : input.id
  if (!validStoredId(id)) {
    throw new Error('Connection profile id is invalid or reserved.')
  }
  const apiKey = normalizeApiKey(input.apiKey)
  const baseUrl = apiKey
    ? normalizePairingDaemonBaseUrl(input.baseUrl)
    : normalizeDaemonBaseUrl(input.baseUrl)
  return {
    id,
    name: cleanName(typeof input.name === 'string' && !input.name.trim()
      ? new URL(baseUrl).host.slice(0, 80)
      : input.name),
    kind: 'remote',
    baseUrl,
    apiKey,
    ...(input.daemonInstanceId ? { daemonInstanceId: input.daemonInstanceId } : {}),
    ...(input.agentOnThisComputer ? { agentOnThisComputer: true } : {}),
    ...(input.followsHostName ? { followsHostName: true } : {}),
    ...(baseUrl.startsWith('https:') && isCertificateSha256(input.certificateSha256)
      ? { certificateSha256: input.certificateSha256 }
      : {})
  }
}

class CredentialDecryptionError extends Error {}

function parseStoredRemote(
  value: unknown,
  credentialCodec?: ConnectionCredentialCodec
): { profile: RemoteConnectionProfile; plaintextCredential: boolean } | null {
  if (typeof value !== 'object' || value === null) return null
  const candidate = value as Record<string, unknown>
  if (candidate.kind !== 'remote' || !validStoredId(candidate.id)) return null
  let apiKey: string | null = null
  let plaintextCredential = false
  if (typeof candidate.encryptedApiKey === 'string' && candidate.encryptedApiKey) {
    if (!credentialCodec) {
      throw new CredentialDecryptionError('Encrypted connection credentials are unavailable.')
    }
    try {
      apiKey = normalizeApiKey(credentialCodec.decrypt(candidate.encryptedApiKey))
    } catch {
      throw new CredentialDecryptionError('A saved connection credential could not be decrypted.')
    }
    if (!apiKey) {
      throw new CredentialDecryptionError('A saved connection credential decrypted to an empty value.')
    }
  } else {
    apiKey = normalizeApiKey(candidate.apiKey)
    plaintextCredential = apiKey !== null
  }
  try {
    return {
      profile: normalizeRemoteProfile(
        {
          id: candidate.id,
          name: typeof candidate.name === 'string' ? candidate.name : '',
          baseUrl: typeof candidate.baseUrl === 'string' ? candidate.baseUrl : '',
          apiKey,
          daemonInstanceId: typeof candidate.daemonInstanceId === 'string'
            ? candidate.daemonInstanceId
            : undefined,
          agentOnThisComputer: candidate.agentOnThisComputer === true,
          followsHostName: candidate.followsHostName === true,
          certificateSha256: typeof candidate.certificateSha256 === 'string'
            ? candidate.certificateSha256
            : undefined
        },
        randomUUID
      ),
      plaintextCredential
    }
  } catch {
    return null
  }
}

function defaultStoredProfiles(): StoredConnectionProfiles {
  return { version: 1, activeId: LOCAL_CONNECTION_PROFILE_ID, profiles: [] }
}

function loadStoredProfiles(
  path: string,
  credentialCodec?: ConnectionCredentialCodec,
  sharedIds?: Set<string>
): { stored: StoredConnectionProfiles; migrateCredentials: boolean } {
  try {
    const parsed = JSON.parse(readFileSync(path, 'utf8')) as Record<string, unknown>
    const profiles: RemoteConnectionProfile[] = []
    const ids = new Set<string>()
    let migrateCredentials = false
    if (Array.isArray(parsed.profiles)) {
      for (const value of parsed.profiles) {
        const loaded = parseStoredRemote(value, credentialCodec)
        if (!loaded || ids.has(loaded.profile.id)) continue
        ids.add(loaded.profile.id)
        profiles.push(loaded.profile)
        migrateCredentials ||= loaded.plaintextCredential && credentialCodec !== undefined
      }
    }
    const activeId =
      typeof parsed.activeId === 'string' &&
      (parsed.activeId === LOCAL_CONNECTION_PROFILE_ID || ids.has(parsed.activeId) || sharedIds?.has(parsed.activeId))
        ? parsed.activeId
        : LOCAL_CONNECTION_PROFILE_ID
    return { stored: { version: 1, activeId, profiles }, migrateCredentials }
  } catch (cause) {
    if (cause instanceof CredentialDecryptionError) throw cause
    return { stored: defaultStoredProfiles(), migrateCredentials: false }
  }
}

function writeStoredProfiles(
  path: string,
  stored: StoredConnectionProfiles,
  credentialCodec?: ConnectionCredentialCodec
): void {
  const directory = dirname(path)
  mkdirSync(directory, { recursive: true, mode: 0o700 })
  const temporary = `${path}.${randomBytes(6).toString('hex')}.tmp`
  const persisted = {
    version: stored.version,
    activeId: stored.activeId,
    profiles: stored.profiles.map((profile) => ({
      id: profile.id,
      name: profile.name,
      kind: profile.kind,
      baseUrl: profile.baseUrl,
      daemonInstanceId: profile.daemonInstanceId,
      ...(profile.agentOnThisComputer ? { agentOnThisComputer: true } : {}),
      ...(profile.followsHostName ? { followsHostName: true } : {}),
      ...(profile.certificateSha256 ? { certificateSha256: profile.certificateSha256 } : {}),
      ...(profile.apiKey
        ? credentialCodec
          ? { encryptedApiKey: credentialCodec.encrypt(profile.apiKey) }
          : { apiKey: profile.apiKey }
        : { apiKey: null })
    }))
  }
  try {
    writeFileSync(temporary, `${JSON.stringify(persisted, null, 2)}\n`, { mode: 0o600, flag: 'wx' })
    renameSync(temporary, path)
  } catch (error) {
    try { rmSync(temporary, { force: true }) } catch { /* Preserve the original write error. */ }
    throw error
  }
}

export interface SharedConnectionProfiles {
  list(): RemoteConnectionProfile[]
  upsert(profile: RemoteConnectionProfile): RemoteConnectionProfile
  delete(id: string): void
}

function sameConnectionTarget(first: ConnectionProfile, second: ConnectionProfile): boolean {
  if (first.kind === 'local' || second.kind === 'local') return first.kind === second.kind
  return first.id === second.id && first.baseUrl === second.baseUrl && first.apiKey === second.apiKey &&
    first.certificateSha256 === second.certificateSha256 &&
    Boolean(first.agentOnThisComputer) === Boolean(second.agentOnThisComputer) &&
    (!first.daemonInstanceId || !second.daemonInstanceId || first.daemonInstanceId === second.daemonInstanceId)
}

export class ConnectionProfileStore {
  private stored: StoredConnectionProfiles
  private selected: ConnectionProfile

  constructor(
    private readonly path: string,
    private readonly makeId: () => string = randomUUID,
    private readonly credentialCodec?: ConnectionCredentialCodec,
    startLocalOnly = false,
    private readonly remoteWritesAllowed = true,
    private readonly shared?: SharedConnectionProfiles
  ) {
    const loaded = startLocalOnly
      ? { stored: defaultStoredProfiles(), migrateCredentials: false }
      : loadStoredProfiles(path, credentialCodec, shared ? new Set(shared.list().map((profile) => profile.id)) : undefined)
    this.stored = loaded.stored
    this.selected = this.get(this.stored.activeId) ?? { ...LOCAL_PROFILE }
    if (loaded.migrateCredentials) this.persist()
  }

  /** Open an empty recovery store without reading a broken primary store. */
  static localOnly(
    path: string,
    makeId: () => string = randomUUID,
    credentialCodec?: ConnectionCredentialCodec
  ): ConnectionProfileStore {
    return new ConnectionProfileStore(path, makeId, credentialCodec, true, false)
  }

  canPersistRemoteCredentials(): boolean {
    return this.remoteWritesAllowed
  }

  list(): ConnectionProfile[] {
    return [{ ...LOCAL_PROFILE }, ...(this.shared?.list() ?? this.stored.profiles).map((profile) => ({ ...profile }))]
  }

  current(): ConnectionProfile {
    // Another app can edit saved profiles without redirecting this app's
    // current conversation or changing its credentials underneath a live run.
    return { ...this.selected }
  }

  get(id: string): ConnectionProfile | undefined {
    if (id === LOCAL_CONNECTION_PROFILE_ID) return { ...LOCAL_PROFILE }
    const profile = (this.shared?.list() ?? this.stored.profiles).find((entry) => entry.id === id)
    return profile ? { ...profile } : undefined
  }

  upsert(
    input: RemoteConnectionProfileInput & {
      daemonInstanceId?: string
      agentOnThisComputer?: boolean
      certificateSha256?: string
      followsHostName?: boolean
    }
  ): RemoteConnectionProfile {
    if (!this.remoteWritesAllowed) {
      throw new Error('Remote credentials cannot be saved while secure storage is unavailable.')
    }
    const profile = normalizeRemoteProfile(input, this.makeId)
    if (this.shared) {
      const saved = this.shared.upsert(profile)
      if (this.selected.id === saved.id) this.selected = { ...saved }
      return { ...saved }
    }
    const existing = this.stored.profiles.findIndex((entry) => entry.id === profile.id)
    const profiles = [...this.stored.profiles]
    if (existing === -1) profiles.push(profile)
    else profiles[existing] = profile
    this.persist({ ...this.stored, profiles })
    if (this.selected.id === profile.id) this.selected = profile
    return { ...profile }
  }

  delete(id: string): boolean {
    if (id === LOCAL_CONNECTION_PROFILE_ID) {
      throw new Error('The reserved Local connection profile cannot be deleted.')
    }
    if (this.shared) {
      const found = this.get(id) !== undefined
      if (!found) return false
      this.shared.delete(id)
      if (this.stored.activeId === id) this.persist({ ...this.stored, activeId: LOCAL_CONNECTION_PROFILE_ID })
      if (this.selected.id === id) this.selected = { ...LOCAL_PROFILE }
      return true
    }
    const profiles = this.stored.profiles.filter((profile) => profile.id !== id)
    if (profiles.length === this.stored.profiles.length) return false
    const activeId = this.stored.activeId === id ? LOCAL_CONNECTION_PROFILE_ID : this.stored.activeId
    this.persist({ ...this.stored, profiles, activeId })
    if (this.selected.id === id) this.selected = { ...LOCAL_PROFILE }
    return true
  }

  select(id: string, expected?: ConnectionProfile): ConnectionProfile {
    const profile = this.get(id)
    if (!profile) throw new Error('Connection profile does not exist.')
    if (expected && !sameConnectionTarget(expected, profile)) {
      throw new Error('The saved connection changed while it was being verified. Try again.')
    }
    if (this.stored.activeId !== id) {
      this.persist({ ...this.stored, activeId: id })
    }
    this.selected = profile
    return profile
  }

  private persist(next = this.stored): void {
    writeStoredProfiles(this.path, next, this.credentialCodec)
    this.stored = next
  }
}

class ConnectionVerificationError extends Error {
  constructor(readonly status: 'unauthorized' | 'forbidden' | 'identity-changed', message: string) {
    super(message)
  }
}

function errorForStatus(status: number): Error {
  if (status === 401) return new ConnectionVerificationError('unauthorized', 'The host rejected this API key. Pair again or replace the key.')
  if (status === 403) return new ConnectionVerificationError('forbidden', 'The host denied access to this client.')
  return new Error(`The host handshake failed with status ${status}.`)
}

const MAX_HANDSHAKE_RESPONSE_BYTES = 1024 * 1024

async function boundedJson(response: Response): Promise<Record<string, unknown> | null> {
  const declared = Number(response.headers.get('content-length'))
  if (Number.isFinite(declared) && declared > MAX_HANDSHAKE_RESPONSE_BYTES) {
    throw new Error('The host response is too large.')
  }
  if (!response.body) return null
  const reader = response.body.getReader()
  const chunks: Uint8Array[] = []
  let length = 0
  for (;;) {
    const { done, value } = await reader.read()
    if (done) break
    length += value.byteLength
    if (length > MAX_HANDSHAKE_RESPONSE_BYTES) {
      await reader.cancel()
      throw new Error('The host response is too large.')
    }
    chunks.push(value)
  }
  const bytes = new Uint8Array(length)
  let offset = 0
  for (const chunk of chunks) {
    bytes.set(chunk, offset)
    offset += chunk.byteLength
  }
  try {
    const value: unknown = JSON.parse(new TextDecoder().decode(bytes))
    return typeof value === 'object' && value !== null ? value as Record<string, unknown> : null
  } catch {
    return null
  }
}

function cleanPairingSecret(value: unknown, label: string): string {
  if (typeof value !== 'string' || !value.trim()) throw new Error(`${label} is required.`)
  const secret = value.trim()
  if (secret.length > 512) throw new Error(`${label} is too long.`)
  return secret
}

function pairedClient(value: unknown): PairedClient | null {
  if (typeof value !== 'object' || value === null) return null
  const candidate = value as Record<string, unknown>
  const scopes = Array.isArray(candidate.scopes)
    ? candidate.scopes.filter(
        (scope): scope is ClientScope =>
          scope === 'inference' || scope === 'management' || scope === 'agent'
      )
    : []
  if (
    typeof candidate.id !== 'string' ||
    !candidate.id ||
    typeof candidate.name !== 'string' ||
    !candidate.name ||
    typeof candidate.created_at !== 'string' ||
    scopes.length !== (candidate.scopes as unknown[])?.length
  ) {
    return null
  }
  return {
    id: candidate.id,
    name: candidate.name,
    scopes,
    created_at: candidate.created_at,
    last_used_at: typeof candidate.last_used_at === 'string' ? candidate.last_used_at : null,
    revoked_at: typeof candidate.revoked_at === 'string' ? candidate.revoked_at : null
  }
}

type PairingRequestOptions = {
  fetch?: typeof fetch
  timeoutMs?: number
  expectedDaemonInstanceId?: string
  clientName?: string
  /** The certificate the invite says the host serves; accepted besides a trusted one. */
  certificateSha256?: string
}

/**
 * The fetch for one host: the platform's, or one that also accepts exactly the
 * host's own certificate when an invite named it.
 */
export function fetchFor(address: string, certificateSha256: string | undefined): typeof fetch {
  return certificateSha256 && isCertificateSha256(certificateSha256) && address.startsWith('https:')
    ? certificateFetch(certificateSha256)
    : fetch
}

/** Claim a one-time pairing without sending an owner bearer to the prospective host. */
async function requestPairing(
  baseUrl: string,
  pairingId: string,
  code: string,
  action: 'preview' | 'claim',
  options: PairingRequestOptions = {}
): Promise<Record<string, unknown> | null> {
  const address = normalizePairingDaemonBaseUrl(baseUrl)
  const id = cleanPairingSecret(pairingId, 'Pairing id')
  const pairingCode = cleanPairingSecret(code, 'Pairing code')
  const fetch_ = options.fetch ?? fetchFor(address, options.certificateSha256)
  const controller = new AbortController()
  const timeout = setTimeout(() => controller.abort(), options.timeoutMs ?? DEFAULT_HANDSHAKE_TIMEOUT_MS)
  try {
    let response: Response
    try {
      response = await fetch_(`${address}/api/v1/auth/pairings/${encodeURIComponent(id)}/${action}`, {
        method: 'POST',
        headers: { accept: 'application/json', 'content-type': 'application/json' },
        body: JSON.stringify({ code: pairingCode, expected_daemon_instance_id: options.expectedDaemonInstanceId,
          ...(action === 'claim' && options.clientName ? { client_name: options.clientName } : {}) }),
        redirect: 'manual',
        signal: controller.signal
      })
    } catch (cause) {
      if (controller.signal.aborted) throw new Error('The pairing request timed out.')
      const transportCode = (cause as { cause?: { code?: string } })?.cause?.code
      if (
        (transportCode && /CERT|TLS|SSL/.test(transportCode)) ||
        (cause instanceof Error && cause.message.startsWith(UNTRUSTED_CERTIFICATE))
      ) {
        throw new Error('Could not verify the host’s HTTPS certificate. Use an HTTPS address with a certificate this device trusts.')
      }
      throw new Error(
        `Could not reach the host for pairing: ${cause instanceof Error ? cause.message : String(cause)}`
      )
    }
    if (!response.ok) {
      if (response.status === 400) {
        throw new Error('This invite may have expired, been used or canceled, or have an incorrect code. Ask the host for a fresh invite.')
      }
      if (response.status === 404 && action === 'preview') {
        throw new Error('This host does not support reviewing pairing invitations. Update the host Brazier app and try again.')
      }
      if (response.status === 409) throw new Error('The host identity changed since review. Check the address and ask for a new invite.')
      if (response.status >= 500) throw new Error('The host could not process the pairing request. Check the host and try again.')
      throw new Error(`The pairing request failed with status ${response.status}.`)
    }
    return await boundedJson(response)
  } finally {
    clearTimeout(timeout)
  }
}

export async function claimPairingCredential(
  baseUrl: string,
  pairingId: string,
  code: string,
  options: PairingRequestOptions = {}
): Promise<{ client: PairedClient; apiKey: string }> {
  const value = await requestPairing(baseUrl, pairingId, code, 'claim', options)
  const client = pairedClient(value?.client)
  const apiKey = typeof value?.api_key === 'string' ? value.api_key.trim() : ''
  if (!client || !apiKey || apiKey.length > 4_096) {
    throw new Error('The host returned an invalid pairing response. The invite may have been used; ask the host to check its paired devices.')
  }
  return { client, apiKey }
}

export async function previewPairing(
  baseUrl: string,
  pairingId: string,
  code: string,
  options: PairingRequestOptions = {}
): Promise<PairingPreview> {
  const value = await requestPairing(baseUrl, pairingId, code, 'preview', options)
  const pairing = value?.pairing as PairingPreview['pairing'] | undefined
  const daemon = value?.daemon as PairingPreview['daemon'] | undefined
  if (pairing?.id !== pairingId.trim() || typeof pairing.client_name !== 'string' ||
      !Array.isArray(pairing.scopes) || !pairing.scopes.length ||
      !pairing.scopes.every((scope) => ['inference', 'management', 'agent'].includes(scope)) ||
      !Number.isSafeInteger(pairing.expires_at) ||
      typeof daemon?.instance_id !== 'string' || !daemon.instance_id ||
      typeof daemon.display_name !== 'string') {
    throw new Error('The host returned an invalid pairing preview.')
  }
  return {
    pairing,
    daemon,
    ...(hostUser(value?.user) ? { user: hostUser(value?.user) } : {}),
    warnings: hostWarnings(value?.warnings)
  }
}

const VIRTUAL_INTERFACE = /^(docker|br-|veth|virbr|vmnet|vboxnet|vEthernet|cni|flannel|podman|lxc|lxd|tailscale|utun|zt)/i

function isPrivateIpv4(address: string): boolean {
  const [a, b] = address.split('.').map(Number)
  return a === 10 || (a === 172 && b >= 16 && b <= 31) || (a === 192 && b === 168)
}

export function localNetworkAddress(
  interfaces: ReturnType<typeof networkInterfaces> = networkInterfaces()
): string | null {
  const candidates = Object.entries(interfaces)
    .flatMap(([name, entries]) => (entries ?? []).map((entry) => ({ name, ...entry })))
    .filter((entry) => entry.family === 'IPv4' && !entry.internal && !entry.address.startsWith('169.254.'))
  const physical = candidates.filter((entry) => !VIRTUAL_INTERFACE.test(entry.name))
  return [physical, candidates]
    .map((group) => group.find((entry) => isPrivateIpv4(entry.address)) ?? group[0])
    .find(Boolean)?.address ?? null
}

/**
 * This computer's Tailscale IPv4 address (100.64.0.0/10), if it has one. An
 * interface named for Tailscale (Linux, Windows) wins; macOS only calls its
 * tunnels `utunN`, so there the address range is the only evidence.
 */
export function tailscaleAddress(
  interfaces: ReturnType<typeof networkInterfaces> = networkInterfaces()
): string | null {
  for (const named of [/^tailscale/i, /^utun/i]) {
    for (const [name, entries] of Object.entries(interfaces)) {
      if (!named.test(name)) continue
      for (const entry of entries ?? []) {
        const [a, b] = entry.address.split('.').map(Number)
        if (entry.family === 'IPv4' && !entry.internal && a === 100 && b >= 64 && b <= 127) return entry.address
      }
    }
  }
  return null
}

export function localPairingOrigin(
  activeAddress: string,
  interfaces?: ReturnType<typeof networkInterfaces>,
  network: 'lan' | 'tailscale' = 'lan'
): string | null {
  const address = network === 'tailscale' ? tailscaleAddress(interfaces) : localNetworkAddress(interfaces)
  if (!address) return null
  const url = new URL(normalizeDaemonBaseUrl(activeAddress))
  const port = url.port || (url.protocol === 'http:' ? '80' : '')
  return normalizeShareableOrigin(`https://${address}${port ? `:${port}` : ''}`)
}

/**
 * A fetch for one advertised origin that accepts either a publicly trusted
 * certificate or exactly the pinned daemon certificate, and reports which.
 */
export function pinnedFetch(certificateSha256: string): { fetch: typeof fetch; pinned: () => boolean } {
  let pinned = false
  const pinnedFetch = (input: string | URL | Request, init?: RequestInit): Promise<Response> => {
    const url = new URL(input instanceof Request ? input.url : input)
    return new Promise<Response>((resolve, reject) => {
      const request = httpsRequest(url, {
        method: init?.method ?? 'GET',
        headers: Object.fromEntries(new Headers(init?.headers).entries()),
        rejectUnauthorized: false,
        agent: false,
        signal: init?.signal ?? undefined
      }, (response) => {
        const chunks: Buffer[] = []
        let length = 0
        response.on('data', (chunk: Buffer) => {
          length += chunk.byteLength
          if (length > MAX_HANDSHAKE_RESPONSE_BYTES) {
            request.destroy(new Error('The host response is too large.'))
            return
          }
          chunks.push(chunk)
        })
        response.on('end', () => {
          const headers = new Headers()
          for (const [name, value] of Object.entries(response.headers)) {
            if (typeof value === 'string') headers.set(name, value)
          }
          const status = response.statusCode ?? 502
          resolve(new Response([204, 205, 304].includes(status) ? null : Buffer.concat(chunks), { status, headers }))
        })
        response.on('error', reject)
      })
      request.on('socket', (socket) => {
        socket.once('secureConnect', () => {
          const tls = socket as TLSSocket
          const fingerprint = tls.getPeerCertificate().fingerprint256?.replace(/:/g, '').toLowerCase()
          if (fingerprint === certificateSha256) pinned = true
          else if (!tls.authorized) request.destroy(new Error(`${UNTRUSTED_CERTIFICATE}: ${String(tls.authorizationError)}`))
        })
      })
      request.on('error', reject)
      request.end(typeof init?.body === 'string' ? init.body : undefined)
    })
  }
  return { fetch: pinnedFetch as typeof fetch, pinned: () => pinned }
}

export async function verifyPairingOrigin(
  activeAddress: string,
  advertisedAddress: string,
  fetch_: typeof fetch = fetch,
  certificateSha256?: string,
  pinnedFetch_: typeof pinnedFetch = pinnedFetch
): Promise<{ previewReachable: boolean; certificateSha256?: string }> {
  const activeOrigin = normalizeDaemonBaseUrl(activeAddress)
  const origin = normalizeShareableOrigin(advertisedAddress)
  const advertised = certificateSha256 ? pinnedFetch_(certificateSha256) : undefined
  const controller = new AbortController()
  const timeout = setTimeout(() => controller.abort(), DEFAULT_HANDSHAKE_TIMEOUT_MS)
  const options = {
    redirect: 'error',
    credentials: 'omit',
    cache: 'no-store',
    signal: controller.signal
  } as const
  const previewError = 'The pairing preview route is not reachable. Check the host version and proxy configuration.'
  const fetchFor = (address: string): typeof fetch =>
    address === origin && advertised ? advertised.fetch : fetch_
  const healthBootId = async (address: string): Promise<string> => {
    const response = await fetchFor(address)(`${address}/health`, options).catch(() => {
      throw new Error(previewError)
    })
    if (!response.ok) throw new Error(previewError)
    const identity = await boundedJson(response)
    if (identity?.status !== 'healthy' || typeof identity.boot_id !== 'string' || !identity.boot_id) {
      throw new Error(previewError)
    }
    return identity.boot_id
  }
  const daemonIdentity = async (address: string): Promise<{
    kind: 'instance' | 'boot'
    id: string
    previewReachable: boolean
  }> => {
    const response = await fetchFor(address)(`${address}/api/v1/auth/pairings/00000000-0000-0000-0000-000000000000/preview`, {
      ...options,
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ code: '' })
    }).catch(() => {
      throw new Error(previewError)
    })
    if (response.status === 400 || response.status === 404 || response.status === 405) {
      return { kind: 'boot', id: await healthBootId(address), previewReachable: false }
    }
    if (!response.ok) throw new Error(previewError)
    const identity = await boundedJson(response)
    if (typeof identity?.instance_id === 'string' && identity.instance_id) {
      return { kind: 'instance', id: identity.instance_id, previewReachable: true }
    }
    if (typeof identity?.boot_id !== 'string' || !identity.boot_id) {
      throw new Error('The pairing preview did not return a Brazier host identity.')
    }
    return { kind: 'boot', id: identity.boot_id, previewReachable: true }
  }
  try {
    const [active, advertisedIdentity] = await Promise.all([
      daemonIdentity(activeOrigin),
      daemonIdentity(origin)
    ])
    const matches = active.kind === advertisedIdentity.kind
      ? active.id === advertisedIdentity.id
      : active.kind === 'instance' && !advertisedIdentity.previewReachable &&
        await healthBootId(activeOrigin) === advertisedIdentity.id
    if (!matches) {
      throw new Error('The reachable address points to a different host. Check the address and try again.')
    }
    return {
      previewReachable: advertisedIdentity.previewReachable,
      ...(advertised?.pinned() ? { certificateSha256 } : {})
    }
  } finally {
    clearTimeout(timeout)
    controller.abort()
  }
}

/** Perform the bounded, authenticated compatibility handshake. */
export async function fetchDaemonInfo(
  baseUrl: string,
  apiKey: string | null,
  options: { fetch?: typeof fetch; timeoutMs?: number } = {}
): Promise<DaemonInfo> {
  const address = normalizeDaemonBaseUrl(baseUrl)
  const fetch_ = options.fetch ?? fetch
  const controller = new AbortController()
  const timeout = setTimeout(() => controller.abort(), options.timeoutMs ?? DEFAULT_HANDSHAKE_TIMEOUT_MS)
  try {
    const headers = new Headers({ accept: 'application/json' })
    if (apiKey) headers.set('authorization', `Bearer ${apiKey}`)
    let response: Response
    try {
      response = await fetch_(`${address}/api/v1/daemon/info`, {
        method: 'GET',
        headers,
        redirect: 'manual',
        signal: controller.signal
      })
    } catch (cause) {
      if (controller.signal.aborted) {
        throw new Error('The host handshake timed out.')
      }
      throw new Error(
        `Could not reach the host: ${cause instanceof Error ? cause.message : String(cause)}`
      )
    }
    if (!response.ok) throw errorForStatus(response.status)
    const value = await boundedJson(response)
    const management =
      value && typeof value.management_api === 'object' && value.management_api !== null
        ? (value.management_api as Record<string, unknown>)
        : null
    if (value?.product !== 'brazier') {
      throw new Error('The selected server is not a Brazier host.')
    }
    if (management?.major !== MANAGEMENT_API_MAJOR) {
      throw new Error(
        `Incompatible host management API (expected major ${MANAGEMENT_API_MAJOR}, received ${String(management?.major ?? 'missing')}).`
      )
    }
    if (
      typeof value.version !== 'string' ||
      !value.version ||
      typeof management.minor !== 'number' ||
      !Number.isInteger(management.minor)
    ) {
      throw new Error('The host returned an invalid compatibility response.')
    }
    const { user: _user, ...info } = value
    const user = hostUser(value.user)
    return { ...info, ...(user ? { user } : {}) } as DaemonInfo
  } finally {
    clearTimeout(timeout)
  }
}

/** What every host that was never named calls itself; it tells nothing apart. */
const UNNAMED_HOST = 'Brazier daemon'

/** A host's own name as a profile name, or nothing when it has none worth showing. */
function followedHostName(displayName: unknown): string | undefined {
  if (typeof displayName !== 'string') return undefined
  const name = displayName.replace(/\p{Cc}/gu, '').trim().slice(0, 80)
  return name && name !== UNNAMED_HOST ? name : undefined
}

export function summarizeConnectionProfile(profile: ConnectionProfile): ConnectionProfileSummary {
  return {
    id: profile.id,
    name: profile.name,
    kind: profile.kind,
    baseUrl: profile.baseUrl,
    hostLabel: profile.kind === 'local' ? 'This computer' : new URL(profile.baseUrl).host,
    ...(profile.kind === 'remote' && profile.agentOnThisComputer
      ? { agentOnThisComputer: true as const }
      : {})
  }
}

export function viewConnectionProfile(profile: ConnectionProfile): ConnectionProfileView {
  const summary = summarizeConnectionProfile(profile)
  return profile.kind === 'local'
    ? {
        id: LOCAL_CONNECTION_PROFILE_ID,
        name: 'Local',
        kind: 'local',
        baseUrl: null,
        hostLabel: summary.hostLabel,
        hasApiKey: false
      }
    : {
        ...summary,
        kind: 'remote',
        baseUrl: profile.baseUrl,
        hasApiKey: profile.apiKey !== null
      }
}

/**
 * Owns connection resolution while keeping the local child process separate
 * from remote profiles. A remote selection can only perform an HTTP handshake;
 * it never invokes either local lifecycle dependency.
 */
export class ConnectionProfileManager {
  private activeConnection?: Promise<DaemonConnection>
  private localConnection?: Promise<LocalDaemonHandle>
  private resolvedLocalAddress?: string
  private resolvedLocalControlKey?: string
  private resolvedLocalApiKey?: string | null
  private localStarted = false
  private localComputerUse = false
  private stopped = false
  private shutdownPromise?: Promise<void>
  private switchGeneration = 0
  private draftCleanup?: Promise<void>

  constructor(
    readonly store: ConnectionProfileStore,
    private readonly dependencies: ConnectionProfileManagerDependencies
  ) {}

  list(): ConnectionProfileView[] {
    return this.store.list().map(viewConnectionProfile)
  }

  current(): ConnectionProfileSummary {
    return summarizeConnectionProfile(this.store.current())
  }

  async connection(): Promise<DaemonConnection> {
    this.assertRunning()
    if (!this.activeConnection) {
      const generation = this.switchGeneration
      const profile = this.store.current()
      const pending = this.resolve(profile).then(
        (ready) => {
          if (generation !== this.switchGeneration && this.activeConnection !== pending) {
            return this.connection()
          }
          if (this.activeConnection === pending && generation === this.switchGeneration) {
            return this.rememberDaemonIdentity(profile, ready)
          }
          return ready
        }
      ).catch((error: unknown) => {
          if (this.activeConnection === pending) this.activeConnection = undefined
          throw error
      })
      this.activeConnection = pending
    }
    return this.activeConnection
  }

  /**
   * Re-verify the active profile and respawn the owned Local daemon if its
   * cached connection exited or is no longer reachable.
   */
  async reconnect(): Promise<DaemonConnection> {
    if (this.draftCleanup) await this.draftCleanup
    this.assertRunning()
    const generation = this.switchGeneration
    const profile = this.store.current()
    let ready: DaemonConnection
    try {
      ready = await this.resolve(profile)
    } catch (error) {
      if (generation === this.switchGeneration && this.store.current().id === profile.id) {
        this.activeConnection = undefined
      }
      throw error
    }
    if (generation !== this.switchGeneration || this.store.current().id !== profile.id) {
      throw new Error('The selected connection changed. Try again.')
    }
    ready = this.rememberDaemonIdentity(profile, ready)
    this.activeConnection = Promise.resolve(ready)
    return ready
  }

  async verify(onVerified?: (ready: DaemonConnection) => void): Promise<ConnectionVerification> {
    try {
      const ready = await this.reconnect()
      onVerified?.(ready)
      return { status: 'healthy', address: ready.address, profile: ready.profile, daemon: ready.daemon }
    } catch (error) {
      return {
        status: error instanceof ConnectionVerificationError ? error.status : 'offline',
        message: error instanceof Error ? error.message : String(error)
      }
    }
  }

  async activateProfile(id: string): Promise<DaemonConnection> {
    return this.select(id)
  }

  async test(idOrProfile: string | RemoteConnectionProfileInput): Promise<DaemonConnection> {
    this.assertRunning()
    const profile = typeof idOrProfile === 'string'
      ? this.store.get(idOrProfile)
      : this.normalizeRemoteInput(idOrProfile)
    if (!profile) throw new Error('Connection profile does not exist.')
    return this.resolve(profile)
  }

  async upsert(input: RemoteConnectionProfileInput): Promise<RemoteConnectionProfile> {
    this.assertRunning()
    const candidate = this.normalizeRemoteInput(input)
    const isEditingActive = candidate.id === this.store.current().id
    const generation = isEditingActive ? ++this.switchGeneration : this.switchGeneration
    const ready = isEditingActive ? await this.resolve(candidate) : undefined
    if (isEditingActive && generation !== this.switchGeneration) {
      const existing = this.store.get(candidate.id)
      if (existing?.kind === 'remote') return existing
      throw new Error('The connection profile was deleted while it was being updated.')
    }
    const profile = this.store.upsert({
      ...candidate,
      daemonInstanceId: ready?.daemon.daemon?.instance_id ?? candidate.daemonInstanceId
    })
    if (
      ready &&
      generation === this.switchGeneration &&
      this.store.current().id === profile.id
    ) {
      await this.activateAfterDraftCleanup(ready)
    }
    return profile
  }

  async claimAndSave(input: PairingClaimInput): Promise<ClaimedConnection> {
    this.assertRunning()
    if (!this.store.canPersistRemoteCredentials()) {
      throw new Error('Unlock secure credential storage before claiming a one-time pairing code.')
    }
    const candidate = normalizeRemoteProfile(
      {
        ...(input.id ? { id: input.id } : {}),
        name: input.name,
        baseUrl: normalizePairingDaemonBaseUrl(input.baseUrl),
        apiKey: null
      },
      randomUUID
    )
    const issued = await claimPairingCredential(candidate.baseUrl, input.pairingId, input.code, {
      fetch: this.dependencies.fetch,
      timeoutMs: this.dependencies.handshakeTimeoutMs,
      expectedDaemonInstanceId: input.expectedDaemonInstanceId,
      clientName: hostDisplayName(hostname()) ?? 'Brazier desktop',
      certificateSha256: input.certificateSha256
    })
    // Persist before the authenticated handshake: the server returns this key
    // once, so a transient handshake failure must not discard the credential.
    // A name typed while pairing stays; one left blank, or left as the host's
    // own name from an earlier pairing, follows the host.
    const typed = input.name.trim()
    const previous = this.store.get(candidate.id)
    const followed = !typed ||
      (previous?.kind === 'remote' && previous.followsHostName === true && typed === previous.name)
    let profile: RemoteConnectionProfile
    try {
      profile = this.store.upsert({
        ...candidate,
        followsHostName: followed,
        apiKey: issued.apiKey,
        daemonInstanceId: input.expectedDaemonInstanceId,
        agentOnThisComputer: this.existingAgentPreference(candidate.id),
        // The certificate belongs to this pairing: a new invite replaces it.
        certificateSha256: input.certificateSha256
      })
    } catch {
      throw new Error('Invite claimed, but the credential was not saved. Check secure storage and available disk space. Ask the host to revoke the newly paired client and create a fresh invite.')
    }
    const isCurrent = profile.id === this.store.current().id
    const generation = isCurrent ? ++this.switchGeneration : this.switchGeneration
    if (isCurrent) this.activeConnection = undefined
    const daemon = (await this.resolve(profile)).daemon
    const hostName = followedHostName(daemon.daemon?.display_name)
    // The profile may have been deleted during the handshake; do not bring it back.
    if (hostName && (followed || typed === hostName) && this.store.get(profile.id)?.kind === 'remote') {
      profile = this.store.upsert({ ...profile, name: hostName, followsHostName: true })
    }
    const ready: DaemonConnection = {
      address: profile.baseUrl,
      api_key: issued.apiKey,
      profile: summarizeConnectionProfile(profile),
      daemon,
      ...(profile.certificateSha256 ? { certificate_sha256: profile.certificateSha256 } : {})
    }
    if (
      generation === this.switchGeneration &&
      profile.id === this.store.current().id
    ) {
      await this.activateAfterDraftCleanup(ready)
    }
    return { profile: ready.profile, daemon, client: issued.client }
  }

  async delete(id: string): Promise<boolean> {
    this.assertRunning()
    const wasActive = this.store.current().id === id
    const generation = wasActive ? ++this.switchGeneration : this.switchGeneration
    let localReplacement: DaemonConnection | undefined
    if (wasActive) {
      // Prove the Local replacement is usable before changing the durable
      // selection. This is the one deletion path that may start Local.
      localReplacement = await this.resolve(this.store.get(LOCAL_CONNECTION_PROFILE_ID)!)
    }
    const deleted = this.store.delete(id)
    if (
      deleted &&
      wasActive &&
      generation === this.switchGeneration &&
      this.store.current().id === LOCAL_CONNECTION_PROFILE_ID &&
      localReplacement
    ) {
      await this.activateAfterDraftCleanup(localReplacement)
    }
    return deleted
  }

  async select(id: string): Promise<DaemonConnection> {
    this.assertRunning()
    const profile = this.store.get(id)
    if (!profile) throw new Error('Connection profile does not exist.')
    const generation = ++this.switchGeneration
    // Validate before persisting. A typo or incompatible endpoint must not
    // strand the next launch on an unusable profile.
    const resolved = await this.resolve(profile)
    if (generation !== this.switchGeneration) {
      return this.connection()
    }
    const ready = this.rememberDaemonIdentity(profile, resolved)
    const switching = id !== this.store.current().id || !sameConnectionTarget(profile, this.store.current())
    this.store.select(id, profile)
    if (switching) return this.activateAfterDraftCleanup(ready)
    if (this.draftCleanup) return this.connection()
    this.activeConnection = Promise.resolve(ready)
    return ready
  }

  private async activateAfterDraftCleanup(ready: DaemonConnection): Promise<DaemonConnection> {
    // Persist first so a failed profile change keeps the old draft. Don't
    // publish the usable connection until cleanup on the old host finishes.
    const cleanup = this.dependencies.discardGenerationReferences?.()
    this.draftCleanup = cleanup
    const pending = Promise.resolve(cleanup).then(() => {
      if (this.draftCleanup === cleanup) this.draftCleanup = undefined
      return ready
    })
    this.activeConnection = pending
    await pending
    return this.activeConnection === pending ? ready : this.connection()
  }

  invalidate(): void {
    this.activeConnection = undefined
  }

  /** Where agent sessions and tools run for the selected profile. */
  agentExecution(): AgentExecutionState {
    const profile = this.store.current()
    if (profile.kind === 'local') return { mode: 'host', selectable: false }
    return { mode: profile.agentOnThisComputer ? 'local' : 'host', selectable: true }
  }

  setAgentExecution(mode: AgentExecutionMode): AgentExecutionState {
    this.assertRunning()
    const profile = this.store.current()
    if (profile.kind !== 'remote') return this.agentExecution()
    if (Boolean(profile.agentOnThisComputer) !== (mode === 'local')) {
      this.store.upsert({ ...profile, agentOnThisComputer: mode === 'local' })
      this.refreshActiveSummary()
    }
    return this.agentExecution()
  }

  /**
   * Rename a saved remote without contacting it. A name is local bookkeeping,
   * so an unreachable or revoked host can still be relabelled.
   */
  rename(id: string, name: string): RemoteConnectionProfile {
    this.assertRunning()
    const existing = this.store.get(id)
    if (existing?.kind !== 'remote') throw new Error('Only remote connections can be renamed.')
    const profile = this.store.upsert({ ...existing, name, followsHostName: false })
    if (this.store.current().id === id) this.refreshActiveSummary()
    return profile
  }

  /** Probe a saved profile without selecting it or changing what is stored. */
  async status(id: string): Promise<ConnectionProfileStatus> {
    this.assertRunning()
    const profile = this.store.get(id)
    if (!profile) throw new Error('Connection profile does not exist.')
    try {
      const ready =
        id === this.store.current().id ? await this.connection() : await this.resolve(profile)
      return { status: 'healthy', version: ready.daemon.version }
    } catch (error) {
      return {
        status: error instanceof ConnectionVerificationError ? error.status : 'offline',
        message: error instanceof Error ? error.message : String(error)
      }
    }
  }

  /** Keep the cached connection's summary in step with a metadata-only edit. */
  private refreshActiveSummary(): void {
    const cached = this.activeConnection
    if (!cached) return
    const next: Promise<DaemonConnection> = cached.then((ready) => {
      const current = this.store.current()
      return current.id === ready.profile.id
        ? { ...ready, profile: summarizeConnectionProfile(current) }
        : ready
    })
    next.catch(() => {
      if (this.activeConnection === next) this.activeConnection = undefined
    })
    this.activeConnection = next
  }

  /**
   * The daemon the agent bridge and the renderer's agent API talk to. With a
   * remote profile set to run agents here, that is this computer's daemon
   * (started on demand) and the remote serves only the model.
   */
  async agentConnection(): Promise<AgentWorkerConnection & { execution: AgentExecutionMode }> {
    let ready = await this.connection()
    let profile = this.store.current()
    const client = ready.daemon.client
    if (
      profile.kind === 'remote' &&
      ready.profile.id === profile.id &&
      !profile.agentOnThisComputer &&
      client &&
      !client.owner &&
      !client.scopes.includes('agent')
    ) {
      // The host refuses agent work from this device, so the only place an
      // agent can run is here, with the remote serving the model.
      this.store.upsert({ ...profile, agentOnThisComputer: true })
      this.refreshActiveSummary()
      ready = await this.connection()
      profile = this.store.current()
    }
    const certificate = ready.certificate_sha256 ? { certificateSha256: ready.certificate_sha256 } : {}
    if (profile.kind !== 'remote' || !profile.agentOnThisComputer || ready.profile.id !== profile.id) {
      return { address: ready.address, apiKey: ready.api_key, ...certificate, execution: 'host' }
    }
    const local = await this.resolve(this.store.get(LOCAL_CONNECTION_PROFILE_ID)!)
    return {
      address: local.address,
      apiKey: local.api_key,
      inference: { address: ready.address, apiKey: ready.api_key, ...certificate },
      execution: 'local'
    }
  }

  /**
   * This computer's daemon, for chat's `computer_use` tool. Its actions run on
   * the computer the person is at, whichever daemon serves the model.
   */
  async localComputerConnection(): Promise<{ address: string; apiKey: string | null }> {
    const local = await this.resolve(this.store.get(LOCAL_CONNECTION_PROFILE_ID)!)
    this.localComputerUse = true
    return { address: local.address, apiKey: local.api_key }
  }

  /** The local daemon chat's `computer_use` tool has used, if any. */
  usedLocalComputerConnection(): { address: string; apiKey: string | null } | null {
    if (!this.localComputerUse || !this.resolvedLocalAddress) return null
    return { address: this.resolvedLocalAddress, apiKey: this.resolvedLocalApiKey ?? null }
  }

  private localDaemonInUse(): boolean {
    return this.agentRunsLocally() || this.localComputerUse
  }

  private agentRunsLocally(): boolean {
    const profile = this.store.current()
    return profile.kind === 'remote' && profile.agentOnThisComputer === true
  }

  /**
   * Drop the cached Local daemon handle after the owned `brazierd` process
   * exits so the next connection attempt spawns a fresh child.
   */
  invalidateLocalConnection(): void {
    this.localStarted = false
    this.localConnection = undefined
    this.resolvedLocalAddress = undefined
    this.resolvedLocalControlKey = undefined
    this.resolvedLocalApiKey = undefined
    if (this.store.current().kind === 'local') {
      this.activeConnection = undefined
    }
  }

  shutdown(): Promise<void> {
    if (this.shutdownPromise) return this.shutdownPromise
    this.stopped = true
    const stopLocal = this.localStarted
    this.localStarted = false
    this.localConnection = undefined
    this.resolvedLocalAddress = undefined
    this.resolvedLocalControlKey = undefined
    this.resolvedLocalApiKey = undefined
    this.activeConnection = undefined
    // Promise.resolve calls a synchronous dependency before returning, which
    // preserves immediate ownership release while allowing normal app quit to
    // wait for the daemon's real exit.
    try {
      const cleanup = this.dependencies.discardGenerationReferences?.()
      const stop = () => stopLocal ? this.dependencies.stopLocal() : undefined
      this.shutdownPromise = cleanup ? cleanup.then(stop) : Promise.resolve(stop())
    } catch (error) {
      this.shutdownPromise = Promise.reject(error)
    }
    return this.shutdownPromise
  }

  /**
   * Whether the renderer may accept a certificate Chromium does not trust: only
   * the selected remote's own, as named by the invite that paired it.
   */
  trustsCertificate(hostname: string, certificateSha256: string): boolean {
    const profile = this.store.current()
    return profile.kind === 'remote' &&
      profile.certificateSha256 === certificateSha256 &&
      new URL(profile.baseUrl).hostname.replace(/^\[|\]$/g, '') === hostname.replace(/^\[|\]$/g, '')
  }

  /** Main-process network guard for renderer-direct fetch/WebSocket traffic. */
  allowsRendererNetworkUrl(value: string, rendererOrigin?: string): boolean {
    let url: URL
    try {
      url = new URL(value)
    } catch {
      return false
    }
    if (!['http:', 'https:', 'ws:', 'wss:'].includes(url.protocol)) return true
    if (rendererOrigin && isRendererDevelopmentOrigin(value, rendererOrigin)) return true
    const profile = this.store.current()
    if (profile.kind === 'local') {
      return Boolean(
        this.resolvedLocalAddress && sameEndpoint(url, new URL(this.resolvedLocalAddress))
      )
    }
    if (sameEndpoint(url, new URL(profile.baseUrl))) return true
    // This computer's daemon for agent mode or chat's computer use, while a
    // remote serves the model.
    return Boolean(
      (profile.agentOnThisComputer || this.localComputerUse) &&
        this.resolvedLocalAddress &&
        sameEndpoint(url, new URL(this.resolvedLocalAddress))
    )
  }

  /**
   * Return the active bearer only to the main-process request interceptor.
   * Renderer JavaScript receives connection metadata, never credentials.
   */
  async rendererApiKeyForUrl(value: string): Promise<string | null> {
    let url: URL
    try {
      url = new URL(value)
    } catch {
      return null
    }
    const ready = await this.connection()
    if (sameEndpoint(url, new URL(ready.address))) return ready.api_key
    if (
      this.localDaemonInUse() &&
      this.resolvedLocalAddress &&
      sameEndpoint(url, new URL(this.resolvedLocalAddress))
    ) {
      return this.resolvedLocalApiKey ?? null
    }
    return null
  }

  /** Return the independent local elevation credential only to the request interceptor. */
  async rendererLocalControlKeyForUrl(value: string): Promise<string | null> {
    let url: URL
    try {
      url = new URL(value)
    } catch {
      return null
    }
    await this.connection()
    if (!this.resolvedLocalAddress || !sameEndpoint(url, new URL(this.resolvedLocalAddress))) {
      return null
    }
    if (this.store.current().kind === 'remote' && !this.localDaemonInUse()) return null
    return this.resolvedLocalControlKey ?? null
  }

  private async resolve(profile: ConnectionProfile): Promise<DaemonConnection> {
    if (profile.kind === 'local') {
      if (this.dependencies.ensureLocalDaemon) {
        const ensured = await this.dependencies.ensureLocalDaemon()
        const normalized = normalizeDaemonBaseUrl(ensured.address)
        this.resolvedLocalAddress = normalized
        this.resolvedLocalApiKey = ensured.api_key
        return { ...ensured, address: normalized }
      }
      const hadCachedLocal = Boolean(this.localConnection)
      const handshakeLocal = async (): Promise<DaemonConnection> => {
        const raw = await this.resolveLocal()
        const address = normalizeDaemonBaseUrl(raw.address)
        const daemon = await fetchDaemonInfo(address, raw.api_key, {
          fetch: this.dependencies.fetch,
          timeoutMs: this.dependencies.handshakeTimeoutMs
        })
        if (raw.boot_id && daemon.boot_id !== raw.boot_id) {
          throw new Error('The shared Local daemon restarted. Rediscovering the current daemon is required.')
        }
        return {
          address,
          api_key: raw.api_key,
          profile: summarizeConnectionProfile(profile),
          daemon
        }
      }
      try {
        return await handshakeLocal()
      } catch (error) {
        const shouldStop = this.localStarted
        this.invalidateLocalConnection()
        if (shouldStop) {
          await Promise.resolve(this.dependencies.stopLocal()).catch(() => undefined)
        }
        if (!hadCachedLocal || this.stopped) throw error
        return handshakeLocal()
      }
    }

    const address = normalizeDaemonBaseUrl(profile.baseUrl)
    const daemon = await fetchDaemonInfo(address, profile.apiKey, {
      fetch: this.dependencies.fetch ?? fetchFor(address, profile.certificateSha256),
      timeoutMs: this.dependencies.handshakeTimeoutMs
    })
    if (profile.daemonInstanceId && daemon.daemon?.instance_id !== profile.daemonInstanceId) {
      throw new ConnectionVerificationError('identity-changed', 'The host identity changed. Check the host before pairing it again.')
    }
    return {
      address,
      api_key: profile.apiKey,
      profile: summarizeConnectionProfile(profile),
      daemon,
      ...(profile.certificateSha256 ? { certificate_sha256: profile.certificateSha256 } : {})
    }
  }

  /** An omitted credential preserves an existing secret; explicit null clears it. */
  private normalizeRemoteInput(input: RemoteConnectionProfileInput): RemoteConnectionProfile {
    const existing = input.id ? this.store.get(input.id) : undefined
    if (existing?.kind === 'remote' && existing.apiKey && input.apiKey === undefined &&
        normalizeDaemonBaseUrl(input.baseUrl) !== existing.baseUrl) {
      throw new Error('Enter a key for the new host address, remove the saved key, or pair again.')
    }
    return normalizeRemoteProfile(
      {
        ...input,
        apiKey: input.apiKey === undefined && existing?.kind === 'remote' ? existing.apiKey : input.apiKey,
        daemonInstanceId: existing?.kind === 'remote' && normalizeDaemonBaseUrl(input.baseUrl) === existing.baseUrl
          ? existing.daemonInstanceId
          : undefined,
        agentOnThisComputer: existing?.kind === 'remote' && existing.agentOnThisComputer === true,
        followsHostName: existing?.kind === 'remote' && existing.followsHostName === true &&
          input.name.trim() === existing.name,
        certificateSha256: existing?.kind === 'remote' && normalizeDaemonBaseUrl(input.baseUrl) === existing.baseUrl
          ? existing.certificateSha256
          : undefined
      },
      randomUUID
    )
  }

  private existingAgentPreference(id: string): boolean {
    const existing = this.store.get(id)
    return existing?.kind === 'remote' && existing.agentOnThisComputer === true
  }

  /**
   * Record what a reached host says about itself: its identity, and its name
   * unless this profile was given one here.
   */
  private rememberDaemonIdentity(profile: ConnectionProfile, ready: DaemonConnection): DaemonConnection {
    const stored = this.store.get(profile.id)
    const daemon = ready.daemon.daemon
    if (stored?.kind !== 'remote' || !daemon) return ready
    if (!sameConnectionTarget(stored, profile)) return ready
    // Profiles saved before hosts had names of their own all carry the old shared default.
    const follows = stored.followsHostName || stored.name === UNNAMED_HOST
    const name = follows ? followedHostName(daemon.display_name) ?? stored.name : stored.name
    const daemonInstanceId = stored.daemonInstanceId ?? (daemon.instance_id || undefined)
    if (name === stored.name && daemonInstanceId === stored.daemonInstanceId) return ready
    const saved = this.store.upsert({ ...stored, name, daemonInstanceId, followsHostName: follows })
    return ready.profile.id === saved.id ? { ...ready, profile: summarizeConnectionProfile(saved) } : ready
  }

  private async resolveLocal(): Promise<LocalDaemonHandle> {
    this.assertRunning()
    if (!this.localConnection) {
      this.localStarted = true
      this.localConnection = this.dependencies
        .startLocal()
        .then((connection) => {
          if (this.stopped) throw new Error('The connection manager is shutting down.')
          this.resolvedLocalAddress = normalizeDaemonBaseUrl(connection.address)
          this.resolvedLocalControlKey = connection.local_control_key ?? undefined
          this.resolvedLocalApiKey = connection.api_key
          return connection
        })
        .catch((error: unknown) => {
          this.localStarted = false
          this.localConnection = undefined
          this.resolvedLocalAddress = undefined
          this.resolvedLocalControlKey = undefined
          this.resolvedLocalApiKey = undefined
          throw error
        })
    }
    return this.localConnection
  }

  private assertRunning(): void {
    if (this.stopped) throw new Error('The connection manager is shutting down.')
  }
}

function sameEndpoint(candidate: URL, selected: URL): boolean {
  if (candidate.host !== selected.host) return false
  const candidateSecure = candidate.protocol === 'https:' || candidate.protocol === 'wss:'
  const selectedSecure = selected.protocol === 'https:' || selected.protocol === 'wss:'
  return candidateSecure === selectedSecure
}
