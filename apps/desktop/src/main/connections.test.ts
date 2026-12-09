import {
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  statSync,
  writeFileSync
} from 'node:fs'
import { hostname, tmpdir, type NetworkInterfaceInfo } from 'node:os'
import { join } from 'node:path'
import { afterEach, describe, expect, it, vi } from 'vitest'

import {
  ConnectionProfileManager,
  ConnectionProfileStore,
  claimPairingCredential,
  fetchDaemonInfo,
  hostWarnings,
  localNetworkAddress,
  tailscaleAddress,
  localPairingOrigin,
  normalizeDaemonBaseUrl,
  normalizePairingDaemonBaseUrl,
  verifyPairingOrigin,
  type RemoteConnectionProfile,
  type SharedConnectionProfiles
} from './connections'
import { GenerationReferences } from './generationReferences'
import { hostDisplayName } from './hostName'

it('shared remotes stay visible across stores while each app retains its own selection', () => {
  const profiles = new Map<string, RemoteConnectionProfile>()
  const shared: SharedConnectionProfiles = {
    list: () => [...profiles.values()],
    upsert: (profile) => { profiles.set(profile.id, profile); return profile },
    delete: (id) => { profiles.delete(id) }
  }
  const path = temporarySettingsPath()
  const first = new ConnectionProfileStore(path, () => 'shared-host', undefined, false, true, shared)
  const second = new ConnectionProfileStore(temporarySettingsPath(), undefined, undefined, false, true, shared)
  const saved = first.upsert({ name: 'Studio', baseUrl: 'https://100.64.0.2:7614', apiKey: 'shared-key', certificateSha256: 'a'.repeat(64) })
  expect(second.get(saved.id)).toEqual(saved)
  first.select(saved.id)
  expect(second.current().id).toBe('local')
  const reopened = new ConnectionProfileStore(path, undefined, undefined, false, true, shared)
  expect(reopened.current().id).toBe(saved.id)
  expect(readFileSync(path, 'utf8')).not.toContain('shared-key')
  second.upsert({ ...saved, name: 'Renamed in native', baseUrl: 'https://100.64.0.3:7614', apiKey: 'new-key' })
  expect(reopened.get(saved.id)?.name).toBe('Renamed in native')
  expect(reopened.current().name).toBe('Studio')
  expect(reopened.current()).toMatchObject({ baseUrl: saved.baseUrl, apiKey: saved.apiKey })
  expect(() => reopened.select(saved.id, saved)).toThrow('changed while it was being verified')
  reopened.select(saved.id)
  expect(reopened.current().name).toBe('Renamed in native')
  second.delete(saved.id)
  expect(reopened.get(saved.id)).toBeUndefined()
  reopened.select('local')
  expect(reopened.current().id).toBe('local')
})

const temporaryDirectories: string[] = []

function temporarySettingsPath(): string {
  const directory = mkdtempSync(join(tmpdir(), 'brazier-connections-'))
  temporaryDirectories.push(directory)
  return join(directory, 'connection-profiles.json')
}

function daemonInfo(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    product: 'brazier',
    version: '0.2.13-beta.64',
    management_api: { major: 1, minor: 0 },
    openai_api: { chat_completions: '/v1/chat/completions', responses: '/v1/responses' },
    ...overrides
  }
}

function okFetch(
  calls?: Array<{ url: string; authorization: string | null }>
): typeof fetch {
  return vi.fn(async (input: string | URL | Request, init?: RequestInit) => {
    const headers = new Headers(init?.headers)
    calls?.push({ url: String(input), authorization: headers.get('authorization') })
    return new Response(JSON.stringify(daemonInfo()), {
      status: 200,
      headers: { 'content-type': 'application/json' }
    })
  }) as typeof fetch
}

afterEach(() => {
  for (const directory of temporaryDirectories.splice(0)) {
    rmSync(directory, { recursive: true, force: true })
  }
})

describe('connection profile URLs', () => {
  it('probes the advertised origin with the pinned certificate and reports the pin', async () => {
    const active = 'http://127.0.0.1:7614'
    const advertised = 'https://192.168.1.23:7614'
    const pin = 'a'.repeat(64)
    const probe = vi.fn<typeof fetch>(async () => Response.json({ boot_id: 'daemon' }))
    const pinnedProbe = vi.fn<typeof fetch>(async () => Response.json({ boot_id: 'daemon' }))
    let pinned = false
    const pinnedFetch_ = vi.fn((sha256: string) => {
      expect(sha256).toBe(pin)
      return { fetch: pinnedProbe, pinned: () => pinned }
    })

    await expect(verifyPairingOrigin(active, advertised, probe, pin, pinnedFetch_))
      .resolves.toEqual({ previewReachable: true })
    pinned = true
    await expect(verifyPairingOrigin(active, advertised, probe, pin, pinnedFetch_))
      .resolves.toEqual({ previewReachable: true, certificateSha256: pin })
    expect(probe.mock.calls.every(([address]) => String(address).startsWith(active))).toBe(true)
    expect(pinnedProbe.mock.calls.every(([address]) => String(address).startsWith(advertised))).toBe(true)
  })

  it('checks the advertised origin against the active daemon without sending credentials', async () => {
    const active = 'http://127.0.0.1:7614'
    const advertised = 'https://brazier.example'
    const probePath = '/api/v1/auth/pairings/00000000-0000-0000-0000-000000000000/preview'
    let remoteBootId = 'another-daemon'
    const probe = vi.fn<typeof fetch>(async (address) => String(address).endsWith(probePath)
      ? Response.json({ boot_id: address === active + probePath ? 'active-daemon' : remoteBootId })
      : new Response(null, { status: 404 }))

    await expect(verifyPairingOrigin(active, advertised, probe)).rejects.toThrow('different host')
    remoteBootId = 'active-daemon'
    await expect(verifyPairingOrigin(active, advertised, probe)).resolves.toEqual({ previewReachable: true })
    expect(probe.mock.calls.map(([address]) => address)).toEqual([
      active + probePath, advertised + probePath, active + probePath, advertised + probePath
    ])
    for (const [, init] of probe.mock.calls) {
      expect(init).toMatchObject({ method: 'POST', redirect: 'error', credentials: 'omit', cache: 'no-store' })
      expect(init?.body).toBe('{"code":""}')
      expect(new Headers(init?.headers).has('authorization')).toBe(false)
    }
  })

  it.each([400, 404, 405])('verifies matching health identities when the probe returns %i', async (status) => {
    const active = 'http://127.0.0.1:7614'
    const advertised = 'https://brazier.example'
    let remoteBootId = 'active-daemon'
    const probe = vi.fn<typeof fetch>(async (address) => String(address).endsWith('/health')
      ? Response.json({ status: 'healthy', boot_id: address === active + '/health' ? 'active-daemon' : remoteBootId })
      : new Response(null, { status }))

    await expect(verifyPairingOrigin(active, advertised, probe)).resolves.toEqual({ previewReachable: false })
    const healthCalls = probe.mock.calls.filter(([url]) => String(url).endsWith('/health'))
    expect(healthCalls.map(([url]) => url)).toEqual([active + '/health', advertised + '/health'])
    for (const [, init] of healthCalls) {
      expect(init).toMatchObject({ redirect: 'error', credentials: 'omit', cache: 'no-store' })
      expect(new Headers(init?.headers).has('authorization')).toBe(false)
    }
    remoteBootId = 'another-daemon'
    await expect(verifyPairingOrigin(active, advertised, probe)).rejects.toThrow('different host')
  })

  it('verifies stable instance identities without requiring a public boot ID', async () => {
    const active = 'http://127.0.0.1:7614'
    const advertised = 'https://brazier.example'
    let remoteIdentity = { instance_id: 'daemon-a' } as { instance_id: string } | { boot_id: string }
    const probe = vi.fn<typeof fetch>(async (address) => Response.json(
      String(address).startsWith(active) ? { instance_id: 'daemon-a' } : remoteIdentity
    ))

    await expect(verifyPairingOrigin(active, advertised, probe)).resolves.toEqual({ previewReachable: true })
    remoteIdentity = { instance_id: 'daemon-b' }
    await expect(verifyPairingOrigin(active, advertised, probe)).rejects.toThrow('different host')
    remoteIdentity = { boot_id: 'daemon-a' }
    await expect(verifyPairingOrigin(active, advertised, probe)).rejects.toThrow('different host')
  })

  it.each([403, 500])('does not downgrade origin verification after probe status %i', async (status) => {
    const probe = vi.fn<typeof fetch>(async () => new Response(null, { status }))
    await expect(verifyPairingOrigin('http://127.0.0.1:7614', 'https://brazier.example', probe))
      .rejects.toThrow('pairing preview route is not reachable')
    expect(probe.mock.calls.every(([url]) => String(url).endsWith('/preview'))).toBe(true)
  })

  it('reports reachability at the advertised origin rather than the active address', async () => {
    const active = 'http://127.0.0.1:7614'
    const advertised = 'https://brazier.example'
    let blocked = active
    const probe = vi.fn<typeof fetch>(async (address) => {
      const url = new URL(String(address))
      if (url.pathname === '/health') return Response.json({ status: 'healthy', boot_id: 'same' })
      return url.origin === blocked ? new Response(null, { status: 404 }) : Response.json({ boot_id: 'same' })
    })

    await expect(verifyPairingOrigin(active, advertised, probe)).resolves.toEqual({ previewReachable: true })
    blocked = advertised
    await expect(verifyPairingOrigin(active, advertised, probe)).resolves.toEqual({ previewReachable: false })
  })

  it('names the blocked route when proxy health cannot verify the advertised origin', async () => {
    const active = 'http://127.0.0.1:7614'
    const advertised = 'https://brazier.example'
    const probe = vi.fn<typeof fetch>(async (address) => {
      const url = new URL(String(address))
      if (url.origin === active) return Response.json({ instance_id: 'same' })
      return url.pathname === '/health'
        ? Response.json({ status: 'healthy', database: 'ok' })
        : new Response(null, { status: 404 })
    })

    await expect(verifyPairingOrigin(active, advertised, probe)).rejects.toThrow(
      'The pairing preview route is not reachable. Check the host version and proxy configuration.'
    )
  })

  it('compares health boot IDs when only the advertised preview is blocked', async () => {
    const active = 'http://127.0.0.1:7614'
    const advertised = 'https://brazier.example'
    let advertisedBootId = 'active-boot'
    const probe = vi.fn<typeof fetch>(async (address, init) => {
      const url = new URL(String(address))
      if (url.pathname === '/health') {
        return Response.json({
          status: 'healthy',
          boot_id: url.origin === active ? 'active-boot' : advertisedBootId
        })
      }
      if (url.pathname.endsWith('/preview') && init?.method === 'POST' && url.origin === active) {
        return Response.json({ instance_id: 'active-instance' })
      }
      return new Response(null, { status: 404 })
    })

    await expect(verifyPairingOrigin(active, advertised, probe)).resolves.toEqual({ previewReachable: false })
    expect(probe.mock.calls.map(([url]) => String(url)).filter((url) => url.endsWith('/health')))
      .toEqual([advertised + '/health', active + '/health'])
    advertisedBootId = 'other-boot'
    await expect(verifyPairingOrigin(active, advertised, probe)).rejects.toThrow('different host')
  })

  it('normalizes an HTTP(S) origin and rejects ambiguous or credential-bearing URLs', () => {
    expect(normalizeDaemonBaseUrl(' HTTPS://Example.COM:443/ ')).toBe('https://example.com')
    expect(normalizeDaemonBaseUrl('http://[::1]:7614')).toBe('http://[::1]:7614')
    expect(() => normalizeDaemonBaseUrl('ws://example.com')).toThrow('http:// or https://')
    expect(() => normalizeDaemonBaseUrl('https://key@example.com')).toThrow('API key field')
    expect(() => normalizeDaemonBaseUrl('https://example.com/brazier')).toThrow('without a path')
    expect(() => normalizeDaemonBaseUrl('https://example.com?daemon=1')).toThrow('without a path')
  })

  it('requires HTTPS for public pairing hosts but permits explicit private-network HTTP', () => {
    expect(normalizePairingDaemonBaseUrl('https://gpu.example')).toBe('https://gpu.example')
    expect(normalizePairingDaemonBaseUrl('http://192.168.1.12:7614')).toBe(
      'http://192.168.1.12:7614'
    )
    expect(normalizePairingDaemonBaseUrl('http://100.100.12.34:7614')).toBe(
      'http://100.100.12.34:7614'
    )
    expect(() => normalizePairingDaemonBaseUrl('http://labbox.local:7614')).toThrow(
      'requires HTTPS'
    )
    expect(() => normalizePairingDaemonBaseUrl('http://gpu.example:7614')).toThrow(
      'requires HTTPS'
    )
  })
})

