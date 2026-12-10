/**
 * Chat memory: recall injection and dreaming.
 *
 * The host owns the memory store and runs the model's `save_memory` and
 * `recall_memory` tools. This window decides which memories a turn starts
 * with, and asks the host for memory only outside incognito.
 */

import {
  createMemory,
  deleteMemory,
  listMemories,
  streamCompletion,
  updateMemory
} from './api'
import type { Memory, Message } from './types'

/**
 * Load the memories a chat turn should see: keyword search for the user's text
 * (recency-ordered when nothing matches), bounded to `count`.
 */
export async function loadRelevantMemories(
  query: string,
  count: number
): Promise<Memory[]> {
  if (count <= 0) return []
  try {
    const matches = query.trim() ? await listMemories(query, count) : []
    // The daemon matches the query as one substring, which a whole sentence
    // rarely is; without the fallback an ordinary turn would recall nothing.
    return (matches.length > 0 ? matches : await listMemories(undefined, count)).slice(0, count)
  } catch {
    return []
  }
}

/** Short day for a SQLite timestamp or JS date: `YYYY-MM-DD`. */
export function formatDay(value: string | Date): string {
  if (typeof value === 'string') {
    const match = /^(\d{4}-\d{2}-\d{2})/.exec(value.trim())
    if (match) return match[1]
  }
  if (value instanceof Date && !Number.isNaN(value.getTime())) {
    return value.toISOString().slice(0, 10)
  }
  return 'unknown'
}

function memoryDay(value: string | undefined): string {
  return value ? formatDay(value) : 'unknown'
}

/** Render a memory store into the system message a turn is prefixed with. */
export function buildMemoryContext(
  memories: Memory[],
  budgetChars: number,
  canUpdate = true
): string | null {
  if (memories.length === 0) return null
  const today = formatDay(new Date())
  const lines: string[] = []
  let used = 0
  for (const memory of memories) {
    const line = `- ${memory.text} (updated ${memoryDay(memory.updated_at)})`
    if (used + line.length + 1 > budgetChars) break
    lines.push(line)
    used += line.length + 1
  }
  if (lines.length === 0) return null
  return [
    `The user has a long-term memory of the following facts, drawn from past conversations (today is ${today}).`,
    canUpdate
      ? 'Use them when they are relevant, and update them when the user corrects one.'
      : 'Use them when they are relevant.',
    ...lines
  ].join('\n')
}

// --- Dreaming ---------------------------------------------------------------

export type DreamingMode = 'off' | 'auto' | 'ask'

export type DreamInputConversation = {
  id: string
  title: string
  summary?: string | null
  updated_at: string
}

export type DreamProposal = {
  new_memories: { text: string; tags?: string[] }[]
  updates: { id: string; text: string }[]
  deletes: string[]
}

export type DreamResult = {
  created: number
  updated: number
  deleted: number
}

export const DEFAULT_DREAM_PROMPT = `You are consolidating the user's long-term memory. Below are TODAY's date, the current saved memories with their created/updated dates, and recent conversation summaries and agent outcomes.

Return ONLY a single JSON object with these three arrays (no surrounding text or markdown):
{
  "new_memories": [],
  "updates": [],
  "deletes": []
}
- Each entry in "new_memories" is an object with "text" (one specific, self-contained sentence) and optional "tags" (array of short lowercase labels).
- Each entry in "updates" is an object with "id" (from CURRENT MEMORIES) and "text" (the rewritten sentence).
- Each entry in "deletes" is a memory id string from CURRENT MEMORIES.

Rules:
- Keep the store small and high-signal. Merge overlapping memories into one, delete duplicates and facts that recent conversations or agent outcomes contradict, and add durable new facts not already covered.
- Use TODAY and the [created]/[updated] dates on each memory to judge freshness: update memories that have been superseded, and delete memories that are clearly outdated or contradicted.
- When adding a time-sensitive memory, include the relevant date or timeframe based on TODAY.
- Do not invent facts that are not supported by the input.
- Do not touch memories marked [pinned].
- Every id in "updates" and "deletes" must appear in the CURRENT MEMORIES list.
- If nothing needs to change, return {"new_memories": [], "updates": [], "deletes": []}.`

export function renderDreamInput(
  memories: Memory[],
  conversations: DreamInputConversation[],
  now = new Date()
): string {
  const today = formatDay(now)
  const memoryLines = memories.length
    ? memories
        .map(
          (memory) =>
            `[id: ${memory.id}]${memory.pinned ? ' [pinned]' : ''} [created: ${memoryDay(
              memory.created_at
            )}] [updated: ${memoryDay(memory.updated_at)}] ${memory.text}`
        )
        .join('\n')
    : '(none)'
  const conversationLines = conversations.length
    ? conversations
        .map(
          (conversation) =>
            `- ${conversation.title} (${formatDay(conversation.updated_at)}): ${
              conversation.summary?.trim() || 'no summary'
            }`
        )
        .join('\n')
    : '(none)'
  return `TODAY: ${today}\n\nCURRENT MEMORIES:\n${memoryLines}\n\nRECENT CONVERSATIONS:\n${conversationLines}`
}

const THINK_BLOCK_RE =
  /<think>[\s\S]*?(?:<\/think>|$)|<thought>[\s\S]*?(?:<\/thought>|$)|<\|thought\|>[\s\S]*?(?:<\/\|thought\|>|<\|\/thought\|>|$)/gi

