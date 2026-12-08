import { constants } from 'node:fs'
import { open } from 'node:fs/promises'
import { join } from 'node:path'
import { setTimeout as delay } from 'node:timers/promises'

import { MANAGEMENT_API_MAJOR } from './connections'

export const DATA_DIR_BUSY_EXIT_CODE = 73

export type LocalDaemonConnection = {
  address: string
  api_key: string | null
  local_control_key: string | null
  boot_id?: string
  pid?: number
  tls_certificate_sha256?: string | null
}

type DesktopReady = LocalDaemonConnection & {
  boot_id: string
  version: string
  management_api: { major: number }
}

function parseDescriptor(json: string): DesktopReady | null {
  const value = JSON.parse(json) as Partial<DesktopReady> & { product?: string }
  if (
    value?.product !== 'brazier' ||
    typeof value.address !== 'string' ||
    !/^http:\/\/(?:127\.0\.0\.1|\[::1\]):[1-9]\d{0,4}$/.test(value.address) ||
    Number(new URL(value.address).port) > 65_535 ||
    typeof value.boot_id !== 'string' ||
    !/^[\da-f-]{36}$/i.test(value.boot_id) ||
    typeof value.version !== 'string' ||
    !Number.isInteger(value.management_api?.major) ||
    (value.api_key !== null && (typeof value.api_key !== 'string' || !/^brazier_\w+$/.test(value.api_key))) ||
    (value.local_control_key !== null &&
      (typeof value.local_control_key !== 'string' || !/^brazier_local_\w+$/.test(value.local_control_key))) ||
    (value.tls_certificate_sha256 != null &&
      (typeof value.tls_certificate_sha256 !== 'string' || !/^[\da-f]{64}$/i.test(value.tls_certificate_sha256)))
  ) return null
  return value as DesktopReady
}

/** Never send a credential while probing a possibly stale address. */
export async function discoverLocalDaemon(
  directory: string,
  { fetch: fetch_ = fetch, waitMs = 0 }: { fetch?: typeof fetch; waitMs?: number } = {}
): Promise<DesktopReady | null> {
  const deadline = Date.now() + waitMs
  do {
    let candidate: DesktopReady | null = null
    try {
      const file = await open(
        join(directory, 'desktop-ready.json'),
        constants.O_RDONLY | (constants.O_NOFOLLOW ?? 0) | (constants.O_NONBLOCK ?? 0)
      )
      try {
        const stat = await file.stat()
        if (stat.isFile() && stat.size <= 8_192 &&
          (!process.getuid || (stat.uid === process.getuid() && (stat.mode & 0o077) === 0))) {
          candidate = parseDescriptor(await file.readFile('utf8'))
        }
      } finally {
        await file.close()
      }
    } catch {
      // A missing, malformed, or unsafe descriptor does not prove a live daemon.
      // The daemon's kernel lock remains the authority on whether we may start.
    }
    if (candidate) {
      const matches = await fetch_(`${candidate.address}/health`, {
        redirect: 'error',
        signal: AbortSignal.timeout(1_000)
      }).then(async (response) => {
        if (!response.ok) return false
        const health = await response.json() as { boot_id?: string; status?: string }
        return health.status === 'healthy' && health.boot_id === candidate.boot_id
      }).catch(() => false)
      if (matches) {
        if (candidate.management_api.major !== MANAGEMENT_API_MAJOR) {
          throw new Error(`The running Brazier daemon (${candidate.version}) uses an incompatible management API. Quit the app that started it, then retry.`)
        }
        return candidate
      }
    }
    if (Date.now() >= deadline) break
    await delay(100)
  } while (Date.now() < deadline)
  return null
}
