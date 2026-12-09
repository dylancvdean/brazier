import { spawnSync } from 'node:child_process'
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { afterEach, expect, it, vi } from 'vitest'
import { SharedDesktopConnections } from './sharedConnections'

vi.mock('node:child_process', () => ({ spawnSync: vi.fn() }))
const directories: string[] = []
afterEach(() => {
  vi.resetAllMocks()
  for (const directory of directories.splice(0)) rmSync(directory, { recursive: true, force: true })
})

it('reloads profiles edited by the other app and keeps credentials in the private pipe', () => {
  const directory = mkdtempSync(join(tmpdir(), 'shared-connections-'))
  directories.push(directory)
  const profile = { id: 'studio', name: 'Studio', baseUrl: 'https://100.64.0.2:7614', apiKey: 'private-test-key' }
  vi.mocked(spawnSync).mockImplementation(() => ({
    status: 0, stdout: JSON.stringify({ profiles: [profile], importedSources: ['electron-v1'] }), stderr: ''
  }) as ReturnType<typeof spawnSync>)
  const shared = new SharedDesktopConnections(directory, '/bundled/brazierd', ['--data-dir', directory])
  expect(shared.list()[0].name).toBe('Studio')
  profile.name = 'Changed in native'
  writeFileSync(join(directory, 'desktop-connections.json'), '{}')
  expect(shared.list()[0].name).toBe('Changed in native')
  shared.upsert({ ...profile, kind: 'remote' })
  const [, args, options] = vi.mocked(spawnSync).mock.calls.at(-1)!
  expect(args).not.toContain(profile.apiKey)
  expect(JSON.parse(String(options?.input)).profile.apiKey).toBe(profile.apiKey)
  expect(shared.hasImportedLegacy()).toBe(true)
})
