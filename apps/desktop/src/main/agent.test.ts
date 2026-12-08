import { describe, expect, it, vi } from 'vitest'
import type { WorkerMessage } from '../agent/daemonProtocol'

vi.mock('electron', () => ({
  BrowserWindow: { getAllWindows: () => [] },
  ipcMain: { handle: vi.fn() }
}))

import { AgentSupervisor } from './agent'

const sessionId = 'session'
const runId = 'run'
const base = '/api/v1/agent/sessions/session'
const event = (type: string, sequence: number, fields: Record<string, unknown> = {}): string =>
  'data: ' + JSON.stringify({
    type, sessionId, runId, sequence, timestamp: '2026-12-01T00:00:00Z', ...fields
  }) + '\n\n'

function connect(http: typeof fetch): { agent: AgentSupervisor; messages: WorkerMessage[] } {
  const agent = new AgentSupervisor({ fetch: http })
  agent.setConnection({ address: 'http://localhost:1234', apiKey: 'test-key' })
  const messages: WorkerMessage[] = []
  agent.onEvent((message) => messages.push(message))
  return { agent, messages }
}

describe('Electron agent daemon bridge', () => {
  it('submits the supplied run ID and reconnects without replaying applied events', async () => {
    let attempts = 0
    const http: typeof fetch = async (input, init) => {
      const path = new URL(String(input)).pathname
      const headers = new Headers(init?.headers)
      expect(headers.get('Authorization')).toBe('Bearer test-key')
      if (path === base + '/runs') {
        expect(init?.method).toBe('POST')
        expect(JSON.parse(String(init?.body))).toEqual({ runId, text: 'Hello' })
        return Response.json({ id: runId, status: 'running' }, { status: 202 })
      }
      expect(path).toBe(base + '/runs/run/events')
      if (++attempts === 1) {
        expect(headers.get('Last-Event-ID')).toBe('0')
        return new Response(event('run-started', 1))
      }
      expect(headers.get('Last-Event-ID')).toBe('1')
      return new Response(event('run-started', 1) +
        event('text-delta', 2, { delta: 'Hello', channel: 'text' }) +
        event('run-completed', 3, {
          summary: { text: 'Done' },
          message: { role: 'assistant', text: 'Hello', timestamp: '2026-12-01T00:00:00Z' }
        }))
    }
    const { agent, messages } = connect(http)
    await agent.invoke({ type: 'run', sessionId, input: { runId, text: 'Hello' } })
    expect(messages.map((message) => message.type === 'event' && message.event.type))
      .toEqual(['run-started', 'text-delta', 'message-committed', 'run-completed'])
    expect(messages[2]?.event).toMatchObject({
      runId,
      message: { role: 'assistant', text: 'Hello', timestamp: '2026-12-01T00:00:00Z' }
    })
    expect(attempts).toBe(2)
  })

  it('sets up pinned split inference and maps compaction to the existing renderer event', async () => {
    const state = { compactedAt: '2026-12-01T00:00:00Z', removedMessages: 3, summary: 'Summary' }
    let saved: string | undefined
    const http: typeof fetch = async (input, init) => {
      const url = new URL(String(input))
      expect(url.origin).toBe('http://localhost:1234')
      if (url.pathname === '/api/v1/remote/connections') {
        expect(init?.method).toBe('PUT')
        const body = JSON.parse(String(init?.body))
        expect(body).toMatchObject({
          base_url: 'https://inference.example', api_key: 'test-inference-key',
          certificate_sha256: 'a'.repeat(64), enabled: true
        })
        saved = body.id
        return Response.json({})
      }
      if (url.pathname === base + '/compact') {
        expect(saved).toMatch(/^desktop-agent-/)
        expect(JSON.parse(String(init?.body))).toEqual({ inferenceConnection: saved })
        return Response.json({ id: runId, status: 'running' })
      }
      expect(url.pathname).toBe(base + '/runs/run/events')
      return new Response(event('run-started', 1) +
        event('compacted', 2, { state, keptMessages: [] }) + event('run-completed', 3))
    }
    const { agent, messages } = connect(http)
    agent.setConnection({
      address: 'http://localhost:1234', apiKey: 'test-key',
      inference: {
        address: 'https://inference.example', apiKey: 'test-inference-key', certificateSha256: 'a'.repeat(64)
      }
    })
    await expect(agent.invoke({ type: 'compact', sessionId })).resolves.toEqual(state)
    expect(messages.map((message) => message.type === 'event' && message.event.type))
      .toEqual(['compacted'])
  })

  it('cancels the daemon run even when cancel is requested just after start', async () => {
    let controller: ReadableStreamDefaultController<Uint8Array>
    const stream = new ReadableStream<Uint8Array>({ start: (value) => { controller = value } })
    const http: typeof fetch = async (input, init) => {
      const path = new URL(String(input)).pathname
      if (path === base + '/runs') return Response.json({ id: runId, status: 'running' })
      if (path === base + '/runs/run/events') return new Response(stream)
      expect(path).toBe(base + '/runs/run/cancel')
      expect(init?.method).toBe('POST')
      controller.enqueue(new TextEncoder().encode(event('run-cancelled', 1)))
      controller.close()
      return Response.json({ id: runId, status: 'running' })
    }
    const { agent, messages } = connect(http)
    const finished = agent.invoke({ type: 'run', sessionId, input: { runId, text: 'Hello' } })
    await expect(agent.invoke({ type: 'cancel', sessionId })).resolves.toEqual({ cancelled: true })
    await finished
    expect(messages.map((message) => message.type === 'event' && message.event.type))
      .toEqual(['run-cancelled'])
  })

  it('starts a fresh turn after an interruption without resuming the old run', async () => {
    let posts = 0
    let released = false
    const http: typeof fetch = async (input, init) => {
      const path = new URL(String(input)).pathname
      if (path === base + '/runs' && init?.method === 'POST') {
        if (++posts === 1) return new Response(null, { status: 409 })
        expect(released).toBe(true)
        return Response.json({ id: runId, status: 'running' })
      }
      if (path === base + '/runs') return Response.json({ data: [{ id: 'previous', status: 'interrupted' }] })
      if (path === base + '/runs/previous/cancel') {
        released = init?.method === 'POST'
        return Response.json({ id: 'previous', status: 'cancelled' })
      }
      expect(path).toBe(base + '/runs/run/events')
      return new Response(event('run-completed', 1, { summary: { text: 'Done' } }))
    }
    const { agent } = connect(http)
    await agent.invoke({ type: 'run', sessionId, input: { runId, text: 'Hello' } })
    expect(posts).toBe(2)
  })
})
