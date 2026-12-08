import { createHash, randomUUID } from 'node:crypto'
import { setTimeout as delay } from 'node:timers/promises'
import { BrowserWindow, ipcMain, type IpcMainInvokeEvent } from 'electron'

import {
  AGENT_IPC,
  type WorkerCommandInput,
  type WorkerConnection,
  type WorkerMessage
} from '../agent/daemonProtocol'
import type { AgentCompactionState, AgentEvent, AgentMessage, AgentSubagentStartedEvent } from '../agent/core/types'
import { routedFetch } from '../agent/certificateFetch'
import { readSseData } from '../renderer/src/sse'

type Run = { id: string; status: string }
type StreamEvent = AgentEvent | (Extract<AgentEvent, { type: 'run-completed' }> & {
  message?: AgentMessage
}) | {
  type: 'run-interrupted' | 'run-resumed' | 'run-checkpoint'
  runId: string
  sessionId: string
  timestamp: string
  sequence: number
}
type Child = AgentSubagentStartedEvent & { childRunId: string }
type Active = {
  connection: WorkerConnection
  controller: AbortController
  started: Promise<Run>
  finished?: Promise<AgentCompactionState | undefined>
}

const live = (run: Run): boolean => ['running', 'awaiting-approval'].includes(run.status)
const sessionPath = (id: string): string => '/api/v1/agent/sessions/' + encodeURIComponent(id)
const runPath = (sessionId: string, runId: string): string =>
  sessionPath(sessionId) + '/runs/' + encodeURIComponent(runId)

class AgentHttpError extends Error {
  constructor(readonly status: number, message: string) {
    super(message)
  }
}

export class AgentSupervisor {
  private connection?: WorkerConnection
  private connectionProblem?: string
  private readonly active = new Map<string, Active>()
  private readonly listeners = new Set<(message: WorkerMessage) => void>()
  private inferenceSetup?: Promise<string>

  constructor(private readonly options: { fetch?: typeof fetch } = {}) {}

  setConnection(connection: WorkerConnection): void {
    if (JSON.stringify(this.connection) === JSON.stringify(connection)) return
    this.disconnect()
    this.connection = connection
    this.connectionProblem = undefined
  }

  clearConnection(reason: string): void {
    this.disconnect()
    this.connection = undefined
    this.connectionProblem = reason
  }

  private disconnect(): void {
    for (const active of this.active.values()) active.controller.abort()
    this.active.clear()
    this.inferenceSetup = undefined
  }

  async shutdown(): Promise<void> {
    this.clearConnection('The agent daemon connection was closed.')
  }

  onEvent(listener: (message: WorkerMessage) => void): () => void {
    this.listeners.add(listener)
    return () => this.listeners.delete(listener)
  }

  private emit(event: AgentEvent): void {
    const message = { type: 'event', sessionId: event.sessionId, event } as const
    for (const listener of this.listeners) listener(message)
    this.broadcast(AGENT_IPC.event, message)
  }

  private broadcast(channel: string, payload: unknown): void {
    for (const window of BrowserWindow.getAllWindows()) {
      if (!window.isDestroyed()) window.webContents.send(channel, payload)
    }
  }

  private requireConnection(): WorkerConnection {
    if (!this.connection) {
      throw new Error(this.connectionProblem ?? 'The agent daemon is unavailable.')
    }
    return this.connection
  }

  private async request(connection: WorkerConnection, path: string, init: RequestInit = {}): Promise<Response> {
    const smartFetch = this.options.fetch ?? routedFetch(fetch, () => [connection])
    const headers = new Headers(init.headers)
    if (connection.apiKey) headers.set('Authorization', 'Bearer ' + connection.apiKey)
    if (init.body !== undefined) headers.set('Content-Type', 'application/json')
    const response = await smartFetch(connection.address.replace(/\/+$/, '') + path, {
      ...init, headers, redirect: 'error',
      signal: init.signal ?? AbortSignal.timeout(30_000)
    })
    if (!response.ok) {
      const body = await response.json().catch(() => undefined)
      throw new AgentHttpError(response.status,
        body?.error?.message ?? 'Agent daemon request failed (HTTP ' + response.status + ').')
    }
    return response
  }

  private async json<T>(connection: WorkerConnection, path: string, init?: RequestInit): Promise<T> {
    return (await this.request(connection, path, init)).json() as Promise<T>
  }

  private inference(connection: WorkerConnection): Promise<string | undefined> {
    if (!connection.inference) return Promise.resolve(undefined)
    if (this.inferenceSetup && connection === this.connection) return this.inferenceSetup
    const inference = connection.inference
    const id = 'desktop-agent-' + createHash('sha256').update(inference.address).digest('hex').slice(0, 32)
    const setup = this.json(connection, '/api/v1/remote/connections', {
      method: 'PUT',
      body: JSON.stringify({
        id, label: 'Desktop Agent inference',
        base_url: inference.address, api_key: inference.apiKey ?? '',
        certificate_sha256: inference.certificateSha256 ?? '',
        enabled: true
      })
    }).then(() => id)
    if (connection === this.connection) this.inferenceSetup = setup
    void setup.catch(() => {
      if (this.inferenceSetup === setup) this.inferenceSetup = undefined
    })
    return setup
  }