describe('one-time remote pairing', () => {
  const client = {
    id: 'client-1',
    name: 'Desktop',
    scopes: ['inference', 'management', 'agent'],
    created_at: '2026-08-10T00:00:00Z',
    last_used_at: null,
    revoked_at: null
  }

  it('claims without an owner bearer and validates the one-time response', async () => {
    const fetch_ = vi.fn(async (input: string | URL | Request, init?: RequestInit) => {
      expect(String(input)).toBe(
        'https://gpu.example/api/v1/auth/pairings/pairing-1/claim'
      )
      const headers = new Headers(init?.headers)
      expect(headers.get('authorization')).toBeNull()
      expect(JSON.parse(String(init?.body))).toEqual({ code: 'SECRET-CODE' })
      expect(init?.redirect).toBe('manual')
      return new Response(JSON.stringify({ client, api_key: 'issued-client-key' }))
    }) as typeof fetch

    await expect(
      claimPairingCredential('https://gpu.example', 'pairing-1', 'SECRET-CODE', { fetch: fetch_ })
    ).resolves.toEqual({ client, apiKey: 'issued-client-key' })
  })

  it('keeps the invite certificate with the paired profile and trusts only it', async () => {
    const pin = 'c'.repeat(64)
    const fetch_ = vi.fn(async (input: string | URL | Request, init?: RequestInit) => {
      if (String(input).endsWith('/claim')) {
        expect(JSON.parse(String(init?.body)).client_name).toBe(hostDisplayName(hostname()) ?? 'Brazier desktop')
      }
      return new Response(JSON.stringify(
        String(input).endsWith('/claim') ? { client, api_key: 'issued-client-key' } : daemonInfo()
      ))
    }) as typeof fetch
    const path = temporarySettingsPath()
    const store = new ConnectionProfileStore(path)
    const manager = new ConnectionProfileManager(store, {
      startLocal: vi.fn(),
      stopLocal: vi.fn(),
      fetch: fetch_
    })
    const { profile: { id } } = await manager.claimAndSave({
      name: 'Studio',
      baseUrl: 'https://192.168.1.20:7614',
      pairingId: 'pairing-1',
      code: 'SECRET-CODE',
      certificateSha256: pin
    })
    expect(new ConnectionProfileStore(path).get(id)).toMatchObject({ certificateSha256: pin })

    expect(manager.trustsCertificate('192.168.1.20', pin)).toBe(false)
    await manager.select(id)
    expect(manager.trustsCertificate('192.168.1.20', pin)).toBe(true)
    expect(manager.trustsCertificate('192.168.1.21', pin)).toBe(false)
    expect(manager.trustsCertificate('192.168.1.20', 'd'.repeat(64))).toBe(false)
    expect(await manager.agentConnection()).toMatchObject({ certificateSha256: pin })

    // The certificate belongs to the address it was issued for.
    await manager.upsert({ id, name: 'Studio', baseUrl: 'https://192.168.1.99:7614', apiKey: 'k' })
    expect(store.get(id)).not.toHaveProperty('certificateSha256')
    expect(manager.trustsCertificate('192.168.1.99', pin)).toBe(false)
  })

  it('a paired profile follows the host\'s name unless one was typed while pairing', async () => {
    let hostName = 'Brazier daemon'
    const fetch_ = vi.fn(async (input: string | URL | Request) =>
      new Response(JSON.stringify(String(input).endsWith('/claim')
        ? { client, api_key: 'issued-client-key' }
        : { ...daemonInfo(), daemon: { instance_id: 'i', display_name: hostName, platform: 'macos', architecture: 'aarch64' } }
      ))) as typeof fetch
    const store = new ConnectionProfileStore(temporarySettingsPath())
    const manager = new ConnectionProfileManager(store, { startLocal: vi.fn(), stopLocal: vi.fn(), fetch: fetch_ })
    const pairing = { baseUrl: 'https://192.168.1.20:7614', pairingId: 'pairing-1', code: 'SECRET-CODE' }

    // A host with no name of its own, paired with the name left blank.
    const { profile: { id } } = await manager.claimAndSave({ ...pairing, name: '' })
    await manager.select(id)
    hostName = 'Studio'
    expect((await manager.reconnect()).profile.name).toBe('Studio')

    // Pairing again with the prefilled name untouched, after the host was renamed.
    hostName = 'Studio 2'
    expect((await manager.claimAndSave({ ...pairing, id, name: 'Studio' })).profile.name).toBe('Studio 2')

    expect((await manager.claimAndSave({ ...pairing, id, name: 'Mine' })).profile.name).toBe('Mine')
    hostName = 'Studio 3'
    expect((await manager.reconnect()).profile.name).toBe('Mine')
  })

  it('pairing the current profile again as someone else replaces the certificate and the user', async () => {
    const first = 'c'.repeat(64)
    const second = 'd'.repeat(64)
    let user = { id: 'admin', name: 'Owner', role: 'admin', agent_allowed: true }
    const fetch_ = vi.fn(async (input: string | URL | Request) =>
      new Response(JSON.stringify(
        String(input).endsWith('/claim') ? { client, api_key: 'issued-client-key' } : { ...daemonInfo(), user }
      ))) as typeof fetch
    const manager = new ConnectionProfileManager(new ConnectionProfileStore(temporarySettingsPath()), {
      startLocal: vi.fn(),
      stopLocal: vi.fn(),
      fetch: fetch_
    })
    const pairing = { name: 'Studio', baseUrl: 'https://192.168.1.20:7614', pairingId: 'pairing-1', code: 'SECRET-CODE' }
    const { profile: { id } } = await manager.claimAndSave({ ...pairing, certificateSha256: first })
    await manager.select(id)

    user = { id: 'u1', name: 'Maya', role: 'member', agent_allowed: false }
    const again = await manager.claimAndSave({ ...pairing, id, certificateSha256: second })
    expect(again.daemon.user).toMatchObject({ id: 'u1', name: 'Maya' })
    expect((await manager.connection()).daemon.user).toMatchObject({ id: 'u1' })
    expect(manager.trustsCertificate('192.168.1.20', first)).toBe(false)
    expect(manager.trustsCertificate('192.168.1.20', second)).toBe(true)
    // The connection in use carries the new certificate without a reconnect.
    expect(await manager.agentConnection()).toMatchObject({ certificateSha256: second })
  })

  it('persists the issued key before handshaking and never returns it to the renderer result', async () => {
    const calls: Array<{ url: string; authorization: string | null }> = []
    const fetch_ = vi.fn(async (input: string | URL | Request, init?: RequestInit) => {
      const url = String(input)
      const authorization = new Headers(init?.headers).get('authorization')
      calls.push({ url, authorization })
      if (url.endsWith('/claim')) {
        return new Response(JSON.stringify({ client, api_key: 'issued-client-key' }))
      }
      return new Response(JSON.stringify(daemonInfo()))
    }) as typeof fetch
    const store = new ConnectionProfileStore(temporarySettingsPath(), () => 'paired-profile')
    const manager = new ConnectionProfileManager(store, {
      startLocal: vi.fn(),
      stopLocal: vi.fn(),
      fetch: fetch_
    })

    const result = await manager.claimAndSave({
      name: 'Lab GPU',
      baseUrl: 'https://gpu.example',
      pairingId: 'pairing-1',
      code: 'SECRET-CODE'
    })

    expect(calls).toEqual([
      {
        url: 'https://gpu.example/api/v1/auth/pairings/pairing-1/claim',
        authorization: null
      },
      {
        url: 'https://gpu.example/api/v1/daemon/info',
        authorization: 'Bearer issued-client-key'
      }
    ])
    const stored = store.list().find((profile) => profile.kind === 'remote')
    expect(stored).toMatchObject({ apiKey: 'issued-client-key' })
    expect(result).toMatchObject({
      profile: { id: stored?.id, name: 'Lab GPU' },
      daemon: { product: 'brazier' },
      client: { id: 'client-1' }
    })
    expect(JSON.stringify(result)).not.toContain('issued-client-key')
    expect(JSON.stringify(result)).not.toContain('SECRET-CODE')
  })

  it('retains a consumed credential when the compatibility handshake fails', async () => {
    const fetch_ = vi.fn(async (input: string | URL | Request) => {
      if (String(input).endsWith('/claim')) {
        return new Response(JSON.stringify({ client, api_key: 'do-not-lose-me' }))
      }
      return new Response(JSON.stringify(daemonInfo({ management_api: { major: 99, minor: 0 } })))
    }) as typeof fetch
    const store = new ConnectionProfileStore(temporarySettingsPath(), () => 'paired-profile')
    const manager = new ConnectionProfileManager(store, {
      startLocal: vi.fn(),
      stopLocal: vi.fn(),
      fetch: fetch_
    })

    await expect(
      manager.claimAndSave({
        name: 'Lab GPU',
        baseUrl: 'https://gpu.example',
        pairingId: 'pairing-1',
        code: 'SECRET-CODE'
      })
    ).rejects.toThrow('Incompatible host management API')
    expect(store.list().find((profile) => profile.kind === 'remote')).toMatchObject({
      apiKey: 'do-not-lose-me'
    })
  })

  it('reports an issued but unsaved invite without publishing or probing the profile', async () => {
    const store = new ConnectionProfileStore(temporarySettingsPath(), undefined, {
      encrypt: () => { throw new Error('keychain locked') },
      decrypt: vi.fn()
    })
    const fetch_ = vi.fn(async () => new Response(JSON.stringify({ client, api_key: 'issued-client-key' })))
    const manager = new ConnectionProfileManager(store, {
      startLocal: vi.fn(), stopLocal: vi.fn(), fetch: fetch_
    })
    await expect(manager.claimAndSave({
      name: 'Lab', baseUrl: 'https://lab.example', pairingId: 'pair-1', code: 'ONE-TIME'
    })).rejects.toThrow('Invite claimed, but the credential was not saved')
    expect(store.list().map((profile) => profile.id)).toEqual(['local'])
    expect(fetch_).toHaveBeenCalledOnce()
  })

  it('does not consume a one-time code when secure persistence is unavailable', async () => {
    const fetch_ = vi.fn() as unknown as typeof fetch
    const store = ConnectionProfileStore.localOnly(temporarySettingsPath())
    const manager = new ConnectionProfileManager(store, {
      startLocal: vi.fn(),
      stopLocal: vi.fn(),
      fetch: fetch_
    })

    await expect(
      manager.claimAndSave({
        name: 'Lab GPU',
        baseUrl: 'https://gpu.example',
        pairingId: 'pairing-1',
        code: 'SECRET-CODE'
      })
    ).rejects.toThrow('Unlock secure credential storage')
    expect(fetch_).not.toHaveBeenCalled()
  })
})

