import { mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { discoverLocalDaemon } from './localDaemon'

const ready = {
  address: 'http://127.0.0.1:23456',
  product: 'brazier',
  pid: 123,
  version: '0.5.0',
  management_api: { major: 1, minor: 1 },
  boot_id: '08031e19-3944-431b-aceb-54fb8e5d43f4',
  api_key: 'brazier_test',
  local_control_key: 'brazier_local_test'
}

describe('discoverLocalDaemon', () => {
  let directory: string
  const publish = (override: Partial<typeof ready> = {}, mode = 0o600) =>
    writeFile(join(directory, 'desktop-ready.json'), JSON.stringify({ ...ready, ...override }), { mode })
  const responding = (bootId: string) =>
    vi.fn<typeof fetch>().mockResolvedValue(Response.json({ boot_id: bootId, status: 'healthy' }))

  beforeEach(async () => {
    directory = await mkdtemp(join(tmpdir(), 'brazier-discovery-'))
  })
  afterEach(async () => {
    await rm(directory, { recursive: true, force: true })
  })

  it('reuses a compatible daemon without sending credentials in the boot probe', async () => {
    await publish()
    const fetch = responding(ready.boot_id)
    expect(await discoverLocalDaemon(directory, { fetch })).toMatchObject(ready)
    expect(fetch).toHaveBeenCalledExactlyOnceWith(
      `${ready.address}/health`,
      { redirect: 'error', signal: expect.any(AbortSignal) }
    )
  })

  it('waits for a competing launcher to publish discovery', async () => {
    const fetch = responding(ready.boot_id)
    const discovery = discoverLocalDaemon(directory, { fetch, waitMs: 1_000 })
    await publish()
    expect(await discovery).toMatchObject(ready)
  })

  it('does not reuse a different process listening on a stale port', async () => {
    await publish()
    expect(await discoverLocalDaemon(directory, { fetch: responding('other boot') })).toBeNull()
  })

  it('reports version skew only when the incompatible daemon is live', async () => {
    await publish({ management_api: { major: 2, minor: 0 } })
    await expect(discoverLocalDaemon(directory, { fetch: responding(ready.boot_id) }))
      .rejects.toThrow('uses an incompatible management API')
  })

  it('does not probe a descriptor pointing outside loopback', async () => {
    await publish({ address: 'https://example.com:23456' })
    const fetch = vi.fn<typeof globalThis.fetch>()
    expect(await discoverLocalDaemon(directory, { fetch })).toBeNull()
    expect(fetch).not.toHaveBeenCalled()
  })

  it.skipIf(process.platform === 'win32')('rejects world-readable credentials', async () => {
    await publish({}, 0o644)
    const fetch = vi.fn<typeof globalThis.fetch>()
    expect(await discoverLocalDaemon(directory, { fetch })).toBeNull()
    expect(fetch).not.toHaveBeenCalled()
  })
})