  async warmup(): Promise<void> {
    await this.json(this.requireConnection(), '/api/v1/agent/tools')
  }

  private async follow(
    active: Active, sessionId: string, run: Run, apply: (event: StreamEvent) => boolean
  ): Promise<void> {
    const path = runPath(sessionId, run.id)
    const signal = active.controller.signal
    let sequence = 0
    let attempts = 0
    while (!signal.aborted) {
      try {
        const response = await this.request(active.connection, path + '/events', {
          headers: { Accept: 'text/event-stream', 'Last-Event-ID': String(sequence) }, signal
        })
        if (!response.body) throw new Error('The agent daemon returned an empty event stream.')
        for await (const data of readSseData(response.body, { signal })) {
          const event = JSON.parse(data) as StreamEvent
          if (event.sessionId !== sessionId || event.runId !== run.id ||
              !Number.isSafeInteger(event.sequence) || event.sequence <= sequence) continue
          const done = apply(event)
          sequence = event.sequence
          attempts = 0
          if (done || signal.aborted) return
        }
        if (signal.aborted) return
        throw new Error('The agent run stream closed before a terminal event.')
      } catch (error) {
        if (signal.aborted) return
        if (++attempts >= 5) throw error
      }
      await delay(250, undefined, { signal }).catch(() => undefined)
    }
  }

  private async consume(
    active: Active, sessionId: string, mode: 'run' | 'compact' | 'reattach'
  ): Promise<AgentCompactionState | undefined> {
    const run = await active.started
    const children = new Map<string, Child>()
    let compaction: AgentCompactionState | undefined
    try {
      await this.follow(active, sessionId, run, (event) => {
        switch (event.type) {
          case 'subagent-started': {
            const child = event as Child
            children.set(child.childSessionId, child)
            this.emit(child)
            if (typeof child.childRunId === 'string') {
              void this.follow(active, child.childSessionId, { id: child.childRunId, status: 'running' },
                (nested) => this.childEvent(child, nested)
              ).catch(() => undefined)
            }
            break
          }
          case 'subagent-completed':
            this.emit({ ...event, model: children.get(event.childSessionId)?.model ?? event.model })
            break
          case 'run-checkpoint':
          case 'run-resumed':
            break
          case 'run-interrupted':
            this.emit({ ...event, type: 'run-failed', error: 'The agent daemon interrupted this run.' })
            return true
          case 'run-started':
            if (mode !== 'compact') this.emit(event)
            break
          case 'compacted':
            compaction = event.state
            this.emit(event)
            break
          case 'run-completed':
            if (mode !== 'compact') {
              if ('message' in event && event.message) {
                this.emit({ ...event, type: 'message-committed', message: event.message })
              }
              this.emit(event)
            }
            return true
          case 'run-cancelled':
            if (mode !== 'compact') this.emit(event)
            return true
          case 'run-failed':
            this.emit(event)
            return true
          default:
            this.emit(event)
        }
        return false
      })
    } catch (error) {
      if (mode === 'reattach') {
        this.emit({
          type: 'run-failed', sessionId, runId: run.id, sequence: Number.MAX_SAFE_INTEGER,
          timestamp: new Date().toISOString(),
          error: error instanceof Error ? error.message : String(error)
        })
      }
      throw error
    }
    return compaction
  }

  private childEvent(child: Child, event: StreamEvent): boolean {
    const base = { sessionId: child.sessionId, runId: child.runId, timestamp: event.timestamp, sequence: event.sequence }
    if (event.type === 'approval-required' || event.type === 'approval-reviewed' || event.type === 'approval-resolved') {
      this.emit({ ...event, ...base, toolCallId: child.childSessionId + ':' + event.toolCallId })
    }
    const progress = {
      ...base, type: 'subagent-progress' as const,
      toolCallId: child.toolCallId, childSessionId: child.childSessionId
    }
    switch (event.type) {
      case 'tool-started':
        this.emit({ ...progress, activity: {
          id: event.toolCallId, tool: event.tool, args: event.args,
          status: 'running', environment: event.environment
        } })
        break
      case 'tool-completed':
      case 'tool-failed':
        this.emit({ ...progress, activity: {
          id: event.toolCallId, tool: event.tool, environment: event.environment,
          status: event.type === 'tool-completed' ? 'completed' : event.denied ? 'denied' : 'failed',
          detail: (event.type === 'tool-completed' ? event.output : event.error).slice(0, 500)
        } })
        break
      case 'approval-required':
        this.emit({ ...progress, activity: {
          id: event.toolCallId, tool: event.approval.tool, status: 'awaiting-approval',
          args: event.approval.arguments, detail: event.approval.summary,
          environment: event.approval.environment
        } })
        break
    }
    return ['run-completed', 'run-cancelled', 'run-failed', 'run-interrupted'].includes(event.type)
  }

