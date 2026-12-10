/**
 * Memory helpers: recall rendering, client tool dispatch, and dreaming
 * proposal parsing. The API calls are stubbed; the pure logic under test is
 * the context budget, the proposal extraction, and the safety filters.
 */

import { beforeEach, describe, expect, it, vi } from 'vitest'

import type { Memory } from './types'

const daemon = vi.hoisted(() => ({
  created: [] as Array<Record<string, unknown>>,
  updated: [] as Array<{ id: string; patch: Record<string, unknown> }>,
  deleted: [] as string[],
  memories: [] as Memory[],
  search: undefined as ((query: string) => Memory[]) | undefined,
  stream: {
    responseText: ''
  }
}))

vi.mock('./api', () => ({
  createMemory: vi.fn(async (input: Record<string, unknown>) => {
    daemon.created.push(input)
    return { id: `m-${daemon.created.length}`, text: String(input.text), kind: 'fact', pinned: false, tags: [], source_conversation_id: null, source_message_id: null, created_at: '', updated_at: '' }
  }),
  updateMemory: vi.fn(async (id: string, patch: Record<string, unknown>) => {
    daemon.updated.push({ id, patch })
    return { id, text: String(patch.text), kind: 'fact', pinned: false, tags: [], created_at: '', updated_at: '' }
  }),
  deleteMemory: vi.fn(async (id: string) => {
    daemon.deleted.push(id)
    return { deleted: true }
  }),
  listMemories: vi.fn(async (query?: string) =>
    daemon.search && query ? daemon.search(query) : daemon.memories
  ),
  streamCompletion: vi.fn(async () => ({
    responseText: daemon.stream.responseText,
    reasoningText: '',
    toolRecords: [],
    clientToolCalls: [],
    transcript: [],
    generationStats: null
  }))
}))

import {
  buildMemoryContext,
  DEFAULT_DREAM_PROMPT,
  dream,
  extractDreamProposal,
  formatDay,
  loadRelevantMemories,
  normalizeDreamProposal,
  renderDreamInput
} from './memory'
import { listMemories } from './api'

function memory(id: string, text: string, pinned = false): Memory {
  return {
    id,
    text,
    kind: 'fact',
    pinned,
    tags: [],
    created_at: '2026-01-05 09:00:00',
    updated_at: '2026-07-20 14:30:00',
  }
}

describe('buildMemoryContext', () => {
  it('returns null for an empty store', () => {
    expect(buildMemoryContext([], 1000)).toBeNull()
  })

  it('stops when the character budget is exhausted', () => {
    const memories = [
      memory('1', 'a'.repeat(100)),
      memory('2', 'b'.repeat(100)),
      memory('3', 'c'.repeat(100))
    ]
    const context = buildMemoryContext(memories, 260)
    expect(context).not.toBeNull()
    expect(context).toContain('aaa')
    expect(context).toContain('bbb')
    expect(context).not.toContain('ccc')
  })

  it('states today and each memory\'s update date', () => {
    const context = buildMemoryContext([memory('1', 'User likes dark mode.')], 2000)
    expect(context).toContain('today is ')
    expect(context).toContain('(updated 2026-07-20)')
    expect(context).toContain('and update them when the user corrects one')
  })

  it('omits update instructions when the model lacks tool support', () => {
    const context = buildMemoryContext([memory('1', 'User likes dark mode.')], 2000, false)
    expect(context).toContain('Use them when they are relevant.')
    expect(context).not.toContain('update them when the user corrects one')
  })
})

describe('formatDay', () => {
  it('normalizes SQLite and ISO timestamps', () => {
    expect(formatDay('2026-07-20 14:30:00')).toBe('2026-07-20')
    expect(formatDay('2026-07-20T14:30:00.000Z')).toBe('2026-07-20')
    expect(formatDay(new Date('2026-07-20T00:00:00Z'))).toBe('2026-07-20')
    expect(formatDay('')).toBe('unknown')
  })
})

describe('renderDreamInput', () => {
  it('shows today, memory dates, and conversation dates', () => {
    const input = renderDreamInput(
      [memory('m1', 'User prefers tea.')],
      [{ id: 'c1', title: 'Tea talk', summary: 'Discussed brewing.', updated_at: '2026-07-19 10:00:00' }],
      new Date('2026-08-05T00:00:00Z')
    )
    expect(input).toContain('TODAY: 2026-08-05')
    expect(input).toContain('[id: m1] [created: 2026-01-05] [updated: 2026-07-20] User prefers tea.')
    expect(input).toContain('Tea talk (2026-07-19)')
  })
})

