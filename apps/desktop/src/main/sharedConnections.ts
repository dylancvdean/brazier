import { spawnSync } from 'node:child_process'
import { statSync } from 'node:fs'
import { join } from 'node:path'
import type { RemoteConnectionProfile, SharedConnectionProfiles } from './connections'

/** Both macOS apps use brazierd's locked metadata store and Keychain service. */
export class SharedDesktopConnections implements SharedConnectionProfiles {
  private cached?: { stamp: string; profiles: RemoteConnectionProfile[] }
  private importedSources: string[] = []

  constructor(
    private readonly directory: string,
    private readonly command: string,
    private readonly args: string[]
  ) {}

  private stamp(): string {
    try {
      const info = statSync(join(this.directory, 'desktop-connections.json'), { bigint: true })
      return `${info.ino}:${info.mtimeNs}:${info.size}`
    } catch { return 'missing' }
  }

  private request(input: object): RemoteConnectionProfile[] {
    const before = this.stamp()
    const result = spawnSync(this.command, [...this.args, 'desktop-connections'], {
      input: JSON.stringify(input), encoding: 'utf8', timeout: 30_000,
      maxBuffer: 2 * 1024 * 1024, windowsHide: true
    })
    if (result.error || result.status !== 0) {
      // Do not attach the child result: stdout contains private credentials.
      throw new Error(result.stderr.trim() || 'Could not open shared remote connections. Unlock Keychain and retry.')
    }
    const response = JSON.parse(result.stdout) as {
      profiles: Omit<RemoteConnectionProfile, 'kind'>[]; importedSources: string[]
    }
    this.importedSources = response.importedSources
    const profiles = response.profiles
      .map((profile): RemoteConnectionProfile => ({ ...profile, apiKey: profile.apiKey ?? null, kind: 'remote' }))
    // A second app may write between the response and stat. Retain the prior
    // stamp so that a change always forces another read on the next access.
    this.cached = { stamp: before, profiles }
    return profiles
  }

  list(): RemoteConnectionProfile[] {
    if (this.cached?.stamp === this.stamp()) return this.cached.profiles.map((profile) => ({ ...profile }))
    return this.request({ operation: 'list' })
  }

  importLegacy(profiles: RemoteConnectionProfile[]): void {
    this.request({ operation: 'import', source: 'electron-v1', profiles })
  }

  hasImportedLegacy(): boolean {
    this.list()
    return this.importedSources.includes('electron-v1')
  }

  upsert(profile: RemoteConnectionProfile): RemoteConnectionProfile {
    // The full Electron profile uses null for a deliberately absent key. The
    // helper treats omission as "keep", and an empty key as "clear".
    const saved = this.request({ operation: 'upsert', profile: { ...profile, apiKey: profile.apiKey ?? '' } })
      .find((entry) => entry.id === profile.id)
    if (!saved) throw new Error('The shared remote connection was not saved.')
    return saved
  }

  delete(id: string): void { this.request({ operation: 'delete', id }) }
}