describe('connection profile persistence', () => {
  const credentialCodec = {
    encrypt: (plaintext: string): string => Buffer.from(`protected:${plaintext}`).toString('base64'),
    decrypt: (ciphertext: string): string => {
      const decoded = Buffer.from(ciphertext, 'base64').toString()
      if (!decoded.startsWith('protected:')) throw new Error('invalid ciphertext')
      return decoded.slice('protected:'.length)
    }
  }

  it('always reserves Local and repairs malformed or duplicate stored profiles', () => {
    const path = temporarySettingsPath()
    writeFileSync(
      path,
      JSON.stringify({
        version: 999,
        activeId: 'missing',
        profiles: [
          { id: 'gpu', name: ' GPU ', kind: 'remote', baseUrl: 'https://gpu.example/', apiKey: ' key ' },
          { id: 'gpu', name: 'Duplicate', kind: 'remote', baseUrl: 'https://other.example' },
          { id: 'local', name: 'Fake Local', kind: 'remote', baseUrl: 'https://fake.example' },
          { id: 'bad', name: '', kind: 'remote', baseUrl: 'file:///tmp/socket' }
        ]
      })
    )

    const store = new ConnectionProfileStore(path)
    expect(store.current()).toMatchObject({ id: 'local', kind: 'local', name: 'Local' })
    expect(store.list()).toEqual([
      { id: 'local', name: 'Local', kind: 'local', baseUrl: null, apiKey: null },
      { id: 'gpu', name: 'GPU', kind: 'remote', baseUrl: 'https://gpu.example', apiKey: 'key' }
    ])
  })

  it('atomically persists owner-only remote profiles and the active id', () => {
    const path = temporarySettingsPath()
    const store = new ConnectionProfileStore(path, () => 'generated-id')
    const profile = store.upsert({
      name: 'Lab GPU',
      baseUrl: 'http://192.168.1.50:7614/',
      apiKey: 'secret'
    })
    store.select(profile.id)

    if (process.platform !== 'win32') {
      expect(statSync(path).mode & 0o777).toBe(0o600)
    }
    expect(readdirSync(join(path, '..')).filter((name) => name.endsWith('.tmp'))).toEqual([])
    expect(JSON.parse(readFileSync(path, 'utf8'))).toMatchObject({
      version: 1,
      activeId: 'generated-id',
      profiles: [
        {
          id: 'generated-id',
          name: 'Lab GPU',
          kind: 'remote',
          baseUrl: 'http://192.168.1.50:7614',
          apiKey: 'secret'
        }
      ]
    })
    expect(new ConnectionProfileStore(path).current()).toMatchObject({
      id: 'generated-id',
      kind: 'remote'
    })
  })

  it('does not permit deleting or replacing the reserved Local profile', () => {
    const store = new ConnectionProfileStore(temporarySettingsPath())
    expect(() => store.delete('local')).toThrow('cannot be deleted')
    expect(() =>
      store.upsert({ id: 'local', name: 'Remote Local', baseUrl: 'https://example.com' })
    ).toThrow('invalid or reserved')
  })

  it('migrates plaintext credentials to injected platform encryption', () => {
    const path = temporarySettingsPath()
    writeFileSync(
      path,
      JSON.stringify({
        version: 1,
        activeId: 'gpu',
        profiles: [
          {
            id: 'gpu',
            name: 'GPU',
            kind: 'remote',
            baseUrl: 'https://gpu.example',
            apiKey: 'legacy-plaintext-key'
          }
        ]
      })
    )

    const store = new ConnectionProfileStore(path, () => 'unused', credentialCodec)
    expect(store.current()).toMatchObject({ id: 'gpu', apiKey: 'legacy-plaintext-key' })
    const persisted = readFileSync(path, 'utf8')
    expect(persisted).not.toContain('legacy-plaintext-key')
    expect(JSON.parse(persisted).profiles[0]).toHaveProperty('encryptedApiKey')
    expect(new ConnectionProfileStore(path, () => 'unused', credentialCodec).current()).toMatchObject({
      id: 'gpu',
      apiKey: 'legacy-plaintext-key'
    })
  })

  it('fails closed when an encrypted credential cannot be decrypted', () => {
    const path = temporarySettingsPath()
    writeFileSync(
      path,
      JSON.stringify({
        version: 1,
        activeId: 'gpu',
        profiles: [
          {
            id: 'gpu',
            name: 'GPU',
            kind: 'remote',
            baseUrl: 'https://gpu.example',
            encryptedApiKey: 'not-valid-for-this-keychain'
          }
        ]
      })
    )
    expect(
      () => new ConnectionProfileStore(path, () => 'unused', credentialCodec)
    ).toThrow('could not be decrypted')
  })

  it('can open Local recovery mode without reading or overwriting a corrupt primary store', () => {
    const primary = temporarySettingsPath()
    const recovery = join(primary, '..', 'connection-profiles-recovery.json')
    writeFileSync(primary, '{broken credentials')

    const store = ConnectionProfileStore.localOnly(recovery, () => 'unused', credentialCodec)

    expect(store.current()).toMatchObject({ id: 'local', kind: 'local' })
    expect(readFileSync(primary, 'utf8')).toBe('{broken credentials')
    expect(store.canPersistRemoteCredentials()).toBe(false)
    expect(() =>
      store.upsert({ name: 'Remote', baseUrl: 'https://remote.example', apiKey: 'key' })
    ).toThrow('secure storage')
  })
})

