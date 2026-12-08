/**
 * Where Computer mode acts while a remote host serves the model: on that host,
 * or on this computer. Kept per connection on this computer. The default is
 * this computer, because a host refuses remote computer use until its owner
 * turns it on for the user.
 */
export type ComputerExecutionMode = 'host' | 'local'

const KEY = 'brazier.computerExecution.'
const CHANGED = 'brazier:computer-execution-changed'

type ProfileRef = { id: string; kind: 'local' | 'remote' }

/** Computer use on this computer needs the local service, which Windows does not have yet. */
export function localComputerAvailable(platform: string): boolean {
  return platform !== 'win32'
}

export function computerExecutionMode(
  profile: ProfileRef,
  platform: string = window.brazier.platform
): ComputerExecutionMode {
  if (profile.kind !== 'remote') return 'host'
  if (!localComputerAvailable(platform)) return 'host'
  try {
    return window.localStorage.getItem(KEY + profile.id) === 'host' ? 'host' : 'local'
  } catch {
    return 'local'
  }
}

export function setComputerExecutionMode(profile: ProfileRef, mode: ComputerExecutionMode): void {
  if (profile.kind !== 'remote') return
  try {
    window.localStorage.setItem(KEY + profile.id, mode)
  } catch {
    // Storage is unavailable: the default stays.
  }
  window.dispatchEvent(new Event(CHANGED))
}

export function onComputerExecutionChanged(listener: () => void): () => void {
  window.addEventListener(CHANGED, listener)
  return () => window.removeEventListener(CHANGED, listener)
}
