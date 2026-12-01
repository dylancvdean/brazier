/**
 * Decides what to do when a window's renderer process dies. Without this the
 * window stays blank until the user quits; a reload brings the app back, and
 * the daemon and agent worker (separate processes) carry on meanwhile.
 */

export type RendererRecovery = (reason: string) => 'reload' | 'ignore' | 'give-up'

/** A renderer that keeps dying is not reloaded forever. */
const CRASH_LIMIT = 3
const CRASH_WINDOW_MS = 60_000

export function createRendererRecovery(
  now: () => number = Date.now,
  limit = CRASH_LIMIT,
  windowMs = CRASH_WINDOW_MS
): RendererRecovery {
  let crashes: number[] = []
  return (reason) => {
    // The renderer ended on purpose (window closed, app quitting).
    if (reason === 'clean-exit') return 'ignore'
    const at = now()
    crashes = [...crashes.filter((time) => at - time < windowMs), at]
    return crashes.length > limit ? 'give-up' : 'reload'
  }
}