describe('daemon compatibility handshake', () => {
  it('sends the bearer token to the bounded management-info endpoint', async () => {
    const calls: Array<{ url: string; authorization: string | null }> = []
    const result = await fetchDaemonInfo('https://gpu.example/', 'test-key', {
      fetch: okFetch(calls),
      timeoutMs: 100
    })

    expect(result.product).toBe('brazier')
    expect(calls).toEqual([
      {
        url: 'https://gpu.example/api/v1/daemon/info',
        authorization: 'Bearer test-key'
      }
    ])
  })

  it('reads who this device is on the host and drops a malformed user', async () => {
    const info = { product: 'brazier', version: '1.0.0', management_api: { major: 1, minor: 1 } }
    const respond = (user: unknown): typeof fetch =>
      (async () => Response.json({ ...info, user })) as typeof fetch
    const member = await fetchDaemonInfo('https://gpu.example', 'k', {
      fetch: respond({ id: 'u1', name: ' Maya ', role: 'member', agent_allowed: false, extra: 1 })
    })
    expect(member.user).toEqual({
      id: 'u1',
      name: 'Maya',
      role: 'member',
      agent_allowed: false
    })
    const older = await fetchDaemonInfo('https://gpu.example', 'k', { fetch: respond(undefined) })
    expect(older.user).toBeUndefined()
    const malformed = await fetchDaemonInfo('https://gpu.example', 'k', { fetch: respond({ name: 7 }) })
    expect(malformed.user).toBeUndefined()
    expect(hostWarnings([{ code: 'agent_host_access', message: ' careful ' }, { code: 'x' }, null])).toEqual([
      { code: 'agent_host_access', message: 'careful' }
    ])
  })

  it('does not follow a redirect with a bearer or one-time pairing code', async () => {
    const redirected = vi.fn(async (_input: string | URL | Request, init?: RequestInit) => {
      expect(init?.redirect).toBe('manual')
      return new Response(null, { status: 307, headers: { location: 'http://attacker.example' } })
    }) as typeof fetch

    await expect(
      fetchDaemonInfo('https://gpu.example', 'secret', { fetch: redirected })
    ).rejects.toThrow('status 307')
    await expect(
      claimPairingCredential('https://gpu.example', 'pairing-1', 'SECRET-CODE', {
        fetch: redirected
      })
    ).rejects.toThrow('status 307')
  })

  it('rejects authentication failures, the wrong product, and an incompatible API major', async () => {
    const unauthorized = vi.fn(async () => new Response('{}', { status: 401 })) as typeof fetch
    const wrongProduct = vi.fn(async () =>
      new Response(JSON.stringify(daemonInfo({ product: 'something-else' })))) as typeof fetch
    const wrongApi = vi.fn(async () =>
      new Response(JSON.stringify(daemonInfo({ management_api: { major: 2, minor: 0 } })))) as typeof fetch

    await expect(fetchDaemonInfo('https://gpu.example', 'bad', { fetch: unauthorized })).rejects.toThrow(
      'rejected this API key'
    )
    await expect(fetchDaemonInfo('https://gpu.example', null, { fetch: wrongProduct })).rejects.toThrow(
      'not a Brazier host'
    )
    await expect(fetchDaemonInfo('https://gpu.example', null, { fetch: wrongApi })).rejects.toThrow(
      'Incompatible host management API'
    )
  })

  it('aborts a handshake that exceeds its deadline', async () => {
    const neverFetch = vi.fn((_input: string | URL | Request, init?: RequestInit) =>
      new Promise<Response>((_resolve, reject) => {
        init?.signal?.addEventListener('abort', () => reject(new Error('aborted')), { once: true })
      })) as typeof fetch

    await expect(
      fetchDaemonInfo('https://gpu.example', null, { fetch: neverFetch, timeoutMs: 5 })
    ).rejects.toThrow('handshake timed out')
  })
})

