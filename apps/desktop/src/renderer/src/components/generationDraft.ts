export class GenerationDraft<T extends object> {
  private leases = new Map<T, () => Promise<void>>()
  private discarded = false

  attach(lease: { blob: T; release: () => Promise<void> }): boolean {
    if (this.discarded) {
      void lease.release().catch(() => {})
      return false
    }
    this.leases.set(lease.blob, lease.release)
    return true
  }

  retain(blobs: Iterable<T>): void {
    const retained = new Set(blobs)
    for (const [blob, release] of this.leases) {
      if (retained.has(blob)) continue
      this.leases.delete(blob)
      void release().catch(() => {})
    }
  }

  discard(): void {
    this.discarded = true
    this.retain([])
  }
}
