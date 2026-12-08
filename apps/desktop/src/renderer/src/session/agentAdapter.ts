/**
 * Agent adapter: the existing agent session, normalized.
 *
 * The agent subsystem is treated as an external component. This translates
 * between the coordinator's correlation ids and the worker's session/run events,
 * and nothing else — it never reinterprets a tool result, only transports it.
 *
 * The agent session is bound to the conversation in the daemon, so text and
 * voice turns reach the same session and the binding survives a restart.
 */

import { decideAgentApproval, fetchAgentSession, updateAgentSession } from '../agentApi'
import { getConversation, updateConversation } from '../api'
import type { AgentEvent } from '../../../agent/core/types'
import type { ExecutionLocation } from '../../../agent/core/types'
import type { WorkerMessage } from '../../../agent/daemonProtocol'
import type { AgentAdapter, AgentAdapterEvent, AgentRunStatusReport, AgentTurnRequest } from './adapters'
import { assertDaemonMutationAllowed } from '../daemonAvailability'

/** How a tool result is reduced to something short enough to say out loud. */
function toolOutcome(event: Extract<AgentEvent, { type: 'tool-completed' }>): string {
  const parts: string[] = []
  if (typeof event.exitCode === 'number') parts.push(`exit ${event.exitCode}`)
  if (event.changedPaths.length > 0) parts.push(`changed ${event.changedPaths.length} file(s)`)
  const firstLine = event.output.split('\n').find((line) => line.trim().length > 0)
  if (firstLine) parts.push(firstLine.trim().slice(0, 120))
  return `${event.tool}: ${parts.join(', ') || 'completed'}`
}

export class WorkerAgentAdapter implements AgentAdapter {
  private sessionId: string | null = null
  private conversationId: string | null = null
  /**
   * The correlation id of the run in flight. The worker reports events per
   * session and run, not per turn, and a session runs one turn at a time, so
   * this mapping is exact rather than a guess. `activeRunId` is the worker's
   * run identifier for the active turn; events whose `runId` does not match
   * are late arrivals from a previous run and are discarded.
   */
  private activeCorrelationId: string | null = null
  private activeRunId: string | null = null
  private lastRunId: string | null = null
  /** Run ids that belong to a cancelled or superseded turn. */
  private readonly staleRunIds = new Set<string>()
  /**
   * After cancel-before-start, events whose run id is not yet known must not
   * bind to a newer correlation. Cleared when submitTurn starts a new turn.
   */
  private ignoreUnboundRuns = false
  private readonly statuses = new Map<string, AgentRunStatusReport>()
  private readonly listeners = new Set<(event: AgentAdapterEvent) => void>()
  /** Attached while anyone is listening; see `subscribe`. */
  private bridge: (() => void) | undefined
  /** Text accumulated for the current run, to synthesize a final if needed. */
  private streamed = ''
  private lastAssistantText = ''
  private attachGeneration = 0
  private readonly cancelledCorrelations = new Set<string>()

  constructor(private readonly model?: () => string | undefined) {}

  dispose(): void {
    this.bridge?.()
    this.bridge = undefined
    this.listeners.clear()
  }

  /** Adopt whichever agent session the conversation already records. */
  async attachSession(conversationId: string): Promise<string | null> {
    const generation = ++this.attachGeneration
    this.conversationId = conversationId
    if (conversationId === 'incognito') {
      this.sessionId = null
      return null
    }
    try {
      const conversation = await getConversation(conversationId)
      if (generation !== this.attachGeneration) return this.sessionId
      const sessionId = conversation.agent_session_id ?? null
      if (!sessionId) {
        this.sessionId = null
        return null
      }
      // Confirm the session still exists before claiming it is bound.
      await fetchAgentSession(sessionId)
      if (generation !== this.attachGeneration) return this.sessionId
      this.sessionId = sessionId
      assertDaemonMutationAllowed({ method: 'POST' })
      await window.brazier.agent.openSession(sessionId)
      if (generation !== this.attachGeneration) return this.sessionId
      return sessionId
    } catch {
      if (generation !== this.attachGeneration) return this.sessionId
      this.sessionId = null
      return null
    }
  }