describe('connection profile lifecycle and switching', () => {
  it('revalidates a cached profile and distinguishes auth, scope, transport, and daemon replacement', async () => {
    const path = temporarySettingsPath()
    const store = new ConnectionProfileStore(path)
    const remote = store.upsert({ name: 'Lab', baseUrl: 'https://lab.example', apiKey: 'client' })
    store.select(remote.id)
    const fetch_ = vi.fn()
      .mockImplementationOnce(async () => new Response(JSON.stringify(daemonInfo({ daemon: { instance_id: 'one' } }))))
      .mockImplementationOnce(async () => new Response(null, { status: 401 }))
      .mockImplementationOnce(async () => new Response(null, { status: 403 }))
      .mockRejectedValueOnce(new TypeError('network down'))
      .mockImplementationOnce(async () => new Response(JSON.stringify(daemonInfo({ daemon: { instance_id: 'two' } }))))
    const manager = new ConnectionProfileManager(store, { startLocal: vi.fn(), stopLocal: vi.fn(), fetch: fetch_ })
    await manager.connection()
    expect(new ConnectionProfileStore(path).get(remote.id)).toMatchObject({ daemonInstanceId: 'one' })
    for (const status of ['unauthorized', 'forbidden', 'offline', 'identity-changed']) {
      await expect(manager.verify()).resolves.toMatchObject({ status })
    }
    expect(fetch_).toHaveBeenCalledTimes(5)
    expect(fetch_.mock.calls.every(([url]) => url.endsWith('/api/v1/daemon/info'))).toBe(true)
  })

  it('keeps stored credentials out of profile views and preserves an omitted key on edit', async () => {
    const calls: Array<{ url: string; authorization: string | null }> = []
    const store = new ConnectionProfileStore(temporarySettingsPath())
    const remote = store.upsert({
      name: 'Lab',
      baseUrl: 'https://lab.example',
      apiKey: 'renderer-must-not-see-this'
    })
    const manager = new ConnectionProfileManager(store, {
      startLocal: vi.fn(),
      stopLocal: vi.fn(),
      fetch: okFetch(calls)
    })

    const view = manager.list().find((profile) => profile.id === remote.id)
    expect(view).toMatchObject({ kind: 'remote', hasApiKey: true })
    expect(view).not.toHaveProperty('apiKey')

    const moved = { id: remote.id, name: 'Lab', baseUrl: 'https://new.example' }
    await expect(manager.test(moved)).rejects.toThrow('new host address')
    await expect(manager.upsert(moved)).rejects.toThrow('new host address')
    expect(calls).toHaveLength(0)

    await manager.test({ id: remote.id, name: 'Lab', baseUrl: 'https://lab.example' })
    expect(calls.at(-1)?.authorization).toBe('Bearer renderer-must-not-see-this')

    await manager.upsert({ id: remote.id, name: 'Renamed', baseUrl: 'https://lab.example' })
    expect(store.get(remote.id)).toMatchObject({
      name: 'Renamed',
      apiKey: 'renderer-must-not-see-this'
    })
  })

  it('tests an unsaved remote candidate without changing the durable profile list', async () => {
    const calls: Array<{ url: string; authorization: string | null }> = []
    const store = new ConnectionProfileStore(temporarySettingsPath())
    const manager = new ConnectionProfileManager(store, {
      startLocal: vi.fn(),
      stopLocal: vi.fn(),
      fetch: okFetch(calls)
    })

    const ready = await manager.test({
      name: '',
      baseUrl: 'https://candidate.example/',
      apiKey: 'candidate-key'
    })
    expect(ready.profile).toMatchObject({ name: 'candidate.example', kind: 'remote' })
    expect(calls[0]).toEqual({
      url: 'https://candidate.example/api/v1/daemon/info',
      authorization: 'Bearer candidate-key'
    })
    expect(store.list()).toHaveLength(1)
    expect(store.current().id).toBe('local')
  })

  it('never starts or stops Local while a remote-only profile is selected', async () => {
    const store = new ConnectionProfileStore(temporarySettingsPath())
    const remote = store.upsert({ name: 'Lab', baseUrl: 'https://lab.example', apiKey: 'key' })
    store.select(remote.id)
    const startLocal = vi.fn(async () => ({ address: 'http://127.0.0.1:7614', api_key: null }))
    const stopLocal = vi.fn()
    const manager = new ConnectionProfileManager(store, {
      startLocal,
      stopLocal,
      fetch: okFetch()
    })

    const ready = await manager.connection()
    expect(ready.profile).toMatchObject({ id: remote.id, kind: 'remote', hostLabel: 'lab.example' })
    expect(startLocal).not.toHaveBeenCalled()
    await manager.shutdown()
    expect(stopLocal).not.toHaveBeenCalled()
  })

  it('starts Local lazily, retains ownership across switches, and stops only its owned child', async () => {
    const store = new ConnectionProfileStore(temporarySettingsPath())
    const remote = store.upsert({ name: 'Lab', baseUrl: 'https://lab.example' })
    store.select(remote.id)
    const startLocal = vi.fn(async () => ({ address: 'http://127.0.0.1:7614', api_key: 'local-key' }))
    const stopLocal = vi.fn()
    const manager = new ConnectionProfileManager(store, {
      startLocal,
      stopLocal,
      fetch: okFetch()
    })

    expect(startLocal).not.toHaveBeenCalled()
    await manager.select('local')
    expect(startLocal).toHaveBeenCalledTimes(1)
    await manager.select(remote.id)
    expect(startLocal).toHaveBeenCalledTimes(1)
    expect(stopLocal).not.toHaveBeenCalled()
    await manager.shutdown()
    expect(stopLocal).toHaveBeenCalledTimes(1)
  })

  it('does not finish shutdown until the owned Local daemon has exited', async () => {
    const store = new ConnectionProfileStore(temporarySettingsPath())
    let finishStopping: (() => void) | undefined
    const stopLocal = vi.fn(() => new Promise<void>((resolve) => {
      finishStopping = resolve
    }))
    const manager = new ConnectionProfileManager(store, {
      startLocal: vi.fn(async () => ({ address: 'http://127.0.0.1:7614', api_key: null })),
      stopLocal,
      fetch: okFetch()
    })
    await manager.connection()

    let completed = false
    const shutdown = manager.shutdown().then(() => {
      completed = true
    })
    expect(stopLocal).toHaveBeenCalledOnce()
    await Promise.resolve()
    expect(completed).toBe(false)
    await expect(manager.connection()).rejects.toThrow('shutting down')
    finishStopping?.()
    await shutdown
    expect(completed).toBe(true)
  })

  it('invalidates the resolved connection when the active remote profile changes', async () => {
    const calls: Array<{ url: string; authorization: string | null }> = []
    const store = new ConnectionProfileStore(temporarySettingsPath())
    const remote = store.upsert({ name: 'Lab', baseUrl: 'https://one.example', apiKey: 'one' })
    store.select(remote.id)
    const manager = new ConnectionProfileManager(store, {
      startLocal: vi.fn(),
      stopLocal: vi.fn(),
      fetch: okFetch(calls)
    })

    expect((await manager.connection()).address).toBe('https://one.example')
    await manager.upsert({
      id: remote.id,
      name: 'Lab',
      baseUrl: 'https://two.example',
      apiKey: 'two'
    })
    expect((await manager.connection()).address).toBe('https://two.example')
    expect(calls.map((call) => call.url)).toEqual([
      'https://one.example/api/v1/daemon/info',
      'https://two.example/api/v1/daemon/info'
    ])
  })

  it('does not persist an unusable edit to the active profile', async () => {
    const store = new ConnectionProfileStore(temporarySettingsPath())
    const remote = store.upsert({ name: 'Lab', baseUrl: 'https://working.example' })
    store.select(remote.id)
    const fetch_ = vi.fn(async (input: string | URL | Request) => {
      const status = String(input).startsWith('https://broken.example') ? 401 : 200
      return new Response(JSON.stringify(daemonInfo()), { status })
    }) as typeof fetch
    const manager = new ConnectionProfileManager(store, {
      startLocal: vi.fn(),
      stopLocal: vi.fn(),
      fetch: fetch_
    })

    await manager.connection()
    await expect(
      manager.upsert({ id: remote.id, name: 'Lab', baseUrl: 'https://broken.example' })
    ).rejects.toThrow('rejected this API key')
    expect(store.current()).toMatchObject({ baseUrl: 'https://working.example' })
    expect((await manager.connection()).address).toBe('https://working.example')
  })

  it('does not retain a rejected connection promise', async () => {
    const store = new ConnectionProfileStore(temporarySettingsPath())
    const remote = store.upsert({ name: 'Lab', baseUrl: 'https://lab.example' })
    store.select(remote.id)
    const fetch_ = vi
      .fn()
      .mockRejectedValueOnce(new Error('offline'))
      .mockResolvedValueOnce(new Response(JSON.stringify(daemonInfo()))) as typeof fetch
    const manager = new ConnectionProfileManager(store, {
      startLocal: vi.fn(),
      stopLocal: vi.fn(),
      fetch: fetch_
    })

    await expect(manager.connection()).rejects.toThrow('offline')
    await expect(manager.connection()).resolves.toMatchObject({ address: 'https://lab.example' })
    expect(fetch_).toHaveBeenCalledTimes(2)
  })

  it('allows renderer traffic only to the selected endpoint, with WebSocket scheme parity', () => {
    const store = new ConnectionProfileStore(temporarySettingsPath())
    const remote = store.upsert({ name: 'Lab', baseUrl: 'https://lab.example:7614' })
    store.select(remote.id)
    const manager = new ConnectionProfileManager(store, {
      startLocal: vi.fn(),
      stopLocal: vi.fn(),
      fetch: okFetch()
    })

    expect(manager.allowsRendererNetworkUrl('https://lab.example:7614/api/v1/health')).toBe(true)
    expect(manager.allowsRendererNetworkUrl('wss://lab.example:7614/api/v1/voice')).toBe(true)
    expect(manager.allowsRendererNetworkUrl('http://lab.example:7614/api/v1/health')).toBe(false)
    expect(manager.allowsRendererNetworkUrl('https://other.example/api/v1/health')).toBe(false)
    expect(
      manager.allowsRendererNetworkUrl('http://127.0.0.1:5173/src/main.tsx', 'http://127.0.0.1:5173')
    ).toBe(true)
    expect(
      manager.allowsRendererNetworkUrl('http://localhost:5173/src/main.tsx', 'http://127.0.0.1:5173')
    ).toBe(true)
    expect(
      manager.allowsRendererNetworkUrl('ws://[::1]:5173/', 'http://127.0.0.1:5173')
    ).toBe(true)

    store.select('local')
    expect(manager.allowsRendererNetworkUrl('ws://127.0.0.1:9000/api/chat')).toBe(false)
    expect(manager.allowsRendererNetworkUrl('http://localhost:7614/api/v1/health')).toBe(false)
    expect(manager.allowsRendererNetworkUrl('https://lab.example:7614/api/v1/health')).toBe(false)
  })

  it('does not widen Local renderer access to unrelated loopback services', async () => {
    const store = new ConnectionProfileStore(temporarySettingsPath())
    const manager = new ConnectionProfileManager(store, {
      startLocal: vi.fn(async () => ({ address: 'http://127.0.0.1:7614', api_key: null })),
      stopLocal: vi.fn(),
      fetch: okFetch()
    })

    expect(manager.allowsRendererNetworkUrl('http://127.0.0.1:7614/api/v1/health')).toBe(false)
    await manager.connection()
    expect(manager.allowsRendererNetworkUrl('http://127.0.0.1:7614/api/v1/health')).toBe(true)
    expect(manager.allowsRendererNetworkUrl('http://127.0.0.1:9000/private')).toBe(false)
    expect(manager.allowsRendererNetworkUrl('http://localhost:7614/private')).toBe(false)
    await expect(manager.rendererApiKeyForUrl('http://127.0.0.1:7614/private')).resolves.toBeNull()
  })

  it('keeps a remote bearer in main while making it available to the exact request interceptor', async () => {
    const store = new ConnectionProfileStore(temporarySettingsPath())
    const remote = store.upsert({
      name: 'Lab',
      baseUrl: 'https://lab.example:7614',
      apiKey: 'main-only-secret'
    })
    store.select(remote.id)
    const manager = new ConnectionProfileManager(store, {
      startLocal: vi.fn(),
      stopLocal: vi.fn(),
      fetch: okFetch()
    })

    expect(manager.list().find((profile) => profile.id === remote.id)).not.toHaveProperty('apiKey')
    await expect(
      manager.rendererApiKeyForUrl('wss://lab.example:7614/api/v1/voice')
    ).resolves.toBe('main-only-secret')
    await expect(
      manager.rendererApiKeyForUrl('https://other.example/api/v1/health')
    ).resolves.toBeNull()
  })

  it('allows the exact wildcard bind address reported by an owned Local daemon', async () => {
    const store = new ConnectionProfileStore(temporarySettingsPath())
    const manager = new ConnectionProfileManager(store, {
      startLocal: vi.fn(async () => ({ address: 'http://0.0.0.0:7614', api_key: null })),
      stopLocal: vi.fn(),
      fetch: okFetch()
    })

    expect(manager.allowsRendererNetworkUrl('http://0.0.0.0:7614/api/v1/health')).toBe(false)
    await manager.connection()
    expect(manager.allowsRendererNetworkUrl('http://0.0.0.0:7614/api/v1/health')).toBe(true)
  })

  it('respawns a fresh Local daemon on reconnect() after brazierd crashes', async () => {
    const store = new ConnectionProfileStore(temporarySettingsPath())
    let spawnCount = 0
    const startLocal = vi.fn(async () => {
      spawnCount += 1
      return {
        address: `http://127.0.0.1:${7613 + spawnCount}`,
        api_key: `local-key-${spawnCount}`,
        local_control_key: `ctrl-${spawnCount}`
      }
    })
    const manager = new ConnectionProfileManager(store, {
      startLocal,
      stopLocal: vi.fn(),
      fetch: okFetch()
    })

    const initial = await manager.connection()
    expect(initial.address).toBe('http://127.0.0.1:7614')
    expect(startLocal).toHaveBeenCalledTimes(1)
    expect(manager.allowsRendererNetworkUrl('http://127.0.0.1:7614/health')).toBe(true)

    // Simulate brazierd child exit notification from main/index.ts.
    manager.invalidateLocalConnection()
    expect(manager.allowsRendererNetworkUrl('http://127.0.0.1:7614/health')).toBe(false)

    const recovered = await manager.reconnect()
    expect(recovered.address).toBe('http://127.0.0.1:7615')
    expect(recovered.api_key).toBe('local-key-2')
    expect(startLocal).toHaveBeenCalledTimes(2)
    expect(manager.allowsRendererNetworkUrl('http://127.0.0.1:7615/health')).toBe(true)
    await expect(
      manager.rendererLocalControlKeyForUrl('http://127.0.0.1:7615/api/v1/computer/exec')
    ).resolves.toBe('ctrl-2')
  })

  it('self-heals on reconnect() even before child exit fires when the cached Local port stops responding', async () => {
    const store = new ConnectionProfileStore(temporarySettingsPath())
    let spawnCount = 0
    const startLocal = vi.fn(async () => {
      spawnCount += 1
      return {
        address: `http://127.0.0.1:${8000 + spawnCount}`,
        api_key: null
      }
    })
    let port8001Alive = true
    const fetch_ = vi.fn(async (input: string | URL | Request) => {
      if (String(input).startsWith('http://127.0.0.1:8001') && !port8001Alive) {
        throw new Error('ECONNREFUSED')
      }
      return new Response(JSON.stringify(daemonInfo()), { status: 200 })
    }) as typeof fetch

    const manager = new ConnectionProfileManager(store, {
      startLocal,
      stopLocal: vi.fn(),
      fetch: fetch_
    })

    expect((await manager.connection()).address).toBe('http://127.0.0.1:8001')
    expect(startLocal).toHaveBeenCalledTimes(1)

    port8001Alive = false
    const respawned = await manager.reconnect()
    expect(respawned.address).toBe('http://127.0.0.1:8002')
    expect(startLocal).toHaveBeenCalledTimes(2)
  })

  it('rediscovers the local control key when a keyless shared daemon restarts on the same port', async () => {
    const address = 'http://127.0.0.1:7614'
    const store = new ConnectionProfileStore(temporarySettingsPath())
    let boot = 'first-boot'
    const startLocal = vi.fn(async () => ({ address, api_key: null, local_control_key: `control-${boot}`, boot_id: boot }))
    const manager = new ConnectionProfileManager(store, {
      startLocal,
      stopLocal: vi.fn(),
      fetch: vi.fn(async () => Response.json({ ...daemonInfo(), boot_id: boot })) as typeof fetch
    })

    const controlURL = `${address}/api/v1/computer/exec`
    await expect(manager.rendererLocalControlKeyForUrl(controlURL)).resolves.toBe('control-first-boot')
    await manager.reconnect()
    expect(startLocal).toHaveBeenCalledTimes(1)

    boot = 'second-boot'
    await expect(manager.reconnect()).resolves.toMatchObject({ address, daemon: { boot_id: boot } })
    await expect(manager.rendererLocalControlKeyForUrl(controlURL)).resolves.toBe('control-second-boot')
    expect(startLocal).toHaveBeenCalledTimes(2)
  })

  it('never commits a stale profile switch out of order when concurrent switches overlap', async () => {
    const store = new ConnectionProfileStore(temporarySettingsPath())
    const slow = store.upsert({ name: 'Slow Remote', baseUrl: 'https://slow.example' })
    const fast = store.upsert({ name: 'Fast Remote', baseUrl: 'https://fast.example' })

    let releaseSlow!: () => void
    const slowGate = new Promise<void>((resolve) => {
      releaseSlow = resolve
    })

    const fetch_ = vi.fn(async (input: string | URL | Request) => {
      if (String(input).startsWith('https://slow.example')) {
        await slowGate
      }
      return new Response(JSON.stringify(daemonInfo()), { status: 200 })
    }) as typeof fetch

    const manager = new ConnectionProfileManager(store, {
      startLocal: vi.fn(async () => ({ address: 'http://127.0.0.1:7614', api_key: null })),
      stopLocal: vi.fn(),
      fetch: fetch_
    })

    // Start slow switch first, then immediately switch to fast.
    const firstSwitch = manager.select(slow.id)
    const secondSwitch = manager.activateProfile(fast.id)

    const secondResult = await secondSwitch
    expect(secondResult.profile.id).toBe(fast.id)
    expect(manager.current().id).toBe(fast.id)

    // Now let the earlier slow handshake finish — it must NOT overwrite fast!
    releaseSlow()
    const firstResult = await firstSwitch
    expect(firstResult.profile.id).toBe(fast.id)
    expect(manager.current().id).toBe(fast.id)
    expect(store.current().id).toBe(fast.id)
    expect((await manager.connection()).address).toBe('https://fast.example')
    expect(manager.allowsRendererNetworkUrl('https://fast.example/health')).toBe(true)
    expect(manager.allowsRendererNetworkUrl('https://slow.example/health')).toBe(false)
  })
})

