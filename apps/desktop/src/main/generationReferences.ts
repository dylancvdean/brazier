import { randomUUID } from 'node:crypto'
import { fetchFor, type DaemonConnection } from './connections'

export type GenerationReferenceFile = {
  name: string
  mimeType: string
  bytes: ArrayBuffer
}

export type ReferenceBlob = {
  sha256: string
  mime_type: string
  size_bytes: number
  original_name?: string | null
  created?: boolean
}

type Lease = {
  owner: number
  request: (path: string, init: RequestInit) => Promise<Response>
  upload: Promise<ReferenceBlob>
  abort: AbortController
  release?: Promise<void>
}

const MAX_REFERENCE_BYTES = 50 * 1024 * 1024

export class GenerationReferences {
  private readonly leases = new Map<string, Lease>()
  private epoch = 0
  private draining?: Promise<void>

  constructor(private readonly transport = fetchFor) {}

  async upload(
    owner: number,
    connection: () => Promise<DaemonConnection>,
    expected: { id: string; address: string },
    file: GenerationReferenceFile
  ): Promise<{ id: string; blob: ReferenceBlob }> {
    if (!(file?.bytes instanceof ArrayBuffer) || typeof file.name !== 'string' ||
        typeof file.mimeType !== 'string' || file.bytes.byteLength > MAX_REFERENCE_BYTES) {
      throw new Error('Invalid reference upload or file exceeds 50 MiB.')
    }
    const epoch = this.epoch
    if (this.draining) throw new Error('The connection is changing. Try again.')
    const ready = await connection()
    if (epoch !== this.epoch || ready.profile.id !== expected?.id || ready.address !== expected.address) {
      throw new Error('The connection changed before the reference could be uploaded.')
    }
    const id = randomUUID()
    const send = this.transport(ready.address, ready.certificate_sha256)
    const request: Lease['request'] = (path, init) => {
      const headers = new Headers(init.headers)
      if (ready.api_key) headers.set('authorization', `Bearer ${ready.api_key}`)
      return send(`${ready.address}${path}`, { ...init, headers, redirect: 'error' })
    }
    const abort = new AbortController()
    const upload = this.post(request, id, file, abort.signal)
    const lease = { owner, request, upload, abort }
    this.leases.set(id, lease)
    try {
      const blob = await upload
      if (epoch !== this.epoch) throw new Error('The reference draft was discarded.')
      return { id, blob }
    } catch (error) {
      void this.release(owner, id)
      throw error
    }
  }

  async release(owner: number, id: string): Promise<void> {
    const lease = this.leases.get(id)
    if (!lease || lease.owner !== owner) return
    lease.release ??= this.deleteAfterUpload(id, lease)
    await lease.release
  }

  private async deleteAfterUpload(id: string, lease: Lease): Promise<void> {
    await lease.upload.catch(() => {})
    try {
      await lease.request(`/api/v1/blobs/drafts/${id}`, {
        method: 'DELETE',
        signal: AbortSignal.timeout(5_000)
      })
    } catch {
      // The old host may already be offline.
    } finally {
      this.leases.delete(id)
    }
  }

  async releaseOwner(owner: number): Promise<void> {
    await Promise.all([...this.leases.keys()].map((id) => this.release(owner, id)))
  }

  discardAll(): Promise<void> {
    if (this.draining) return this.draining
    this.epoch += 1
    if (this.leases.size === 0) return Promise.resolve()
    const leases = [...this.leases]
    const timeout = setTimeout(() => {
      for (const [, lease] of leases) lease.abort.abort()
    }, 10_000)
    this.draining = Promise.all(leases.map(([id, lease]) => this.release(lease.owner, id)))
      .then(() => {
        clearTimeout(timeout)
        this.draining = undefined
      })
    return this.draining
  }

  private async post(
    request: Lease['request'],
    id: string,
    file: GenerationReferenceFile,
    signal: AbortSignal
  ): Promise<ReferenceBlob> {
    const response = await request('/api/v1/blobs', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({
        filename: file.name,
        mime_type: file.mimeType || 'application/octet-stream',
        data_base64: Buffer.from(file.bytes).toString('base64'),
        draft_id: id
      }),
      signal
    })
    if (!response.ok) {
      const body = await response.json().catch(() => null) as { error?: { message?: string } } | null
      throw new Error(body?.error?.message ?? `Reference upload failed with status ${response.status}.`)
    }
    return response.json() as Promise<ReferenceBlob>
  }
}
