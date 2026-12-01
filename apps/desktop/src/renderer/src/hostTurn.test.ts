import { describe, expect, it } from 'vitest'

import { messagesAddedUnder, savedAnswer, waitForHostTurn } from './hostTurn'
import type { Message } from './types'

function message(id: string, parent: string | null, overrides: Partial<Message> = {}): Message {
  return {
    id,
    conversation_id: 'conversation-1',
    parent_id: parent,
    role: 'assistant',
    content: id,
    model: null,
    created_at: '2026-11-30T00:00:00Z',
    ...overrides
  }
}

describe('waitForHostTurn', () => {
  it('waits until the host stops writing', async () => {
    const answers = [true, true, false]
    const waits: number[] = []
    const outcome = await waitForHostTurn({
      active: async (seconds) => {
        waits.push(seconds)
        return answers.shift() ?? false
      },
      current: () => true
    })
    expect(outcome).toBe('finished')
    expect(waits).toHaveLength(3)
    expect(waits.every((seconds) => seconds > 0)).toBe(true)
  })

  it('stops waiting when the user moves on, leaving the host turn alone', async () => {
    let current = true
    let asked = 0
    const outcome = await waitForHostTurn({
      active: async () => {
        asked += 1
        current = false
        return true
      },
      current: () => current
    })
    expect(outcome).toBe('left')
    expect(asked).toBe(1)
  })

  it('rides out a dropped connection and resumes when the host answers again', async () => {
    const script: Array<boolean | Error> = [new Error('offline'), new Error('offline'), true, false]
    const delays: number[] = []
    const outcome = await waitForHostTurn({
      active: async () => {
        const next = script.shift()
        if (next instanceof Error) throw next
        return next ?? false
      },
      current: () => true,
      delay: async (ms) => {
        delays.push(ms)
      }
    })
    expect(outcome).toBe('finished')
    expect(delays).toHaveLength(2)
  })

  it('gives up on a host that stays unreachable', async () => {
    let asked = 0
    const outcome = await waitForHostTurn({
      active: async () => {
        asked += 1
        throw new Error('offline')
      },
      current: () => true,
      delay: async () => {},
      maxFailures: 3
    })
    expect(outcome).toBe('unreachable')
    expect(asked).toBe(3)
  })
})

describe('messagesAddedUnder', () => {
  it('finds the reply the host saved under the user message', () => {
    const stored = [
      message('user', null, { role: 'user' }),
      message('older-branch', 'user'),
      message('call', 'user', { tool_calls: [{}] }),
      message('tool', 'call', { role: 'tool' }),
      message('answer', 'tool'),
      message('elsewhere', 'other')
    ]
    const added = messagesAddedUnder(stored, 'user', new Set(['user', 'older-branch']))
    expect(added.map((entry) => entry.id)).toEqual(['call', 'tool', 'answer'])
  })

  it('is empty when the host saved nothing', () => {
    const stored = [message('user', null, { role: 'user' }), message('older-branch', 'user')]
    expect(messagesAddedUnder(stored, 'user', new Set(['user', 'older-branch']))).toEqual([])
  })
})

describe('savedAnswer', () => {
  it('picks the written answer, not a tool round or generated media', () => {
    const saved = [
      message('call', 'user', { tool_calls: [{}] }),
      message('tool', 'call', { role: 'tool' }),
      message('answer', 'tool'),
      message('media', 'answer', { metadata: { generated_media_display: true } })
    ]
    expect(savedAnswer(saved)?.id).toBe('answer')
    expect(savedAnswer(saved.slice(0, 2))).toBeUndefined()
  })
})