describe('generation reference teardown', () => {
  function setup(fetchDaemon = okFetch()) {
    const store = new ConnectionProfileStore(temporarySettingsPath())
    const remote = store.upsert({ name: 'Lab', baseUrl: 'https://lab.example', apiKey: 'lab-key' })
    const post = vi.fn(async (_url: string, _init?: RequestInit) => Response.json({
      sha256: 'ref', mime_type: 'image/png', size_bytes: 1
    }))
    const remove = vi.fn(async (_url: string, _init?: RequestInit) => new Response(null, { status: 204 }))
    const transport = vi.fn(() => (async (input, init) =>
      init?.method === 'POST' ? post(String(input), init) : remove(String(input), init)) as typeof fetch)
    const references = new GenerationReferences(transport)
    const stopLocal = vi.fn()
    const manager = new ConnectionProfileManager(store, {
      startLocal: vi.fn(async () => ({ address: 'http://127.0.0.1:7614', api_key: 'local-key' })),
      stopLocal,
      fetch: fetchDaemon,
      discardGenerationReferences: () => references.discardAll()
    })
    const upload = () => references.upload(1, () => manager.connection(), {
      id: 'local', address: 'http://127.0.0.1:7614'
    }, { name: 'reference.png', mimeType: 'image/png', bytes: new ArrayBuffer(1) })
    return { manager, store, remote, upload, post, remove, stopLocal }
  }

  it('releases the draft with the old host and credential before using the new host', async () => {
    const { manager, remote, upload, post, remove } = setup()
    const { id } = await upload()
    expect(JSON.parse(String(post.mock.calls[0][1]?.body)).draft_id).toBe(id)
    let finishDelete!: () => void
    remove.mockImplementationOnce(async () => {
      await new Promise<void>((resolve) => { finishDelete = resolve })
      return new Response(null, { status: 204 })
    })
    const switched = vi.fn()
    const switching = manager.select(remote.id).then(switched)
    await vi.waitFor(() => expect(remove).toHaveBeenCalledOnce())
    const connected = vi.fn()
    const connecting = manager.connection().then(connected)
    expect(remove.mock.calls[0][0]).toBe(`http://127.0.0.1:7614/api/v1/blobs/drafts/${id}`)
    expect(new Headers(remove.mock.calls[0][1]?.headers).get('authorization')).toBe('Bearer local-key')
    await Promise.resolve()
    expect(switched).not.toHaveBeenCalled()
    expect(connected).not.toHaveBeenCalled()
    finishDelete()
    await Promise.all([switching, connecting])
    expect(connected).toHaveBeenCalledWith(expect.objectContaining({ address: 'https://lab.example' }))
  })

  it('releases the draft before stopping the owned daemon on quit', async () => {
    const { manager, upload, remove, stopLocal } = setup()
    await upload()
    await manager.shutdown()
    expect(remove).toHaveBeenCalledOnce()
    expect(stopLocal).toHaveBeenCalledOnce()
    expect(remove.mock.invocationCallOrder[0]).toBeLessThan(stopLocal.mock.invocationCallOrder[0])
  })

  it('keeps the old draft if validation or saving the new host fails', async () => {
    const good = okFetch()
    let rejectCandidate = true
    const { manager, store, remote, upload, remove } = setup(async (input, init) => {
      if (rejectCandidate && String(input).startsWith('https://lab.example')) {
        return new Response(null, { status: 401 })
      }
      return good(input, init)
    })
    const { id } = await upload()
    await expect(manager.select(remote.id)).rejects.toThrow('rejected this API key')
    rejectCandidate = false
    const save = vi.spyOn(store, 'select').mockImplementationOnce(() => { throw new Error('disk full') })
    await expect(manager.select(remote.id)).rejects.toThrow('disk full')
    save.mockRestore()
    expect(remove).not.toHaveBeenCalled()
    expect((await manager.connection()).profile.id).toBe('local')
    await manager.select(remote.id)
    expect(remove.mock.calls[0][0]).toBe(`http://127.0.0.1:7614/api/v1/blobs/drafts/${id}`)
  })

  it('waits for an in-flight upload before releasing its lease', async () => {
    const { manager, remote, upload, post, remove } = setup()
    let finishUpload!: () => void
    post.mockImplementationOnce(async () => {
      await new Promise<void>((resolve) => { finishUpload = resolve })
      return Response.json({ sha256: 'ref', mime_type: 'image/png', size_bytes: 1 })
    })
    const uploading = expect(upload()).rejects.toThrow('discarded')
    await vi.waitFor(() => expect(post).toHaveBeenCalledOnce())
    const switching = manager.select(remote.id)
    await vi.waitFor(() => expect(manager.current().id).toBe(remote.id))
    expect(remove).not.toHaveBeenCalled()
    finishUpload()
    await Promise.all([switching, uploading])
    expect(remove).toHaveBeenCalledOnce()
  })
})

