import type { Message } from './types'

/**
 * A reply the daemon host is writing to a conversation on its own. The host
 * keeps going when this window reloads, closes or loses its connection, and
 * saves the reply itself, so the window only has to wait and re-read.
 */

export type HostTurnOutcome = 'finished' | 'left' | 'unreachable'

const POLL_WAIT_SECONDS = 20
const RETRY_DELAY_MS = 2000
/** About a minute of failed checks before giving up on the host. */
const MAX_FAILURES = 30

/**
 * Waits until the host is no longer writing a reply. `active` asks the host
 * and may hold the request open for `waitSeconds`; `current` turns false when
 * the user moved on, which ends the wait without touching the host's turn.
 */
export async function waitForHostTurn(options: {
  active: (waitSeconds: number) => Promise<boolean>
  current: () => boolean
  delay?: (ms: number) => Promise<void>
  maxFailures?: number
}): Promise<HostTurnOutcome> {
  const delay =
    options.delay ?? ((ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms)))
  const maxFailures = options.maxFailures ?? MAX_FAILURES
  let failures = 0
  for (;;) {
    if (!options.current()) return 'left'
    try {
      if (!(await options.active(POLL_WAIT_SECONDS))) {
        return options.current() ? 'finished' : 'left'
      }
      failures = 0
    } catch {
      failures += 1
      if (failures >= maxFailures) return 'unreachable'
      await delay(RETRY_DELAY_MS)
    }
  }
}

/**
 * The messages a host turn added under `parentId`: every stored message that
 * descends from it and was not known before the turn began. Empty when the
 * host saved nothing (the turn failed or was stopped).
 */
export function messagesAddedUnder(
  stored: Message[],
  parentId: string,
  knownIds: ReadonlySet<string>
): Message[] {
  const added: Message[] = []
  const reached = new Set([parentId])
  // Stored messages are listed oldest first, so parents precede children.
  for (const message of stored) {
    if (!message.parent_id || !reached.has(message.parent_id) || knownIds.has(message.id)) continue
    reached.add(message.id)
    added.push(message)
  }
  return added
}

/** The written answer among the messages a host saved for one turn. */
export function savedAnswer(saved: Message[]): Message | undefined {
  return [...saved].reverse().find(
    (message) =>
      message.role === 'assistant' &&
      !message.tool_calls?.length &&
      message.metadata?.generated_media_display !== true
  )
}