  private async track(
    connection: WorkerConnection, sessionId: string, started: Promise<Run>,
    mode: 'run' | 'compact' | 'reattach'
  ): Promise<AgentCompactionState | undefined> {
    const active: Active = { connection, started, controller: new AbortController() }
    this.active.set(sessionId, active)
    active.finished = this.consume(active, sessionId, mode)
    try {
      return await active.finished
    } finally {
      active.controller.abort()
      if (this.active.get(sessionId) === active) {
        this.active.delete(sessionId)
      }
    }
  }

  async invoke(command: WorkerCommandInput): Promise<unknown> {
    if (typeof command.sessionId !== 'string' || !/^[a-zA-Z0-9_-]+$/.test(command.sessionId)) {
      throw new Error('Malformed agent command.')
    }
    const sessionId = command.sessionId
    const path = sessionPath(sessionId)
    const active = this.active.get(sessionId)
    if (command.type === 'close-session' && !active) return { closed: true }
    const connection = this.requireConnection()
    switch (command.type) {
      case 'open-session': {
        const detail = await this.json(connection, path)
        if (!active) {
          const { data } = await this.json<{ data: Run[] }>(connection, path + '/runs')
          const run = data.find(live)
          if (run && this.connection === connection && !this.active.has(sessionId)) {
            void this.track(connection, sessionId, Promise.resolve(run), 'reattach').catch(() => undefined)
          }
        }
        return detail
      }
      case 'run':
      case 'compact': {
        if (active) throw new Error('That session is already running. Cancel it first.')
        const id = command.type === 'run' ? command.input.runId ?? randomUUID() : undefined
        const started = this.inference(connection).then(async (inferenceConnection) => {
          if (this.connection !== connection) throw new Error('The agent daemon connection changed.')
          const target = path + (command.type === 'run' ? '/runs' : '/compact')
          const request = {
            method: 'POST', body: JSON.stringify(command.type === 'run'
              ? { text: command.input.text, images: command.input.images, runId: id, inferenceConnection }
              : { inferenceConnection })
          }
          try {
            return await this.json<Run>(connection, target, request)
          } catch (error) {
            // A new prompt after an interruption starts a fresh turn, not a
            // replay of the previous turn's tools.
            if (command.type !== 'run' || !(error instanceof AgentHttpError) || error.status !== 409) throw error
            const { data } = await this.json<{ data: Run[] }>(connection, path + '/runs')
            const interrupted = data.find((run) => run.status === 'interrupted')
            if (!interrupted || data.some((run) => run.id === id) || this.connection !== connection) throw error
            await this.json(connection, runPath(sessionId, interrupted.id) + '/cancel', { method: 'POST' })
            if (this.connection !== connection) throw error
            return this.json<Run>(connection, target, request)
          }
        })
        return this.track(connection, sessionId, started, command.type)
      }
      case 'set-model':
      case 'set-tools':
      case 'set-permission-mode': {
        if (active) throw new Error('Agent settings can only be changed between runs.')
        const body = command.type === 'set-model' ? { model: command.model.id }
          : command.type === 'set-tools' ? { enabled_tools: command.tools }
          : { permission_mode: command.mode }
        return this.json(connection, path, { method: 'PATCH', body: JSON.stringify(body) })
      }
      case 'cancel':
      case 'close-session': {
        if (active) {
          const run = await active.started.catch(() => undefined)
          if (run) {
            await this.json(connection, runPath(sessionId, run.id) + '/cancel', { method: 'POST' })
            const wait = new AbortController()
            try {
              await Promise.race([
                active.finished?.catch(() => undefined),
                delay(5000, undefined, { signal: wait.signal })
              ])
            } finally {
              wait.abort()
            }
          }
        } else if (command.type === 'cancel') {
          await this.json(connection, path + '/cancel', { method: 'POST', body: '{}' })
        }
        return command.type === 'cancel' ? { cancelled: true } : { closed: true }
      }
      default:
        throw new Error('Unknown agent command.')
    }
  }
}

export function registerAgentIpc(
  supervisor: AgentSupervisor,
  assertTrustedSender: (event: IpcMainInvokeEvent) => void
): void {
  ipcMain.handle(AGENT_IPC.invoke, async (event, payload: WorkerCommandInput) => {
    assertTrustedSender(event)
    if (!payload || typeof payload !== 'object' || typeof payload.type !== 'string') {
      throw new Error('Malformed agent command.')
    }
    return supervisor.invoke(payload)
  })
}