describe('agent execution location', () => {
  function remoteSetup(fetchImpl: typeof fetch = okFetch()) {
    const path = temporarySettingsPath()
    const store = new ConnectionProfileStore(path)
    const remote = store.upsert({ name: 'Lab', baseUrl: 'https://lab.example:7614', apiKey: 'remote-key' })
    store.select(remote.id)
    const startLocal = vi.fn(async () => ({
      address: 'http://127.0.0.1:7614',
      api_key: 'local-key',
      local_control_key: 'control'
    }))
    const manager = new ConnectionProfileManager(store, {
      startLocal,
      stopLocal: vi.fn(),
      fetch: fetchImpl
    })
    return { path, store, remote, startLocal, manager }
  }

  it('runs agents on the selected remote by default without starting Local', async () => {
    const { manager, startLocal } = remoteSetup()
    expect(manager.agentExecution()).toEqual({ mode: 'host', selectable: true })
    await expect(manager.agentConnection()).resolves.toEqual({
      address: 'https://lab.example:7614',
      apiKey: 'remote-key',
      execution: 'host'
    })
    expect(startLocal).not.toHaveBeenCalled()
  })

  it('keeps agent sessions on this computer and sends only inference to the remote', async () => {
    const { manager, startLocal, remote, path } = remoteSetup()
    expect(manager.setAgentExecution('local')).toEqual({ mode: 'local', selectable: true })
    await expect(manager.agentConnection()).resolves.toEqual({
      address: 'http://127.0.0.1:7614',
      apiKey: 'local-key',
      inference: { address: 'https://lab.example:7614', apiKey: 'remote-key' },
      execution: 'local'
    })
    expect(startLocal).toHaveBeenCalledTimes(1)
    // The choice is per profile, survives a restart, and shows in the summary.
    expect(new ConnectionProfileStore(path).get(remote.id)).toMatchObject({
      agentOnThisComputer: true
    })
    expect((await manager.connection()).profile).toMatchObject({
      id: remote.id,
      agentOnThisComputer: true
    })
    expect(manager.setAgentExecution('host')).toEqual({ mode: 'host', selectable: true })
    expect((await manager.connection()).profile).not.toHaveProperty('agentOnThisComputer')
  })

  it('opens the renderer to the local daemon only while agents run here', async () => {
    const { manager } = remoteSetup()
    await manager.connection()
    const local = 'http://127.0.0.1:7614/api/v1/agent/sessions'
    expect(manager.allowsRendererNetworkUrl(local)).toBe(false)
    await expect(manager.rendererApiKeyForUrl(local)).resolves.toBeNull()
    await expect(manager.rendererLocalControlKeyForUrl(local)).resolves.toBeNull()

    manager.setAgentExecution('local')
    await manager.agentConnection()
    expect(manager.allowsRendererNetworkUrl(local)).toBe(true)
    await expect(manager.rendererApiKeyForUrl(local)).resolves.toBe('local-key')
    await expect(manager.rendererLocalControlKeyForUrl(local)).resolves.toBe('control')
    // The remote keeps its own credential; neither key crosses machines.
    await expect(
      manager.rendererApiKeyForUrl('https://lab.example:7614/v1/models')
    ).resolves.toBe('remote-key')
    expect(manager.allowsRendererNetworkUrl('http://127.0.0.1:9999/')).toBe(false)

    manager.setAgentExecution('host')
    expect(manager.allowsRendererNetworkUrl(local)).toBe(false)
    await expect(manager.rendererApiKeyForUrl(local)).resolves.toBeNull()
  })

  it('runs agents here when the remote grants this device no agent scope', async () => {
    const inferenceOnly = vi.fn(
      async () =>
        new Response(
          JSON.stringify(
            daemonInfo({
              client: { id: 'c1', name: 'Laptop', owner: false, scopes: ['inference'] }
            })
          ),
          { status: 200, headers: { 'content-type': 'application/json' } }
        )
    ) as unknown as typeof fetch
    const { manager, startLocal } = remoteSetup(inferenceOnly)
    await expect(manager.agentConnection()).resolves.toMatchObject({
      address: 'http://127.0.0.1:7614',
      inference: { address: 'https://lab.example:7614', apiKey: 'remote-key' },
      execution: 'local'
    })
    expect(startLocal).toHaveBeenCalledTimes(1)
    expect(manager.agentExecution().mode).toBe('local')
    expect((await manager.connection()).profile).toMatchObject({ agentOnThisComputer: true })
  })

  it('has nothing to choose while this computer is selected', async () => {
    const store = new ConnectionProfileStore(temporarySettingsPath())
    const manager = new ConnectionProfileManager(store, {
      startLocal: vi.fn(async () => ({ address: 'http://127.0.0.1:7614', api_key: null })),
      stopLocal: vi.fn(),
      fetch: okFetch()
    })
    expect(manager.setAgentExecution('local')).toEqual({ mode: 'host', selectable: false })
    await expect(manager.agentConnection()).resolves.toEqual({
      address: 'http://127.0.0.1:7614',
      apiKey: null,
      execution: 'host'
    })
  })

  it('keeps the agent choice when the profile is edited', async () => {
    const { manager, remote, store } = remoteSetup()
    manager.setAgentExecution('local')
    await manager.upsert({ id: remote.id, name: 'Lab GPU', baseUrl: 'https://lab.example:7614' })
    expect(store.get(remote.id)).toMatchObject({ name: 'Lab GPU', agentOnThisComputer: true })
  })
})

