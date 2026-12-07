import type { Message } from './types'

/** Sentinel tip indicating the user rewound before the root message to branch from turn 1. */
export const ROOT_TIP = '__brazier_root_tip__'

export function refreshedMessageTip(
  messages: Message[],
  current: string | null,
  previousLast: string | undefined
): string | null {
  if (current === ROOT_TIP || (current && current !== previousLast && messages.some((message) => message.id === current))) {
    return current
  }
  return messages.at(-1)?.id ?? null
}

/**
 * The messages read from the host, plus those already on screen that the read
 * was too early to include: a turn that started while it was under way has
 * added its own.
 */
export function withUnreadMessages(read: Message[], shown: Message[], conversationId: string): Message[] {
  const ids = new Set(read.map((message) => message.id))
  const unread = shown.filter(
    (message) => message.conversation_id === conversationId && !ids.has(message.id)
  )
  return unread.length > 0 ? [...read, ...unread] : read
}

export function messageChain(messages: Message[], tipId?: string | null): Message[] {
  if (messages.length === 0 || tipId === ROOT_TIP) return []
  const byId = new Map(messages.map((message) => [message.id, message]))
  let cursor = (tipId && byId.get(tipId)) || messages.at(-1)
  const result: Message[] = []
  const seen = new Set<string>()
  while (cursor && !seen.has(cursor.id)) {
    seen.add(cursor.id)
    result.push(cursor)
    cursor = cursor.parent_id ? byId.get(cursor.parent_id) : undefined
  }
  return result.reverse()
}

export function childCounts(messages: Message[]): Map<string, number> {
  const counts = new Map<string, number>()
  for (const message of messages) {
    if (message.parent_id) counts.set(message.parent_id, (counts.get(message.parent_id) ?? 0) + 1)
  }
  return counts
}

/** The ordered alternatives to one message, including the message itself. */
export function branchSiblings(messages: Message[], messageId: string): Message[] {
  const message = messages.find((candidate) => candidate.id === messageId)
  if (!message) return []
  if (message.parent_id === null) {
    return messages.filter(
      (candidate) => candidate.parent_id === null && candidate.role === message.role
    )
  }
  return messages.filter((candidate) => candidate.parent_id === message.parent_id)
}