describe('dream proposal parsing', () => {
  it('extracts a JSON object from prose and markdown fences', () => {
    const raw = 'Here you go:\n```json\n{"new_memories":[{"text":"User prefers tea."}]}\n```\nDone.'
    expect(extractDreamProposal(raw)).toEqual({ new_memories: [{ text: 'User prefers tea.' }] })
  })

  it('returns null when no JSON is present', () => {
    expect(extractDreamProposal('no json here')).toBeNull()
  })

  it('strips think, thought, and <|thought|> blocks (including unclosed) before extracting JSON', () => {
    expect(
      extractDreamProposal(
        '<think>consider {"new_memories":[{"text":"draft"}]}</think>\n{"new_memories":[],"updates":[],"deletes":[]}'
      )
    ).toEqual({ new_memories: [], updates: [], deletes: [] })

    expect(
      extractDreamProposal(
        '<thought>reasoning {"fake":true}</thought>{"new_memories":[{"text":"Uses Vim."}]}'
      )
    ).toEqual({ new_memories: [{ text: 'Uses Vim.' }] })

    expect(
      extractDreamProposal(
        '<|thought|>internal {"fake":true}</|thought|>{"deletes":["m1"]}'
      )
    ).toEqual({ deletes: ['m1'] })

    expect(extractDreamProposal('<think>{"new_memories":[{"text":"unclosed"}]}')).toBeNull()
    expect(
      extractDreamProposal('{"new_memories":[]}<think>trailing unclosed thoughts')
    ).toEqual({ new_memories: [] })
  })

  it('drops updates and deletes that target unknown or pinned memories', () => {
    const current = [memory('keep', 'Keep this.', true), memory('drop', 'Old fact.')]
    const proposal = {
      new_memories: [{ text: ' New fact. ' }, { text: '' }],
      updates: [
        { id: 'keep', text: 'rewritten pinned' },
        { id: 'drop', text: 'rewritten' },
        { id: 'missing', text: 'nowhere' }
      ],
      deletes: ['keep', 'drop', 'missing', 'drop']
    }
    const normalized = normalizeDreamProposal(proposal, current)
    expect(normalized).not.toBeNull()
    expect(normalized?.new_memories).toEqual([{ text: 'New fact.', tags: undefined }])
    expect(normalized?.updates).toEqual([{ id: 'drop', text: 'rewritten' }])
    expect(normalized?.deletes).toEqual(['drop'])
  })

  it('returns null when nothing survives validation', () => {
    const current = [memory('only', 'Only memory.', true)]
    const proposal = {
      new_memories: [],
      updates: [{ id: 'only', text: 'nope' }],
      deletes: ['only']
    }
    expect(normalizeDreamProposal(proposal, current)).toBeNull()
  })
})