describe('managing saved remotes', () => {
  it('renames an unreachable active remote without a handshake', async () => {
    const store = new ConnectionProfileStore(temporarySettingsPath())
    const remote = store.upsert({ name: 'Lab', baseUrl: 'https://lab.example', apiKey: 'key' })
    store.select(remote.id)
    const failing = vi.fn(async () => {
      throw new TypeError('fetch failed')
    }) as unknown as typeof fetch
    const manager = new ConnectionProfileManager(store, {
      startLocal: vi.fn(),
      stopLocal: vi.fn(),
      fetch: failing
    })

    await expect(
      manager.upsert({ id: remote.id, name: 'Lab GPU', baseUrl: 'https://lab.example' })
    ).rejects.toThrow()
    expect(manager.rename(remote.id, '  Lab GPU ')).toMatchObject({ name: 'Lab GPU', apiKey: 'key' })
    expect(manager.current()).toMatchObject({ id: remote.id, name: 'Lab GPU' })
    expect(() => manager.rename('local', 'Mine')).toThrow('Only remote connections')
  })

  it('updates the cached summary of a healthy active remote on rename', async () => {
    const store = new ConnectionProfileStore(temporarySettingsPath())
    const remote = store.upsert({ name: 'Lab', baseUrl: 'https://lab.example' })
    store.select(remote.id)
    const fetchImpl = okFetch()
    const manager = new ConnectionProfileManager(store, {
      startLocal: vi.fn(),
      stopLocal: vi.fn(),
      fetch: fetchImpl
    })
    await manager.connection()
    const calls = vi.mocked(fetchImpl).mock.calls.length
    manager.rename(remote.id, 'Lab GPU')
    expect((await manager.connection()).profile.name).toBe('Lab GPU')
    expect(vi.mocked(fetchImpl).mock.calls.length).toBe(calls)
  })

  it('takes the host\'s own name until the connection is named here', async () => {
    const store = new ConnectionProfileStore(temporarySettingsPath())
    // Saved before hosts had names of their own.
    const remote = store.upsert({ name: 'Brazier daemon', baseUrl: 'https://lab.example', apiKey: 'key' })
    const typed = store.upsert({ name: 'Lab', baseUrl: 'https://typed.example', apiKey: 'key' })
    store.select(remote.id)
    let hostName = 'Studio-Mac'
    const fetchImpl = vi.fn(async () => Response.json({
      ...daemonInfo(),
      daemon: { instance_id: 'i', display_name: hostName, custom_name: false, platform: 'macos', architecture: 'aarch64' }
    })) as unknown as typeof fetch
    const manager = new ConnectionProfileManager(store, { startLocal: vi.fn(), stopLocal: vi.fn(), fetch: fetchImpl })

    expect((await manager.connection()).profile.name).toBe('Studio-Mac')
    hostName = 'Studio'
    expect((await manager.reconnect()).profile.name).toBe('Studio')
    expect(store.get(remote.id)).toMatchObject({ name: 'Studio', followsHostName: true })

    manager.rename(remote.id, 'Mine')
    hostName = 'Renamed again'
    expect((await manager.reconnect()).profile.name).toBe('Mine')

    expect((await manager.select(typed.id)).profile.name).toBe('Lab')
  })

  it('reports healthy, unreachable and revoked remotes without selecting them', async () => {
    const store = new ConnectionProfileStore(temporarySettingsPath())
    const healthy = store.upsert({ name: 'Up', baseUrl: 'https://up.example', apiKey: 'a' })
    const down = store.upsert({ name: 'Down', baseUrl: 'https://down.example', apiKey: 'b' })
    const revoked = store.upsert({ name: 'Revoked', baseUrl: 'https://revoked.example', apiKey: 'c' })
    const startLocal = vi.fn(async () => ({ address: 'http://127.0.0.1:7614', api_key: null }))
    const manager = new ConnectionProfileManager(store, {
      startLocal,
      stopLocal: vi.fn(),
      fetch: vi.fn(async (input: string | URL | Request) => {
        const host = new URL(String(input)).host
        if (host === 'down.example') throw new TypeError('fetch failed')
        if (host === 'revoked.example') return new Response('{}', { status: 401 })
        return new Response(JSON.stringify(daemonInfo()), { status: 200 })
      }) as typeof fetch
    })

    await expect(manager.status(healthy.id)).resolves.toEqual({
      status: 'healthy',
      version: '0.2.13-beta.64'
    })
    await expect(manager.status(down.id)).resolves.toMatchObject({ status: 'offline' })
    await expect(manager.status(revoked.id)).resolves.toMatchObject({ status: 'unauthorized' })
    expect(manager.current().id).toBe('local')
    expect(startLocal).not.toHaveBeenCalled()
  })
})

describe('local pairing origin', () => {
  const entry = (address: string, internal = false, family: 'IPv4' | 'IPv6' = 'IPv4') => ({
    address, internal, family, netmask: '', mac: '', cidr: null
  }) as NetworkInterfaceInfo

  it('prefers a private IPv4 address over loopback, link-local, and IPv6', () => {
    const interfaces = {
      lo: [entry('127.0.0.1', true)],
      tun0: [entry('100.64.1.2'), entry('fe80::1', false, 'IPv6')],
      wlan0: [entry('169.254.3.4'), entry('192.168.1.23')]
    }
    expect(localNetworkAddress(interfaces)).toBe('192.168.1.23')
    expect(localPairingOrigin('http://127.0.0.1:7614', interfaces)).toBe('https://192.168.1.23:7614')
  })

  it('skips virtual bridges and keeps an HTTP default port', () => {
    const interfaces = {
      docker0: [entry('172.17.0.1')],
      'br-1a2b': [entry('172.18.0.1')],
      wlan0: [entry('192.168.1.23')]
    }
    expect(localNetworkAddress(interfaces)).toBe('192.168.1.23')
    expect(localNetworkAddress({ docker0: [entry('172.17.0.1')] })).toBe('172.17.0.1')
    expect(localPairingOrigin('http://127.0.0.1', interfaces)).toBe('https://192.168.1.23:80')
  })

  it('finds the Tailscale address only on a tunnel interface in the 100.64/10 range', () => {
    const interfaces = {
      wlan0: [entry('192.168.1.23')],
      tailscale0: [entry('fe80::1', false, 'IPv6'), entry('100.101.102.103')]
    }
    expect(tailscaleAddress(interfaces)).toBe('100.101.102.103')
    expect(localPairingOrigin('http://127.0.0.1:7614', interfaces, 'tailscale')).toBe('https://100.101.102.103:7614')
    expect(localPairingOrigin('http://127.0.0.1:7614', interfaces)).toBe('https://192.168.1.23:7614')
    expect(tailscaleAddress({ utun4: [entry('100.64.0.9')] })).toBe('100.64.0.9')
    expect(tailscaleAddress({ utun4: [entry('10.8.0.2')], wlan0: [entry('100.70.1.1')] })).toBeNull()
    expect(tailscaleAddress({ tun0: [entry('100.64.1.2')] })).toBeNull()
    expect(tailscaleAddress({ utun2: [entry('100.64.1.2')], Tailscale: [entry('100.90.1.1')] })).toBe('100.90.1.1')
    expect(localPairingOrigin('http://127.0.0.1:7614', { wlan0: [entry('192.168.1.23')] }, 'tailscale')).toBeNull()
  })

  it('returns null without a non-loopback IPv4 address', () => {
    expect(localPairingOrigin('http://127.0.0.1:7614', { lo: [entry('127.0.0.1', true)] })).toBeNull()
  })
})
