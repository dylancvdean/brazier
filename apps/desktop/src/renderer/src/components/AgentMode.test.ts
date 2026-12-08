import { describe, expect, it } from 'vitest'
import { buildTranscriptRows } from './AgentMode'

describe('Agent transcript chronology', () => {
  it('orders restored SQLite tool timestamps and ISO messages by the same UTC clock', () => {
    const rows = buildTranscriptRows([
      { role: 'user', text: 'Question', timestamp: '2026-12-01T00:00:00.500Z' },
      { role: 'assistant', text: 'Answer', timestamp: '2026-12-01T00:00:02.500Z' }
    ], [{
      toolCallId: 'call',
      tool: 'read',
      args: {},
      environment: 'sandbox',
      status: 'completed',
      timestamp: '2026-12-01 00:00:01'
    }])
    expect(rows.map((row) => row.kind === 'message' ? row.message.role : row.kind))
      .toEqual(['user', 'tool', 'assistant'])
  })
})