describe('dream pass', () => {
  beforeEach(() => {
    daemon.created = []
    daemon.updated = []
    daemon.deleted = []
    daemon.memories = [memory('1', 'User likes dark mode.')]
  })

  it('default prompt uses empty arrays for no-op and avoids stale examples or placeholders', () => {
    expect(DEFAULT_DREAM_PROMPT).toContain('{"new_memories": [], "updates": [], "deletes": []}')
    expect(DEFAULT_DREAM_PROMPT).toContain('current saved memories')
    expect(DEFAULT_DREAM_PROMPT).toContain('agent outcomes')
    expect(DEFAULT_DREAM_PROMPT).not.toContain('As of June 2026')
    expect(DEFAULT_DREAM_PROMPT).not.toContain('"existing-id"')
    expect(DEFAULT_DREAM_PROMPT).not.toContain('"rewritten sentence"')
  })

  it('disables reasoning when requesting a dream consolidation', async () => {
    let capturedOptions: Record<string, unknown> | undefined
    const { streamCompletion } = await import('./api')
    ;(streamCompletion as unknown as ReturnType<typeof vi.fn>).mockImplementation(
      async (
        _messages: unknown,
        _model: unknown,
        _signal: unknown,
        _onToken: unknown,
        options?: Record<string, unknown>
      ) => {
        capturedOptions = options
        return {
          responseText: '{"new_memories": [], "updates": [], "deletes": []}',
          reasoningText: '',
          toolRecords: [],
          clientToolCalls: [],
          transcript: [],
          generationStats: null
        }
      }
    )
    await dream({
      model: 'model-a',
      signal: new AbortController().signal,
      memories: daemon.memories,
      conversations: []
    })
    expect(capturedOptions?.enableReasoning).toBe(false)
    expect(capturedOptions?.toolChoice).toBe('none')
  })

  it('uses a custom prompt when provided', async () => {
    let systemContent = ''
    const { streamCompletion } = await import('./api')
    ;(streamCompletion as unknown as ReturnType<typeof vi.fn>).mockImplementation(
      async (messages: Array<{ role: string; content: string }>) => {
        systemContent = messages.find((message) => message.role === 'system')?.content ?? ''
        return { responseText: '{"nop": true}', reasoningText: '', toolRecords: [], clientToolCalls: [], transcript: [], generationStats: null }
      }
    )
    const result = await dream({
      model: 'model-a',
      signal: new AbortController().signal,
      memories: daemon.memories,
      conversations: [],
      prompt: 'Custom dream prompt.'
    })
    expect(systemContent).toBe('Custom dream prompt.')
    expect(result).toEqual({ created: 0, updated: 0, deleted: 0 })
    expect(daemon.created).toHaveLength(0)
  })

  it('applies nothing when the model replies with a no-op', async () => {
    const { streamCompletion } = await import('./api')
    ;(streamCompletion as unknown as ReturnType<typeof vi.fn>).mockResolvedValue({
      responseText: '{"nop": true}',
      reasoningText: '',
      toolRecords: [],
      clientToolCalls: [],
      transcript: [],
      generationStats: null
    })
    const result = await dream({
      model: 'model-a',
      signal: new AbortController().signal,
      memories: daemon.memories,
      conversations: []
    })
    expect(result).toEqual({ created: 0, updated: 0, deleted: 0 })
    expect(daemon.created).toHaveLength(0)
    expect(daemon.updated).toHaveLength(0)
    expect(daemon.deleted).toHaveLength(0)
  })

  it('fails silently instead of throwing when consolidation is unparseable', async () => {
    const { streamCompletion } = await import('./api')
    ;(streamCompletion as unknown as ReturnType<typeof vi.fn>).mockResolvedValue({
      responseText: 'I have no idea what to return here.',
      reasoningText: '',
      toolRecords: [],
      clientToolCalls: [],
      transcript: [],
      generationStats: null
    })
    await expect(
      dream({
        model: 'model-a',
        signal: new AbortController().signal,
        memories: daemon.memories,
        conversations: []
      })
    ).resolves.toEqual({ created: 0, updated: 0, deleted: 0 })
    expect(daemon.created).toHaveLength(0)
  })

  it('applies a valid proposal end to end', async () => {
    const { streamCompletion } = await import('./api')
    ;(streamCompletion as unknown as ReturnType<typeof vi.fn>).mockResolvedValue({
      responseText: JSON.stringify({
        new_memories: [{ text: 'User prefers tea.' }],
        updates: [{ id: '1', text: 'User likes dark mode and tea.' }],
        deletes: []
      }),
      reasoningText: '',
      toolRecords: [],
      clientToolCalls: [],
      transcript: [],
      generationStats: null
    })
    const result = await dream({
      model: 'model-a',
      signal: new AbortController().signal,
      memories: daemon.memories,
      conversations: []
    })
    expect(result).toEqual({ created: 1, updated: 1, deleted: 0 })
    expect(daemon.created[0]).toMatchObject({ text: 'User prefers tea.', kind: 'summary' })
    expect(daemon.updated[0]).toEqual({ id: '1', patch: { text: 'User likes dark mode and tea.' } })
  })
})

describe('loadRelevantMemories', () => {
  it('falls back to recent memories when the prompt matches nothing, bounded to count', async () => {
    daemon.memories = [memory('1', 'User likes tea.'), memory('2', 'User lives in Oslo.'), memory('3', 'x')]
    // The daemon matches the whole query as one substring, so a sentence finds nothing.
    daemon.search = () => []
    try {
      const recalled = await loadRelevantMemories('What should I drink this morning?', 2)
      expect(recalled.map((entry) => entry.id)).toEqual(['1', '2'])
      // The daemon defaults to 50 rows; ask for the configured count instead.
      expect(vi.mocked(listMemories).mock.calls.at(-1)).toEqual([undefined, 2])
    } finally {
      daemon.search = undefined
    }
  })

  it('keeps keyword matches when there are some', async () => {
    daemon.memories = [memory('1', 'User likes tea.'), memory('2', 'User lives in Oslo.')]
    daemon.search = () => [memory('2', 'User lives in Oslo.')]
    try {
      const recalled = await loadRelevantMemories('Oslo', 5)
      expect(recalled.map((entry) => entry.id)).toEqual(['2'])
    } finally {
      daemon.search = undefined
    }
  })
})