  attachedSessionId(): string | null {
    return this.sessionId
  }

  /** Bind a session to this conversation, so both surfaces share it. */
  async bindSession(sessionId: string | null): Promise<void> {
    this.attachGeneration += 1
    this.sessionId = sessionId
    if (this.conversationId && this.conversationId !== 'incognito') {
      await updateConversation(this.conversationId, { agent_session_id: sessionId })
    }
    if (sessionId) {
      assertDaemonMutationAllowed({ method: 'POST' })
      await window.brazier.agent.openSession(sessionId)
    }
  }

  async submitTurn(request: AgentTurnRequest): Promise<void> {
    const sessionId = this.sessionId
    if (!sessionId) throw new Error('No agent session is bound to this conversation.')
    const attachGen = this.attachGeneration
    if (this.activeRunId) this.staleRunIds.add(this.activeRunId)
    // The run id is chosen here and handed to the worker, so only this run's
    // events can reach this turn. Binding to whichever event arrived first let
    // a late event from an earlier run claim the turn and hide the real one.
    const runId = `turn-run-${request.correlationId}-${Math.random().toString(36).slice(2, 8)}`
    this.activeCorrelationId = request.correlationId
    this.activeRunId = runId
    this.ignoreUnboundRuns = false
    this.streamed = ''
    this.lastAssistantText = ''
    this.statuses.set(request.correlationId, {
      correlationId: request.correlationId,
      status: 'running'
    })

    const model = this.model?.()
    if (model) {
      // Model changes only take effect between runs, which is where we are.
      assertDaemonMutationAllowed({ method: 'POST' })
      await window.brazier.agent.setModel(sessionId, { id: model }).catch(() => undefined)
      await updateAgentSession(sessionId, { model }).catch(() => undefined)
    }
    if (
      this.cancelledCorrelations.delete(request.correlationId) ||
      this.activeCorrelationId !== request.correlationId ||
      this.sessionId !== sessionId ||
      attachGen !== this.attachGeneration
    ) {
      return
    }
    assertDaemonMutationAllowed({ method: 'POST' })
    // The bridge resolves this when the run ends; the coordinator does not wait
    // on it, because the response arrives as events.
    void window.brazier.agent
      .run(sessionId, { text: request.text, runId })
      .then(() => {
        // The bridge posts every event before this promise resolves. Reaching
        // here with the turn still open means the terminal event never arrived,
        // and the coordinator would wait forever.
        if (this.activeCorrelationId !== request.correlationId) return
        const status = this.statuses.get(request.correlationId)?.status
        if (status === 'completed' || status === 'cancelled' || status === 'failed') return
        const text = this.streamed.trim()
        this.lastRunId = runId
        this.staleRunIds.add(runId)
        this.activeRunId = null
        this.activeCorrelationId = null
        this.streamed = ''
        if (text) {
          this.setStatus(request.correlationId, 'completed')
          this.publish({ type: 'responseFinal', correlationId: request.correlationId, text })
          return
        }
        this.setStatus(request.correlationId, 'failed')
        this.publish({
          type: 'runFailed',
          correlationId: request.correlationId,
          error: 'The run ended before it reported a result.'
        })
      })
      .catch((cause: unknown) => {
        if (this.activeCorrelationId !== request.correlationId) return
        this.setStatus(request.correlationId, 'failed')
        this.lastRunId = runId
        this.staleRunIds.add(runId)
        this.activeRunId = null
        this.activeCorrelationId = null
        this.streamed = ''
        this.lastAssistantText = ''
        this.publish({
          type: 'runFailed',
          correlationId: request.correlationId,
          error: cause instanceof Error ? cause.message : String(cause)
        })
      })
  }

