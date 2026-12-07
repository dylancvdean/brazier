/**
 * Agent worker entry point.
 *
 * Runs as an Electron `utilityProcess`: a Node process with no window, no
 * renderer access, and no privileged helpers. It talks to the main process over
 * `parentPort` and to the daemon over authenticated loopback HTTP. The agent
 * runtime lives here so a crash or a runaway loop cannot take the UI down.
 */

import { routedFetch } from './certificateFetch'
import type { WorkerCommand, WorkerConnection, WorkerMessage } from './core/protocol'
import { AgentWorkerCore } from './workerCore'

type ParentPort = {
  on(channel: 'message', listener: (event: { data: unknown }) => void): void
  postMessage(message: unknown): void
}

const parentPort = (process as unknown as { parentPort?: ParentPort }).parentPort

if (!parentPort) {
  throw new Error('The agent worker must be started as an Electron utilityProcess.')
}

const post = (message: WorkerMessage): void => {
  parentPort.postMessage(message)
}

// A remote paired from an invite may serve its own certificate; see `certificateFetch`.
let connection: WorkerConnection | undefined
const core = new AgentWorkerCore(
  post,
  undefined,
  routedFetch(fetch, () => [connection, connection?.inference])
)

// The core orders commands per session; see `AgentWorkerCore.handle`.
parentPort.on('message', (event) => {
  const command = event.data as WorkerCommand
  if (!command || typeof command !== 'object' || typeof command.type !== 'string') {
    return
  }
  if (command.type === 'init') connection = command.connection
  void core.handle(command)
})

process.on('uncaughtException', (error: Error) => {
  post({ type: 'log', level: 'error', message: `uncaught: ${error.message}` })
})

process.on('unhandledRejection', (reason: unknown) => {
  post({
    type: 'log',
    level: 'error',
    message: `unhandled rejection: ${reason instanceof Error ? reason.message : String(reason)}`
  })
})
