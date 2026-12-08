/**
 * Renderer IPC for the main-process daemon Agent client.
 * The worker core and its protocol are kept for apps/mobile.
 */

import type {
  AgentEvent,
  AgentModelReference,
  AgentPermissionMode,
  AgentUserInput
} from './core/types'

export type WorkerConnection = {
  address: string
  apiKey: string | null
  /** SHA-256 of the daemon's own HTTPS certificate, when its invite carried one. */
  certificateSha256?: string
  /** The daemon serving the model when sessions and tools run elsewhere. */
  inference?: { address: string; apiKey: string | null; certificateSha256?: string }
}

export type WorkerCommandInput =
  | { type: 'open-session'; sessionId: string }
  | { type: 'run'; sessionId: string; input: AgentUserInput }
  | { type: 'cancel'; sessionId: string }
  | { type: 'compact'; sessionId: string }
  | { type: 'set-model'; sessionId: string; model: AgentModelReference }
  | { type: 'set-tools'; sessionId: string; tools: string[] }
  | { type: 'set-permission-mode'; sessionId: string; mode: AgentPermissionMode }
  | { type: 'close-session'; sessionId: string }

export type WorkerMessage = { type: 'event'; sessionId: string; event: AgentEvent }

/** IPC channel names the renderer sees through the preload bridge. */
export const AGENT_IPC = {
  invoke: 'brazier:agent:invoke',
  event: 'brazier:agent:event'
} as const