  async decideApproval(
    approvalId: string,
    decision: 'approve' | 'deny',
    expectedExecutionLocation: ExecutionLocation,
    note?: string
  ): Promise<void> {
    assertDaemonMutationAllowed({ method: 'POST' })
    // One-shot on purpose: a decision made by voice covers the call that was
    // read out, never the rest of the session. Session scope is a deliberate
    // choice made where the arguments are on screen.
    const decided = await decideAgentApproval(
      approvalId,
      decision,
      'once',
      note,
      expectedExecutionLocation
    )
    const actual = decided.execution_location
    if (
      actual.daemon_instance_id !== expectedExecutionLocation.daemon_instance_id ||
      actual.daemon_display_name !== expectedExecutionLocation.daemon_display_name ||
      actual.platform !== expectedExecutionLocation.platform ||
      actual.arch !== expectedExecutionLocation.arch
    ) {
      // The broker already recorded the decision. Surface the mismatch without
      // making the coordinator restore a sticky pending card.
      console.warn('[agent] approval host changed after the decision was accepted')
    }
    this.publish({
      type: 'approvalResolved',
      correlationId: this.activeCorrelationId ?? '',
      approvalId
    })
  }

  async cancelRun(correlationId: string): Promise<void> {
    this.cancelledCorrelations.add(correlationId)
    if (!this.sessionId) return
    if (this.activeCorrelationId && this.activeCorrelationId !== correlationId) return
    if (this.activeRunId !== null) {
      this.lastRunId = this.activeRunId
      this.staleRunIds.add(this.activeRunId)
    } else {
      this.ignoreUnboundRuns = true
    }
    this.activeRunId = null
    this.activeCorrelationId = null
    this.lastAssistantText = ''
    assertDaemonMutationAllowed({ method: 'POST' })
    await window.brazier.agent.cancel(this.sessionId)
  }

  getStatus(correlationId: string): AgentRunStatusReport | null {
    return this.statuses.get(correlationId) ?? null
  }

  /**
   * The worker bridge is attached while there is someone to hand events to, so
   * subscribing and unsubscribing stay symmetric. Attaching in the constructor
   * and detaching on dispose did not: one React remount left the adapter
   * permanently deaf to the worker.
   */
  subscribe(listener: (event: AgentAdapterEvent) => void): () => void {
    this.listeners.add(listener)
    this.bridge ??= window.brazier.agent.onMessage((message: WorkerMessage) => {
      if (message.type !== 'event') return
      if (message.sessionId !== this.sessionId) return
      this.onWorkerEvent(message.event)
    })
    return () => {
      this.listeners.delete(listener)
      if (this.listeners.size === 0) {
        this.bridge?.()
        this.bridge = undefined
      }
    }
  }

  private publish(event: AgentAdapterEvent): void {
    for (const listener of [...this.listeners]) listener(event)
  }

  private setStatus(correlationId: string, status: AgentRunStatusReport['status']): void {
    this.statuses.set(correlationId, { correlationId, status })
  }