/** Pull the first balanced JSON object out of a model's reply. */
export function extractDreamProposal(raw: string): Record<string, unknown> | null {
  const cleaned = raw.replace(THINK_BLOCK_RE, '').trim()
  const start = cleaned.indexOf('{')
  const end = cleaned.lastIndexOf('}')
  if (start < 0 || end <= start) return null
  const candidate = cleaned.slice(start, end + 1)
  try {
    const parsed: unknown = JSON.parse(candidate)
    return typeof parsed === 'object' && parsed !== null
      ? (parsed as Record<string, unknown>)
      : null
  } catch {
    return null
  }
}

/** Validate a parsed proposal against the current store, dropping anything
 * that references an unknown id or a pinned memory. */
export function normalizeDreamProposal(
  proposal: Record<string, unknown>,
  current: Memory[]
): DreamProposal | null {
  const byId = new Map(current.map((memory) => [memory.id, memory]))
  const pinned = new Set(current.filter((memory) => memory.pinned).map((memory) => memory.id))
  const newMemories: { text: string; tags?: string[] }[] = []
  if (Array.isArray(proposal.new_memories)) {
    for (const entry of proposal.new_memories) {
      if (typeof entry !== 'object' || entry === null) continue
      const record = entry as Record<string, unknown>
      const text = typeof record.text === 'string' ? record.text.trim() : ''
      if (!text) continue
      const tags = Array.isArray(record.tags)
        ? record.tags.filter((tag): tag is string => typeof tag === 'string' && tag.trim().length > 0)
        : undefined
      newMemories.push({ text, tags: tags?.length ? tags : undefined })
    }
  }
  const updates: { id: string; text: string }[] = []
  if (Array.isArray(proposal.updates)) {
    for (const entry of proposal.updates) {
      if (typeof entry !== 'object' || entry === null) continue
      const record = entry as Record<string, unknown>
      const id = typeof record.id === 'string' ? record.id : ''
      const text = typeof record.text === 'string' ? record.text.trim() : ''
      if (!id || !text || !byId.has(id) || pinned.has(id)) continue
      updates.push({ id, text })
    }
  }
  const deletes: string[] = []
  if (Array.isArray(proposal.deletes)) {
    for (const id of proposal.deletes) {
      if (typeof id === 'string' && byId.has(id) && !pinned.has(id) && !deletes.includes(id)) {
        deletes.push(id)
      }
    }
  }
  if (newMemories.length === 0 && updates.length === 0 && deletes.length === 0) return null
  return { new_memories: newMemories, updates, deletes }
}

/**
 * Run one dreaming pass: ask the model to consolidate the memory store from
 * recent conversation summaries, then apply the proposal.
 */
export async function dream(options: {
  model: string
  signal: AbortSignal
  memories: Memory[]
  conversations: DreamInputConversation[]
  /** Custom system prompt for the consolidation pass. Defaults to
   * {@link DEFAULT_DREAM_PROMPT} when omitted or blank. */
  prompt?: string
  onPartial?: (delta: string) => void
  onLoad?: (event: { phase: string; message: string }) => void
}): Promise<DreamResult> {
  const userText = renderDreamInput(options.memories, options.conversations)
  const now = new Date().toISOString()
  const system: Message = {
    id: `dream-system-${crypto.randomUUID()}`,
    conversation_id: 'dreaming',
    parent_id: null,
    role: 'system',
    content: options.prompt?.trim() || DEFAULT_DREAM_PROMPT,
    model: null,
    created_at: now
  }
  const user: Message = {
    id: `dream-user-${crypto.randomUUID()}`,
    conversation_id: 'dreaming',
    parent_id: system.id,
    role: 'user',
    content: userText,
    model: null,
    created_at: now
  }
  const result = await streamCompletion(
    [system, user],
    options.model,
    options.signal,
    (token) => options.onPartial?.(token),
    {
      extraTools: [],
      toolChoice: 'none',
      enableReasoning: false,
      onLoad: options.onLoad
    }
  )
  const proposal = extractDreamProposal(result.responseText)
  if (!proposal) {
    // Failing here would make a dreaming pass look like a broken generation.
    // The pass is housekeeping: if the model would not say what changed, change
    // nothing and stay quiet about it.
    console.warn(
      'Dreaming: the model did not return a parseable consolidation; nothing was changed.'
    )
    return { created: 0, updated: 0, deleted: 0 }
  }
  // The model can answer "nothing to do" with an explicit no-op rather than
  // an object that happens to be empty.
  if (proposal.nop === true) {
    return { created: 0, updated: 0, deleted: 0 }
  }
  const normalized = normalizeDreamProposal(proposal, options.memories)
  if (!normalized) {
    return { created: 0, updated: 0, deleted: 0 }
  }
  let created = 0
  let updated = 0
  let deleted = 0
  for (const memory of normalized.new_memories) {
    await createMemory({ text: memory.text, tags: memory.tags, kind: 'summary' })
    created += 1
  }
  for (const update of normalized.updates) {
    await updateMemory(update.id, { text: update.text })
    updated += 1
  }
  for (const id of normalized.deletes) {
    await deleteMemory(id)
    deleted += 1
  }
  return { created, updated, deleted }
}