  private onWorkerEvent(event: AgentEvent): void {
    if (this.lastRunId !== null && event.runId === this.lastRunId) return
    if (this.staleRunIds.has(event.runId)) return
    if (this.activeRunId !== null && event.runId !== this.activeRunId) {
      this.staleRunIds.add(event.runId)
      return
    }
    if (this.activeRunId === null) {
      if (this.ignoreUnboundRuns) {
        this.staleRunIds.add(event.runId)
        this.lastRunId = event.runId
        return
      }
      this.activeRunId = event.runId
    }
    const correlationId = this.activeCorrelationId
    if (!correlationId) return
    switch (event.type) {
      case 'run-started':
        this.setStatus(correlationId, 'running')
        this.publish({ type: 'runStarted', correlationId })
        return
      case 'prefill-progress':
        this.publish({
          type: 'statusUpdated',
          correlationId,
          status: `Prefilling ${Math.min(event.processed, event.total).toLocaleString()} / ${event.total.toLocaleString()} tokens${
            event.contextTotal
              ? ` · context ${event.total.toLocaleString()} / ${event.contextTotal.toLocaleString()}`
              : ''
          }`
        })
        return
      case 'text-delta':
        // Reasoning is not an answer and is never spoken.
        if (event.channel === 'reasoning') return
        this.streamed += event.delta
        this.publish({ type: 'responsePartial', correlationId, delta: event.delta })
        return
      case 'tool-call-proposed':
        this.publish({
          type: 'statusUpdated',
          correlationId,
          status: `Preparing ${event.tool}…`,
          activeTool: event.tool
        })
        return
      case 'approval-reviewed':
        this.publish({
          type: 'statusUpdated',
          correlationId,
          status:
            event.phase === 'started'
              ? 'Checking against your instructions…'
              : event.phase === 'approved'
                ? 'Approved within your instructions'
                : 'Waiting for your approval'
        })
        return
      case 'approval-resolved':
        if (this.statuses.get(correlationId)?.status === 'awaiting-approval') {
          this.setStatus(correlationId, 'running')
        }
        this.publish({
          type: 'approvalResolved',
          correlationId,
          approvalId: event.approvalId
        })
        return
      case 'approval-required':
        this.setStatus(correlationId, 'awaiting-approval')
        this.publish({
          type: 'statusUpdated',
          correlationId,
          status: `Waiting for your approval: ${event.approval.summary}`
        })
        this.publish({
          type: 'approvalRequired',
          correlationId,
          approvalId: event.approval.id,
          tool: event.approval.tool,
          summary: event.approval.summary,
          risk: event.approval.risk,
          environment: event.approval.environment,
          executionLocation: event.approval.execution_location
        })
        return
      case 'tool-started':
        this.publish({
          type: 'toolStarted',
          correlationId,
          toolCallId: event.toolCallId,
          tool: event.tool
        })
        return
      case 'tool-completed':
        this.publish({
          type: 'toolCompleted',
          correlationId,
          toolCallId: event.toolCallId,
          tool: event.tool,
          outcome: toolOutcome(event)
        })
        return
      case 'tool-failed':
        this.publish({
          type: 'toolFailed',
          correlationId,
          toolCallId: event.toolCallId,
          tool: event.tool,
          error: event.error
        })
        return
      case 'message-committed': {
        // Multi-step turns commit intermediate assistant messages alongside
        // tool calls; only treat tool-free assistant messages as the final
        // authoritative answer so we do not prematurely end a running turn.
        if (event.message.role !== 'assistant') return
        if (event.message.toolCalls && event.message.toolCalls.length > 0) return
        // A reply cut short by a stop or failure is not the turn's answer.
        if (event.message.error) return
        const text = event.message.text.trim()
        if (!text) return
        this.lastAssistantText = text
        this.publish({ type: 'responseFinal', correlationId, text, runId: event.runId })
        return
      }
      case 'run-completed': {
        this.setStatus(correlationId, 'completed')
        const text =
          this.lastAssistantText || event.summary.text.trim() || this.streamed.trim()
        // Always deliver a final signal on run-completed so the coordinator
        // clears `activeCorrelationId` even for silent tool-only runs.
        this.publish({ type: 'responseFinal', correlationId, text, runId: event.runId })
        this.lastRunId = event.runId
        this.activeRunId = null
        this.activeCorrelationId = null
        this.streamed = ''
        this.lastAssistantText = ''
        return
      }
      case 'run-cancelled':
        this.setStatus(correlationId, 'cancelled')
        this.publish({ type: 'runCancelled', correlationId })
        this.lastRunId = event.runId
        this.activeRunId = null
        this.activeCorrelationId = null
        this.streamed = ''
        this.lastAssistantText = ''
        return
      case 'run-failed':
        this.setStatus(correlationId, 'failed')
        this.publish({ type: 'runFailed', correlationId, error: event.error })
        this.lastRunId = event.runId
        this.activeRunId = null
        this.activeCorrelationId = null
        this.streamed = ''
        this.lastAssistantText = ''
        return
      default:
        return
    }
  }
}
